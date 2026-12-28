// SPDX-License-Identifier: Apache-2.0

//! Three-way comparison. The witness and the branch tell what changed; the
//! source tells whether it moved in the meantime.

use std::collections::HashMap;

use qore_core::branch::{
    BranchEngine, BranchTable, Cell, ChangeCounts, ColumnMask, DiffColumn, DiffRequest,
    MaskStrategy, RowChange, RowChangeKind, TableRef,
};
use qore_core::substitution::Substitution;
use qore_core::types::TableSchema;
use qore_drivers::session_manager::{FileSession, SessionManager};
use serde::Serialize;

use super::store::BranchStore;
use super::{
    BranchRecord, SourceDatabase, code, describe, engine, file_config, open_source, untouched,
};
use crate::error::ServiceError;

const MAX_PAGE: u64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TableStatus {
    Added,
    Removed,
    Kept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum KeylessReason {
    /// Neither a primary key nor a unique index without empty values.
    NoKey,
    /// The key is not the same as when the branch was created.
    KeyChanged,
    /// Backed by a module of the engine.
    Virtual,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableChanges {
    pub table: TableRef,
    pub status: TableStatus,
    /// `None` when rows cannot be told apart.
    pub counts: Option<ChangeCounts>,
    pub keyless: Option<KeylessReason>,
    /// For a table without a key: whether anything differs.
    pub content_differs: Option<bool>,
    /// Columns whose type changed: their values are not compared.
    pub uncompared_columns: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchChanges {
    /// Tables that changed, and those where a change may be missed.
    pub tables: Vec<TableChanges>,
    pub total: ChangeCounts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Conflict {
    /// The row also changed in the source.
    ChangedInSource,
    DeletedInSource,
    /// The source now has a row with the key of an inserted one.
    KeyTaken,
    /// The source already holds the result.
    AlreadyApplied,
}

/// Whether the rows of a table could be looked up in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceState {
    Compared,
    /// The table is new: nothing to compare with.
    NewTable,
    Unreachable,
    /// The source no longer has the table, one of its columns or its key.
    SchemaChanged,
    /// Rows cannot be looked up by a masked key.
    KeyMasked,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedColumn {
    pub name: String,
    pub data_type: String,
    pub is_key: bool,
    pub is_masked: bool,
    pub is_added: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedRow {
    pub kind: RowChangeKind,
    /// In the order of the columns.
    pub before: Option<Vec<Cell>>,
    pub after: Option<Vec<Cell>>,
    /// Ranks of the columns that an update changed.
    pub changed: Vec<usize>,
    pub conflict: Option<Conflict>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsPage {
    pub columns: Vec<ChangedColumn>,
    pub rows: Vec<ChangedRow>,
    pub source: SourceState,
}

pub(super) type Tables = HashMap<TableRef, (BranchTable, TableSchema)>;

async fn tables_of(file: &FileSession) -> Result<Tables, ServiceError> {
    Ok(describe(file)
        .await?
        .into_iter()
        .map(|described| (described.0.table.clone(), described))
        .collect())
}

/// Columns that tell the rows apart in both copies.
fn shared_key(
    base: Option<&TableSchema>,
    work: &TableSchema,
    is_masked: impl Fn(&str) -> bool,
) -> Result<Vec<String>, KeylessReason> {
    let base = base.unwrap_or(work);
    let primary = |schema: &TableSchema| -> Vec<String> {
        schema.primary_key.clone().unwrap_or_else(|| {
            let marked = schema.columns.iter().filter(|column| column.is_primary_key);
            marked.map(|column| column.name.clone()).collect()
        })
    };
    let column = |schema: &TableSchema, name: &str| {
        schema
            .columns
            .iter()
            .find(|column| column.name == name)
            .map(|column| {
                (
                    column.data_type.clone(),
                    column.nullable,
                    column.generated.is_some(),
                )
            })
    };
    let is_same = |key: &[String]| {
        key.iter().all(|name| {
            let (left, right) = (column(base, name), column(work, name));
            match (left, right) {
                (Some(left), Some(right)) => left.0 == right.0 && !left.2 && !right.2,
                _ => false,
            }
        })
    };
    let (old, new) = (primary(base), primary(work));
    if !new.is_empty() && old == new && is_same(&new) {
        return Ok(new);
    }
    let unique = |schema: &TableSchema| -> Vec<Vec<String>> {
        schema
            .indexes
            .iter()
            .filter(|index| {
                index.is_unique
                    && index.predicate.is_none()
                    && !index.columns.is_empty()
                    && index
                        .columns
                        .iter()
                        .all(|name| column(schema, name).is_some_and(|(_, nullable, _)| !nullable))
            })
            .map(|index| index.columns.clone())
            .collect()
    };
    let known = unique(base);
    let mut candidates: Vec<Vec<String>> = unique(work)
        .into_iter()
        .filter(|key| known.contains(key) && is_same(key))
        .collect();
    candidates.sort_by_key(|key| {
        (
            key.iter().any(|name| is_masked(name)),
            key.len(),
            key.clone(),
        )
    });
    candidates
        .into_iter()
        .next()
        .ok_or(match old != new || !known.is_empty() {
            true => KeylessReason::KeyChanged,
            false => KeylessReason::NoKey,
        })
}

/// A default that is a literal, as SQL. Any other one gives each row its own.
fn literal_default(default: Option<&str>) -> Option<String> {
    let mut text = default?.trim();
    while let Some(inner) = text
        .strip_prefix('(')
        .and_then(|text| text.strip_suffix(')'))
    {
        text = inner.trim();
    }
    // `CAST('x' AS VARCHAR)`, as DuckDB writes it.
    if let Some(inner) = text
        .strip_prefix("CAST(")
        .and_then(|text| text.strip_suffix(')'))
        && let Some((value, data_type)) = inner.rsplit_once(" AS ")
        && !data_type.contains(['\'', ';'])
    {
        return literal_default(Some(value)).map(|value| format!("CAST({value} AS {data_type})"));
    }
    let is_quoted = text.len() >= 2
        && text.starts_with('\'')
        && text.ends_with('\'')
        && !text[1..text.len() - 1].replace("''", "").contains('\'');
    let is_number = text.parse::<f64>().is_ok_and(f64::is_finite)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte));
    let is_word = ["true", "false", "null"]
        .iter()
        .any(|word| text.eq_ignore_ascii_case(word));
    (is_quoted || is_number || is_word).then(|| text.to_string())
}

pub(super) struct TableComparison {
    pub request: DiffRequest,
    pub uncompared_columns: Vec<String>,
}

/// `Err` when the rows cannot be told apart.
fn compare_table(
    table: &TableRef,
    base: Option<&TableSchema>,
    work: &TableSchema,
    masks: &[ColumnMask],
) -> Result<TableComparison, KeylessReason> {
    let is_masked = |column: &str| {
        base.is_some()
            && masks
                .iter()
                .any(|mask| mask.table == *table && mask.column == column)
    };
    let key = shared_key(base, work, is_masked)?;
    let mut columns = Vec::new();
    let mut uncompared_columns = Vec::new();
    for column in work
        .columns
        .iter()
        .filter(|column| column.generated.is_none())
    {
        let older = base.map(|base| {
            base.columns
                .iter()
                .find(|older| older.name == column.name && older.generated.is_none())
        });
        // Values of two types are not comparable.
        if let Some(Some(older)) = older
            && older.data_type != column.data_type
        {
            uncompared_columns.push(column.name.clone());
            continue;
        }
        columns.push(DiffColumn {
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            added: matches!(older, Some(None)),
            default_literal: literal_default(column.default_value.as_deref()),
        });
    }
    let masked = columns
        .iter()
        .filter(|column| is_masked(&column.name))
        .map(|column| column.name.clone())
        .collect();
    Ok(TableComparison {
        request: DiffRequest {
            table: table.clone(),
            added: base.is_none(),
            key,
            columns,
            masked,
        },
        uncompared_columns,
    })
}

/// The branch and its witness. The caller holds [`BranchStore::enter`].
pub(super) struct OpenBranch {
    pub work: FileSession,
    pub witness: std::path::PathBuf,
    pub base_tables: Tables,
    pub work_tables: Tables,
}

impl OpenBranch {
    pub async fn open(
        store: &BranchStore,
        sessions: &SessionManager,
        record: &BranchRecord,
    ) -> Result<Self, ServiceError> {
        let witness = store.witness_path(record);
        let base = sessions
            .open_file(&untouched(&file_config(&record.driver, &witness)))
            .await?;
        let base_tables = tables_of(&base).await;
        base.close().await;
        let base_tables = base_tables?;
        let mut config = file_config(&record.driver, &store.work_path(record));
        if record.driver == "sqlite" {
            config = untouched(&config);
        }
        let work = sessions.open_file(&config).await?;
        match tables_of(&work).await {
            Ok(work_tables) => Ok(Self {
                work,
                witness,
                base_tables,
                work_tables,
            }),
            Err(error) => {
                work.close().await;
                Err(error)
            }
        }
    }

    /// `Err` when the rows cannot be told apart.
    pub async fn compare(
        &self,
        table: &TableRef,
        masks: &[ColumnMask],
    ) -> Result<Result<TableComparison, KeylessReason>, ServiceError> {
        let base = self.base_tables.get(table).map(|(_, schema)| schema);
        let (_, work) = &self.work_tables[table];
        let comparison = match compare_table(table, base, work, masks) {
            Ok(comparison) => comparison,
            Err(reason) => return Ok(Err(reason)),
        };
        let key = &comparison.request.key;
        let may_be_empty = work.columns.iter().any(|column| {
            // Alone, it is the number of the row in SQLite: never empty.
            let is_row_number = key.len() == 1 && column.data_type.eq_ignore_ascii_case("INTEGER");
            column.nullable && !is_row_number && key.contains(&column.name)
        });
        let is_empty = may_be_empty
            && engine(&self.work)?
                .has_empty_key(
                    self.work.session,
                    base.map(|_| self.witness.as_path()),
                    table,
                    key,
                )
                .await?;
        Ok(match is_empty {
            true => Err(KeylessReason::NoKey),
            false => Ok(comparison),
        })
    }

    /// Whether a table without a key changed. A new one did if it has rows,
    /// which nothing can tell apart: they count as such.
    pub async fn keyless_differs(&self, table: &TableRef) -> Result<bool, ServiceError> {
        let columns = |tables: &Tables| -> Option<Vec<String>> {
            let (_, schema) = tables.get(table)?;
            let stored = schema.columns.iter();
            Some(
                stored
                    .filter(|column| column.generated.is_none())
                    .map(|column| column.name.clone())
                    .collect(),
            )
        };
        let (base, work) = (columns(&self.base_tables), columns(&self.work_tables));
        match work {
            Some(work) if base.as_ref() == Some(&work) => Ok(engine(&self.work)?
                .content_differs(self.work.session, &self.witness, table, &work)
                .await?),
            _ => Ok(true),
        }
    }

    async fn summarize(&self, record: &BranchRecord) -> Result<BranchChanges, ServiceError> {
        let engine = engine(&self.work)?;
        let mut changes = BranchChanges::default();
        let mut names: Vec<&TableRef> = self.work_tables.keys().collect();
        names.extend(
            self.base_tables
                .keys()
                .filter(|table| !self.work_tables.contains_key(table)),
        );
        names.sort();
        for table in names {
            let base = self.base_tables.get(table);
            let mut found = TableChanges {
                table: table.clone(),
                status: match base {
                    None => TableStatus::Added,
                    Some(_) => TableStatus::Kept,
                },
                counts: None,
                keyless: None,
                content_differs: None,
                uncompared_columns: Vec::new(),
            };
            let Some((listed, _)) = self.work_tables.get(table) else {
                found.status = TableStatus::Removed;
                changes.tables.push(found);
                continue;
            };
            if listed.is_virtual {
                found.keyless = Some(KeylessReason::Virtual);
                changes.tables.push(found);
                continue;
            }
            match self.compare(table, &record.masks).await? {
                Ok(comparison) => {
                    let counts = engine
                        .count_changes(self.work.session, &self.witness, &comparison.request)
                        .await?;
                    changes.total.inserted += counts.inserted;
                    changes.total.updated += counts.updated;
                    changes.total.deleted += counts.deleted;
                    found.counts = Some(counts);
                    found.uncompared_columns = comparison.uncompared_columns;
                }
                Err(reason) => {
                    found.keyless = Some(reason);
                    found.content_differs = match base {
                        None => None,
                        Some(_) => Some(self.keyless_differs(table).await?),
                    };
                }
            }
            // The rows of a new table without a key cannot be counted: it stays listed.
            let is_unchanged = match found.counts {
                Some(counts) => counts.total() == 0 && found.uncompared_columns.is_empty(),
                None => found.content_differs == Some(false),
            };
            if !is_unchanged {
                changes.tables.push(found);
            }
        }
        Ok(changes)
    }
}

pub async fn summarize_changes(
    store: &BranchStore,
    sessions: &SessionManager,
    record: &BranchRecord,
) -> Result<BranchChanges, ServiceError> {
    let branch = OpenBranch::open(store, sessions, record).await?;
    let changes = branch.summarize(record).await;
    branch.work.close().await;
    changes
}

/// Masks the rows of the source as those of the witness were, to compare them.
pub(super) struct SourceRows {
    pub file: FileSession,
    pub tables: Tables,
    substitution: Option<Substitution>,
}

impl SourceRows {
    pub async fn open(
        store: &BranchStore,
        sessions: &SessionManager,
        record: &BranchRecord,
        source: &SourceDatabase,
    ) -> Result<Self, ServiceError> {
        let has_substitutes = record
            .masks
            .iter()
            .any(|mask| mask.strategy == MaskStrategy::Substitute);
        let substitution = match has_substitutes {
            true => Some(store.key(&record.id)?),
            false => None,
        };
        if source.config.driver != record.driver {
            return Err(code("branch_source_missing"));
        }
        let file = open_source(sessions, source).await?;
        match tables_of(&file).await {
            Ok(tables) => Ok(Self {
                file,
                tables,
                substitution,
            }),
            Err(error) => {
                file.close().await;
                Err(error)
            }
        }
    }

    pub fn engine(&self) -> Result<&dyn BranchEngine, ServiceError> {
        engine(&self.file)
    }

    pub async fn close(self) {
        self.file.close().await;
    }

    /// Whether the rows of `request` can be looked up.
    pub fn state(&self, request: &DiffRequest) -> SourceState {
        if request.added {
            return match self.tables.contains_key(&request.table) {
                true => SourceState::SchemaChanged,
                false => SourceState::NewTable,
            };
        }
        if request.key.iter().any(|name| request.masked.contains(name)) {
            return SourceState::KeyMasked;
        }
        let Some((_, schema)) = self.tables.get(&request.table) else {
            return SourceState::SchemaChanged;
        };
        let has_columns = request
            .columns
            .iter()
            .filter(|column| !column.added)
            .all(|column| {
                schema.columns.iter().any(|known| {
                    known.name == column.name
                        && known.data_type == column.data_type
                        && known.generated.is_none()
                })
            });
        let is_key = shared_key(None, schema, |_| false).is_ok_and(|key| key == request.key)
            || schema
                .indexes
                .iter()
                .any(|index| index.is_unique && index.columns == request.key);
        match has_columns && is_key {
            true => SourceState::Compared,
            false => SourceState::SchemaChanged,
        }
    }

    /// The conflict of each change, once [`state`](Self::state) allows it.
    pub async fn conflicts(
        &self,
        record: &BranchRecord,
        request: &DiffRequest,
        changes: &[RowChange],
    ) -> Result<Vec<Option<Conflict>>, ServiceError> {
        let engine = engine(&self.file)?;
        let columns: Vec<DiffColumn> = request
            .columns
            .iter()
            .filter(|column| !column.added)
            .cloned()
            .collect();
        let ranks: Vec<usize> = (0..request.columns.len())
            .filter(|&rank| !request.columns[rank].added)
            .collect();
        let keys: Vec<Vec<Cell>> = changes.iter().map(|change| change.key.clone()).collect();
        let rows = engine
            .read_rows(
                self.file.session,
                &request.table,
                &request.key,
                &columns,
                &keys,
            )
            .await?;
        // Empty in the branch, whatever the source holds.
        let is_ignored = |name: &str| {
            record.masks.iter().any(|mask| {
                mask.table == request.table
                    && mask.column == name
                    && mask.strategy == MaskStrategy::Null
            }) || record
                .emptied
                .iter()
                .any(|column| column.table == request.table && column.column == name)
        };
        let rows: Vec<Option<(Vec<Cell>, Vec<Cell>)>> = rows
            .into_iter()
            .map(|row| {
                let cells = row?;
                Some((self.mask(engine, record, request, &columns, &cells), cells))
            })
            .collect();
        let is_same = |source: &[Cell], branch: &[Cell]| {
            columns
                .iter()
                .zip(source)
                .zip(&ranks)
                .all(|((column, cell), &rank)| {
                    is_ignored(&column.name)
                        || *cell == branch[rank]
                        || (request.masked.contains(&column.name)
                            && is_same_substitute(cell, &branch[rank]))
                })
        };
        Ok(changes
            .iter()
            .zip(&rows)
            .map(|(change, source)| {
                let before = change.before.as_deref().unwrap_or_default();
                let after = change.after.as_deref().unwrap_or_default();
                // The user may have typed the real value of a masked column.
                let is_applied = |(masked, raw): &(Vec<Cell>, Vec<Cell>)| {
                    let either: Vec<Cell> = masked
                        .iter()
                        .zip(raw)
                        .zip(&ranks)
                        .map(|((masked, raw), &rank)| match *raw == after[rank] {
                            true => raw.clone(),
                            false => masked.clone(),
                        })
                        .collect();
                    is_same(&either, after)
                };
                match (change.kind, source) {
                    (RowChangeKind::Inserted, None) => None,
                    (RowChangeKind::Inserted, Some(row)) if is_applied(row) => {
                        Some(Conflict::AlreadyApplied)
                    }
                    (RowChangeKind::Inserted, Some(_)) => Some(Conflict::KeyTaken),
                    (RowChangeKind::Deleted, None) => Some(Conflict::AlreadyApplied),
                    (RowChangeKind::Updated, None) => Some(Conflict::DeletedInSource),
                    (_, Some((masked, _))) if is_same(masked, before) => None,
                    (RowChangeKind::Updated, Some(row)) if is_applied(row) => {
                        // A new column is not in the source: it remains to write.
                        let writes_added = request
                            .columns
                            .iter()
                            .enumerate()
                            .any(|(rank, column)| column.added && after[rank] != Cell::Null);
                        (!writes_added).then_some(Conflict::AlreadyApplied)
                    }
                    (_, Some(_)) => Some(Conflict::ChangedInSource),
                }
            })
            .collect())
    }

    fn mask(
        &self,
        engine: &dyn BranchEngine,
        record: &BranchRecord,
        request: &DiffRequest,
        columns: &[DiffColumn],
        cells: &[Cell],
    ) -> Vec<Cell> {
        columns
            .iter()
            .zip(cells)
            .map(|(column, cell)| {
                let mask = record.masks.iter().find(|mask| {
                    mask.table == request.table
                        && mask.column == column.name
                        && mask.strategy == MaskStrategy::Substitute
                });
                let kind = engine.mask_kind(&column.data_type);
                match (mask, kind, &self.substitution) {
                    (Some(mask), Some(kind), Some(substitution)) => substitution
                        .group(&mask.group, mask.limit)
                        .apply(kind, cell),
                    _ => cell.clone(),
                }
            })
            .collect()
    }
}

/// A substitute takes the form of its column once stored: `7.0` becomes `7` in
/// a `NUMERIC` one, and loses digits in a single-precision one.
fn is_same_substitute(computed: &Cell, stored: &Cell) -> bool {
    let (Cell::Number(computed), Cell::Number(stored)) = (computed, stored) else {
        return false;
    };
    let is_integer = |text: &str| {
        text.trim_start_matches('-')
            .bytes()
            .all(|b| b.is_ascii_digit())
    };
    if is_integer(computed) && is_integer(stored) {
        return false;
    }
    match (computed.parse::<f64>(), stored.parse::<f64>()) {
        (Ok(computed), Ok(stored)) => {
            (computed - stored).abs() <= computed.abs().max(stored.abs()) * 1e-6
        }
        _ => false,
    }
}

fn changed_ranks(change: &RowChange, columns: &[DiffColumn]) -> Vec<usize> {
    let (Some(before), Some(after)) = (&change.before, &change.after) else {
        return Vec::new();
    };
    (0..columns.len())
        .filter(|&rank| before[rank] != after[rank])
        .collect()
}

/// A page of the changes of a table, compared with the source when it can be
/// reached.
pub async fn list_table_changes(
    store: &BranchStore,
    sessions: &SessionManager,
    record: &BranchRecord,
    source: Option<&SourceDatabase>,
    table: &TableRef,
    offset: u64,
    limit: u64,
) -> Result<RowsPage, ServiceError> {
    let branch = OpenBranch::open(store, sessions, record).await?;
    let listed = async {
        if !branch.work_tables.contains_key(table) {
            return Err(code("branch_table_missing"));
        }
        let request = branch
            .compare(table, &record.masks)
            .await?
            .map_err(|_| code("branch_table_keyless"))?
            .request;
        let changes = engine(&branch.work)?
            .list_changes(
                branch.work.session,
                &branch.witness,
                &request,
                offset,
                limit.min(MAX_PAGE),
            )
            .await?;
        Ok::<_, ServiceError>((request, changes))
    }
    .await;
    // The engine may accept only one of the two files at a time.
    branch.work.close().await;
    let (request, changes) = listed?;

    let (state, conflicts) = match source {
        None => (SourceState::Unreachable, None),
        Some(source) => compare_with_source(store, sessions, record, source, &request, &changes)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(error = %error.sanitized(), "The source of a branch was not read");
                (SourceState::Unreachable, None)
            }),
    };
    let conflicts = conflicts.unwrap_or_else(|| vec![None; changes.len()]);
    Ok(RowsPage {
        columns: request
            .columns
            .iter()
            .map(|column| ChangedColumn {
                name: column.name.clone(),
                data_type: column.data_type.clone(),
                is_key: request.key.contains(&column.name),
                is_masked: request.masked.contains(&column.name),
                is_added: column.added,
            })
            .collect(),
        rows: changes
            .into_iter()
            .zip(conflicts)
            .map(|(change, conflict)| ChangedRow {
                changed: changed_ranks(&change, &request.columns),
                kind: change.kind,
                before: change.before,
                after: change.after,
                conflict,
            })
            .collect(),
        source: state,
    })
}

async fn compare_with_source(
    store: &BranchStore,
    sessions: &SessionManager,
    record: &BranchRecord,
    source: &SourceDatabase,
    request: &DiffRequest,
    changes: &[RowChange],
) -> Result<(SourceState, Option<Vec<Option<Conflict>>>), ServiceError> {
    let source = SourceRows::open(store, sessions, record, source).await?;
    let state = source.state(request);
    let conflicts = match state {
        SourceState::Compared => source.conflicts(record, request, changes).await.map(Some),
        _ => Ok(None),
    };
    source.close().await;
    Ok((state, conflicts?))
}
