// SPDX-License-Identifier: BUSL-1.1

//! Writes what brings the changes of a branch back to its source (Pro): a
//! migration for the schema, and a script for the rows. Nothing is run. A row
//! in conflict or that holds a masked value stays out of it, with its reason.
//! The callers check the licence.

use std::collections::HashSet;

use qore_core::branch::{
    BranchEngine, Cell, ChangeCounts, DiffColumn, DiffRequest, MaskStrategy, RowChange,
    RowChangeKind, TableRef,
};
use qore_core::substitution::carries_mask;
use qore_drivers::session_manager::SessionManager;
use serde::Serialize;

use super::changes::{Conflict, KeylessReason, OpenBranch, SourceRows, SourceState, compare_table};
use super::{BranchRecord, BranchStore, SourceDatabase, code, engine, schema, untouched};
use crate::error::ServiceError;
use crate::schema_diff::{CompareOptions, GeneratedMigration, compare_schemas, generate_migration};

/// Beyond that, a script is not the right tool.
const MAX_ROWS: u64 = 50_000;
/// Shorter numbers are equal by chance.
const TELLING_LENGTH: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExclusionReason {
    ChangedInSource,
    DeletedInSource,
    KeyTaken,
    MaskedValue,
    /// Its value cannot be written in SQL.
    Unwritable,
    /// Its key has an empty column.
    EmptyKey,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludedRow {
    pub table: TableRef,
    pub kind: RowChangeKind,
    pub key: Vec<Cell>,
    pub reason: ExclusionReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TableExclusion {
    NoKey,
    KeyChanged,
    KeyMasked,
    SourceSchemaChanged,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludedTable {
    pub table: TableRef,
    pub reason: TableExclusion,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UncomparedColumns {
    pub table: TableRef,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchReturn {
    pub migration: GeneratedMigration,
    /// To run after the migration.
    pub data: String,
    pub included: ChangeCounts,
    /// Rows that the source already holds in their new state.
    pub already_applied: u64,
    pub excluded_rows: Vec<ExcludedRow>,
    pub excluded_tables: Vec<ExcludedTable>,
    pub uncompared_columns: Vec<UncomparedColumns>,
    /// The schema of the source moved since the branch was created: the
    /// migration was not written for it.
    pub is_source_schema_changed: bool,
    /// Masked numbers and dates carry no mark: one copied by hand to another
    /// row passes for a real value.
    pub has_unmarked_masks: bool,
}

struct TableWork {
    request: DiffRequest,
    changes: Vec<RowChange>,
}

/// The caller holds [`BranchStore::enter`].
pub async fn write_return(
    store: &BranchStore,
    sessions: &SessionManager,
    record: &BranchRecord,
    source: &SourceDatabase,
) -> Result<BranchReturn, ServiceError> {
    let (before, after) = schema::both(store, sessions, record).await?;
    let migration = generate_migration(&before, &after)?;
    if carries_mask(&Cell::Text(migration.up.clone())) {
        return Err(code("branch_return_masked"));
    }
    super::source_file(source)?;
    let live = schema::capture(sessions, &untouched(&source.config)).await?;
    let is_source_schema_changed =
        compare_schemas(&before, &live, &CompareOptions::default())?.has_changes;

    let mut script = Script::default();
    let branch = OpenBranch::open(store, sessions, record).await?;
    let gathered = gather(&branch, record, &mut script).await;
    branch.work.close().await;
    let tables = gathered?;

    let rows = SourceRows::open(store, sessions, record, source).await?;
    let written = script.write(&rows, record, tables).await;
    rows.close().await;
    written?;

    let has_unmarked_masks = record.masks.iter().any(|mask| {
        mask.strategy == MaskStrategy::Substitute
            && after
                .tables
                .values()
                .filter(|table| table.table_name == mask.table.name)
                .flat_map(|table| &table.columns)
                .any(|column| column.name == mask.column && is_unmarked(&column.data_type))
    });
    Ok(BranchReturn {
        migration,
        data: script.statements(),
        included: script.included,
        already_applied: script.already_applied,
        excluded_rows: script.excluded_rows,
        excluded_tables: script.excluded_tables,
        uncompared_columns: script.uncompared_columns,
        is_source_schema_changed,
        has_unmarked_masks,
    })
}

fn is_unmarked(data_type: &str) -> bool {
    let data_type = data_type.to_ascii_uppercase();
    !["CHAR", "TEXT", "CLOB", "JSON", "UUID", "BLOB", "STRING"]
        .iter()
        .any(|marked| data_type.contains(marked))
}

/// The tables with changes, each after those that it references.
async fn gather(
    branch: &OpenBranch,
    record: &BranchRecord,
    script: &mut Script,
) -> Result<Vec<TableWork>, ServiceError> {
    let engine = engine(&branch.work)?;
    let mut gathered = Vec::new();
    let mut total = 0;
    for table in referenced_first(branch) {
        let (listed, work) = &branch.work_tables[&table];
        let base = branch.base_tables.get(&table).map(|(_, schema)| schema);
        if listed.is_virtual {
            continue;
        }
        let comparison = match compare_table(&table, base, work, &record.masks) {
            Ok(comparison) => comparison,
            Err(reason) => {
                if branch.keyless_differs(&table).await? {
                    script.excluded_tables.push(ExcludedTable {
                        table,
                        reason: match reason {
                            KeylessReason::KeyChanged => TableExclusion::KeyChanged,
                            _ => TableExclusion::NoKey,
                        },
                    });
                }
                continue;
            }
        };
        if !comparison.uncompared_columns.is_empty() {
            script.uncompared_columns.push(UncomparedColumns {
                table: table.clone(),
                columns: comparison.uncompared_columns,
            });
        }
        let request = comparison.request;
        let counts = engine
            .count_changes(branch.work.session, &branch.witness, &request)
            .await?;
        total += counts.total();
        if total > MAX_ROWS {
            return Err(code("branch_return_too_large"));
        }
        if counts.total() == 0 {
            continue;
        }
        let changes = engine
            .list_changes(
                branch.work.session,
                &branch.witness,
                &request,
                0,
                counts.total(),
            )
            .await?;
        gathered.push(TableWork { request, changes });
    }
    Ok(gathered)
}

fn referenced_first(branch: &OpenBranch) -> Vec<TableRef> {
    let mut waiting: Vec<TableRef> = branch.work_tables.keys().cloned().collect();
    waiting.sort();
    let mut placed: HashSet<String> = HashSet::new();
    let mut ordered = Vec::with_capacity(waiting.len());
    let folded = |table: &TableRef, name: &str| {
        let schema = table.schema.as_deref().unwrap_or_default();
        format!("{}.{}", schema.to_lowercase(), name.to_lowercase())
    };
    while !waiting.is_empty() {
        let known: HashSet<String> = waiting
            .iter()
            .map(|table| folded(table, &table.name))
            .collect();
        let ready = waiting
            .iter()
            .position(|table| {
                branch.work_tables[table].1.foreign_keys.iter().all(|key| {
                    let parent = folded(table, &key.referenced_table);
                    parent == folded(table, &table.name)
                        || placed.contains(&parent)
                        || !known.contains(&parent)
                })
            })
            // Tables that reference one another: no order suits them all.
            .unwrap_or(0);
        let table = waiting.remove(ready);
        placed.insert(folded(&table, &table.name));
        ordered.push(table);
    }
    ordered
}

#[derive(Default)]
struct Script {
    inserts: Vec<String>,
    updates: Vec<String>,
    /// One list per table: they run in the reverse order.
    deletes: Vec<Vec<String>>,
    included: ChangeCounts,
    already_applied: u64,
    excluded_rows: Vec<ExcludedRow>,
    excluded_tables: Vec<ExcludedTable>,
    uncompared_columns: Vec<UncomparedColumns>,
}

impl Script {
    /// Deletions first, so that what they free can be used again.
    fn statements(&self) -> String {
        self.deletes
            .iter()
            .rev()
            .flatten()
            .chain(&self.inserts)
            .chain(&self.updates)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn write(
        &mut self,
        source: &SourceRows,
        record: &BranchRecord,
        tables: Vec<TableWork>,
    ) -> Result<(), ServiceError> {
        for TableWork { request, changes } in tables {
            let conflicts = match source.state(&request) {
                SourceState::Compared => source.conflicts(record, &request, &changes).await?,
                SourceState::NewTable => vec![None; changes.len()],
                state => {
                    self.excluded_tables.push(ExcludedTable {
                        table: request.table,
                        reason: match state {
                            SourceState::KeyMasked => TableExclusion::KeyMasked,
                            _ => TableExclusion::SourceSchemaChanged,
                        },
                    });
                    continue;
                }
            };
            let writer = RowWriter {
                engine: source.engine()?,
                request: &request,
            };
            let mut deletes = Vec::new();
            for (change, conflict) in changes.iter().zip(conflicts) {
                let written = match conflict {
                    Some(Conflict::AlreadyApplied) => {
                        self.already_applied += 1;
                        continue;
                    }
                    Some(Conflict::ChangedInSource) => Err(ExclusionReason::ChangedInSource),
                    Some(Conflict::DeletedInSource) => Err(ExclusionReason::DeletedInSource),
                    Some(Conflict::KeyTaken) => Err(ExclusionReason::KeyTaken),
                    None => writer.write(change),
                };
                match (written, change.kind) {
                    (Err(reason), kind) => self.excluded_rows.push(ExcludedRow {
                        table: request.table.clone(),
                        kind,
                        key: change.key.clone(),
                        reason,
                    }),
                    (Ok(sql), RowChangeKind::Inserted) => {
                        self.included.inserted += 1;
                        self.inserts.push(sql);
                    }
                    (Ok(sql), RowChangeKind::Updated) => {
                        self.included.updated += 1;
                        self.updates.push(sql);
                    }
                    (Ok(sql), RowChangeKind::Deleted) => {
                        self.included.deleted += 1;
                        deletes.push(sql);
                    }
                }
            }
            self.deletes.push(deletes);
        }
        Ok(())
    }
}

struct RowWriter<'a> {
    engine: &'a dyn BranchEngine,
    request: &'a DiffRequest,
}

impl RowWriter<'_> {
    fn is_masked(&self, rank: usize) -> bool {
        self.request
            .masked
            .contains(&self.request.columns[rank].name)
    }

    fn literal(&self, cell: &Cell, column: &DiffColumn) -> Result<String, ExclusionReason> {
        self.engine
            .literal(cell, &column.data_type)
            .ok_or(ExclusionReason::Unwritable)
    }

    /// Whether a value comes from a mask: by its mark, because its column held
    /// it, or because it is that of a masked column of the same row.
    fn is_substitute(&self, change: &RowChange, rank: usize, cell: &Cell) -> bool {
        if carries_mask(cell) || change.substitutes.contains(&rank) {
            return true;
        }
        let (Cell::Number(text) | Cell::Text(text)) = cell else {
            return false;
        };
        if text.trim_start_matches('-').len() < TELLING_LENGTH {
            return false;
        }
        let same_text = |other: &Cell| match other {
            Cell::Number(other) | Cell::Text(other) => other == text,
            _ => false,
        };
        (0..self.request.columns.len()).any(|other| {
            let holds = |row: &Option<Vec<Cell>>| {
                row.as_ref().is_some_and(|cells| same_text(&cells[other]))
            };
            self.is_masked(other)
                && (holds(&change.before)
                    || (change.substitutes.contains(&other) && holds(&change.after)))
        })
    }

    /// The row as it was, in the columns that hold the values of the source.
    fn guard(&self, before: &[Cell], ranks: impl Iterator<Item = usize>) -> Vec<String> {
        ranks
            .filter(|&rank| !self.is_masked(rank) && !self.request.columns[rank].added)
            .filter_map(|rank| {
                let column = &self.request.columns[rank];
                let value = self.engine.literal(&before[rank], &column.data_type)?;
                Some(format!(
                    "{} IS NOT DISTINCT FROM {value}",
                    quote(&column.name)
                ))
            })
            .collect()
    }

    fn write(&self, change: &RowChange) -> Result<String, ExclusionReason> {
        let request = self.request;
        let table = self.engine.quote_table(&request.table);
        if change.key.contains(&Cell::Null) {
            return Err(ExclusionReason::EmptyKey);
        }
        let mut conditions = Vec::new();
        for (name, cell) in request.key.iter().zip(&change.key) {
            let column = request
                .columns
                .iter()
                .find(|column| column.name == *name)
                .ok_or(ExclusionReason::Unwritable)?;
            conditions.push(format!("{} = {}", quote(name), self.literal(cell, column)?));
        }
        let is_key = |rank: &usize| request.key.contains(&request.columns[*rank].name);
        let all = 0..request.columns.len();
        match (change.kind, &change.before, &change.after) {
            (RowChangeKind::Inserted, _, Some(after)) => {
                let mut names = Vec::new();
                let mut values = Vec::new();
                for (rank, (column, cell)) in request.columns.iter().zip(after).enumerate() {
                    if self.is_substitute(change, rank, cell) {
                        return Err(ExclusionReason::MaskedValue);
                    }
                    names.push(quote(&column.name));
                    values.push(self.literal(cell, column)?);
                }
                Ok(format!(
                    "INSERT INTO {table} ({}) VALUES ({});",
                    names.join(", "),
                    values.join(", ")
                ))
            }
            (RowChangeKind::Updated, Some(before), Some(after)) => {
                let changed: Vec<usize> = all.filter(|&rank| before[rank] != after[rank]).collect();
                let mut assignments = Vec::new();
                for &rank in &changed {
                    if self.is_substitute(change, rank, &after[rank]) {
                        return Err(ExclusionReason::MaskedValue);
                    }
                    let column = &request.columns[rank];
                    let value = self.literal(&after[rank], column)?;
                    assignments.push(format!("{} = {value}", quote(&column.name)));
                }
                conditions
                    .extend(self.guard(before, changed.into_iter().filter(|rank| !is_key(rank))));
                Ok(format!(
                    "UPDATE {table} SET {} WHERE {};",
                    assignments.join(", "),
                    conditions.join(" AND ")
                ))
            }
            (RowChangeKind::Deleted, Some(before), _) => {
                conditions.extend(self.guard(before, all.filter(|rank| !is_key(rank))));
                Ok(format!(
                    "DELETE FROM {table} WHERE {};",
                    conditions.join(" AND ")
                ))
            }
            _ => Err(ExclusionReason::Unwritable),
        }
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
