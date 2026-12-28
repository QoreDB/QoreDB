// SPDX-License-Identifier: BUSL-1.1

//! Writes what brings the changes of a branch back to its source (Pro): a
//! migration for the schema, and a script for the rows. Nothing is run. A row
//! in conflict or that holds a masked value stays out of it, with its reason.
//! The callers check the licence.

use std::collections::HashSet;

use qore_core::branch::{
    BranchEngine, Cell, ChangeCounts, DiffColumn, MaskStrategy, RowChange, RowChangeKind, TableRef,
};
use qore_core::substitution::carries_mask;
use qore_core::types::TriggerListOptions;
use qore_drivers::session_manager::SessionManager;
use serde::Serialize;

use super::changes::{Conflict, KeylessReason, OpenBranch, SourceRows, SourceState, Tables};
use super::return_rows::{RowState, SettledChanges, TableChanges};
use super::{
    BranchRecord, BranchStore, SourceDatabase, code, engine, file_config, schema, untouched,
};
use crate::error::ServiceError;
use crate::schema_diff::{CompareOptions, GeneratedMigration, compare_schemas, generate_migration};

/// Beyond that, a script is not the right tool.
const MAX_ROWS: u64 = 50_000;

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
    /// Its key changed: what the masks hide would be lost with the former row.
    KeyChanged,
    /// Rows of the source that stay there reference it.
    Referenced,
    /// It references a row that stays out.
    ReferenceExcluded,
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
    /// It may hold masked values under another name.
    MaskRenamed,
    /// Backed by a module of the engine.
    Virtual,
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
    /// Tables of the script whose triggers will also run.
    pub tables_with_triggers: Vec<TableRef>,
    /// The schema of the source moved since the branch was created: the
    /// migration was not written for it.
    pub is_source_schema_changed: bool,
    /// Not every masked value can be recognised: a short number, or an emptied
    /// column, copied by hand to another one.
    pub has_unmarked_masks: bool,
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

    let mut report = Report::default();
    let branch = OpenBranch::open(store, sessions, record).await?;
    let gathered = gather(&branch, record, &mut report).await;
    let OpenBranch {
        work, base_tables, ..
    } = branch;
    work.close().await;
    let gathered = gathered?;

    let rows = SourceRows::open(store, sessions, record, source).await?;
    let settled = async {
        let mut changes = SettledChanges {
            tables: first_states(&rows, record, gathered, &mut report).await?,
        };
        let copied = copied_substitutes(store, sessions, record, &base_tables, &changes).await?;
        changes.hold_back_copies(&copied);
        changes.hold_back_moved_rows();
        changes.hold_back_references(&rows).await?;
        let triggers = tables_with_triggers(&rows, &changes).await?;
        Ok::<_, ServiceError>((changes, triggers))
    }
    .await;
    rows.close().await;
    let (changes, tables_with_triggers) = settled?;

    let mut included = ChangeCounts::default();
    let mut already_applied = 0;
    let mut excluded_rows = Vec::new();
    for table in &changes.tables {
        for (change, state) in table.changes.iter().zip(&table.states) {
            match state {
                RowState::Applied => already_applied += 1,
                RowState::Written(_) => match change.kind {
                    RowChangeKind::Inserted => included.inserted += 1,
                    RowChangeKind::Updated => included.updated += 1,
                    RowChangeKind::Deleted => included.deleted += 1,
                },
                RowState::Excluded(reason) => excluded_rows.push(ExcludedRow {
                    table: table.request.table.clone(),
                    kind: change.kind,
                    key: change.key.clone(),
                    reason: *reason,
                }),
            }
        }
    }
    let mut statements = changes.ordered();
    // DuckDB refuses, within a transaction, to use again a key that it freed.
    if record.driver == "sqlite" && !statements.is_empty() {
        statements.insert(0, "BEGIN;");
        statements.push("COMMIT;");
    }
    Ok(BranchReturn {
        migration,
        data: statements.join("\n"),
        has_unmarked_masks: included.total() > 0 && !record.masks.is_empty(),
        included,
        already_applied,
        excluded_rows,
        excluded_tables: report.excluded_tables,
        uncompared_columns: report.uncompared_columns,
        tables_with_triggers,
        is_source_schema_changed,
    })
}

#[derive(Default)]
struct Report {
    excluded_tables: Vec<ExcludedTable>,
    uncompared_columns: Vec<UncomparedColumns>,
}

/// Whether a table may hold, under a name that no mask knows, a column masked
/// under another: a rename reads as a removal and an addition.
fn hides_masked_column(branch: &OpenBranch, record: &BranchRecord, table: &TableRef) -> bool {
    let columns_of = |tables: &Tables, table: &TableRef| {
        tables
            .get(table)
            .map(|(_, schema)| schema.columns.clone())
            .unwrap_or_default()
    };
    let (base, work) = (&branch.base_tables, &branch.work_tables);
    let columns = columns_of(work, table);
    record.masks.iter().any(|mask| {
        let known = columns_of(base, &mask.table);
        let Some(masked) = known.iter().find(|column| column.name == mask.column) else {
            return false;
        };
        let mut suspects = columns
            .iter()
            .filter(|column| column.data_type == masked.data_type);
        if mask.table == *table {
            let is_gone = !columns.iter().any(|column| column.name == mask.column);
            is_gone && suspects.any(|column| !known.iter().any(|old| old.name == column.name))
        } else {
            let is_renamed = !work.contains_key(&mask.table) && !base.contains_key(table);
            is_renamed && suspects.any(|column| column.name == mask.column)
        }
    })
}

/// The changes of every table that can be told apart.
async fn gather(
    branch: &OpenBranch,
    record: &BranchRecord,
    report: &mut Report,
) -> Result<Vec<TableChanges>, ServiceError> {
    let engine = engine(&branch.work)?;
    let mut gathered = Vec::new();
    let mut total = 0;
    for table in referenced_first(branch) {
        let (listed, _) = &branch.work_tables[&table];
        let mut exclude = |reason| {
            report.excluded_tables.push(ExcludedTable {
                table: table.clone(),
                reason,
            });
        };
        if listed.is_virtual {
            // Its module may not answer: it then counts as changed.
            if branch.keyless_differs(&table).await.unwrap_or(true) {
                exclude(TableExclusion::Virtual);
            }
            continue;
        }
        if hides_masked_column(branch, record, &table) {
            exclude(TableExclusion::MaskRenamed);
            continue;
        }
        let comparison = match branch.compare(&table, &record.masks).await? {
            Ok(comparison) => comparison,
            Err(reason) => {
                if branch.keyless_differs(&table).await? {
                    exclude(match reason {
                        KeylessReason::KeyChanged => TableExclusion::KeyChanged,
                        _ => TableExclusion::NoKey,
                    });
                }
                continue;
            }
        };
        if !comparison.uncompared_columns.is_empty() {
            report.uncompared_columns.push(UncomparedColumns {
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
        gathered.push(TableChanges::new(
            request,
            changes,
            &branch.work_tables[&table].1,
        ));
    }
    Ok(gathered)
}

/// Each table after those that it references.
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

/// What becomes of each change when it is looked at alone.
async fn first_states(
    source: &SourceRows,
    record: &BranchRecord,
    gathered: Vec<TableChanges>,
    report: &mut Report,
) -> Result<Vec<TableChanges>, ServiceError> {
    let mut tables = Vec::new();
    for mut table in gathered {
        let conflicts = match source.state(&table.request) {
            SourceState::Compared => {
                source
                    .conflicts(record, &table.request, &table.changes)
                    .await?
            }
            SourceState::NewTable => vec![None; table.changes.len()],
            state => {
                report.excluded_tables.push(ExcludedTable {
                    table: table.request.table,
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
            table: &table,
        };
        table.states = table
            .changes
            .iter()
            .zip(conflicts)
            .map(|(change, conflict)| match conflict {
                Some(Conflict::AlreadyApplied) => RowState::Applied,
                Some(Conflict::ChangedInSource) => {
                    RowState::Excluded(ExclusionReason::ChangedInSource)
                }
                Some(Conflict::DeletedInSource) => {
                    RowState::Excluded(ExclusionReason::DeletedInSource)
                }
                Some(Conflict::KeyTaken) => RowState::Excluded(ExclusionReason::KeyTaken),
                None => match writer.write(change) {
                    Ok(sql) => RowState::Written(sql),
                    Err(reason) => RowState::Excluded(reason),
                },
            })
            .collect();
        tables.push(table);
    }
    Ok(tables)
}

/// Among the values to write, those that a masked column of the witness holds.
/// Numbers and dates carry no mark: this is what gives them away.
async fn copied_substitutes(
    store: &BranchStore,
    sessions: &SessionManager,
    record: &BranchRecord,
    base_tables: &Tables,
    changes: &SettledChanges,
) -> Result<HashSet<String>, ServiceError> {
    let wanted = changes.telling_contents();
    let mut held = HashSet::new();
    if wanted.is_empty() || record.masks.is_empty() {
        return Ok(held);
    }
    let witness = file_config(&record.driver, &store.witness_path(record));
    let file = sessions.open_file(&untouched(&witness)).await?;
    let searched = async {
        for mask in &record.masks {
            let column = base_tables
                .get(&mask.table)
                .and_then(|(_, schema)| {
                    let mut columns = schema.columns.iter();
                    columns.find(|column| column.name == mask.column)
                })
                .filter(|_| mask.strategy == MaskStrategy::Substitute);
            let Some(column) = column else { continue };
            let column = DiffColumn {
                name: column.name.clone(),
                data_type: column.data_type.clone(),
                added: false,
                default_literal: None,
            };
            held.extend(
                engine(&file)?
                    .held_contents(file.session, &mask.table, &column, &wanted)
                    .await?,
            );
        }
        Ok::<_, ServiceError>(())
    }
    .await;
    file.close().await;
    searched?;
    Ok(held)
}

/// The branch already holds what its own triggers wrote: those of the source
/// would write it again.
async fn tables_with_triggers(
    source: &SourceRows,
    changes: &SettledChanges,
) -> Result<Vec<TableRef>, ServiceError> {
    let mut found = Vec::new();
    for table in changes.tables.iter().filter(|table| table.has_statements()) {
        let reference = &table.request.table;
        let Some((listed, _)) = source.tables.get(reference) else {
            continue;
        };
        let options = TriggerListOptions::default();
        let triggers = source
            .file
            .driver
            .list_triggers(source.file.session, &listed.namespace, options)
            .await?
            .triggers;
        if triggers
            .iter()
            .any(|trigger| trigger.table_name.eq_ignore_ascii_case(&reference.name))
        {
            found.push(reference.clone());
        }
    }
    Ok(found)
}

struct RowWriter<'a> {
    engine: &'a dyn BranchEngine,
    table: &'a TableChanges,
}

impl RowWriter<'_> {
    fn is_masked(&self, rank: usize) -> bool {
        let request = &self.table.request;
        request.masked.contains(&request.columns[rank].name)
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
        let Some(content) = cell.telling() else {
            return false;
        };
        (0..self.table.request.columns.len()).any(|other| {
            let holds = |row: &Option<Vec<Cell>>| {
                row.as_ref()
                    .is_some_and(|cells| cells[other].telling().as_ref() == Some(&content))
            };
            self.is_masked(other)
                && (holds(&change.before)
                    || (change.substitutes.contains(&other) && holds(&change.after)))
        })
    }

    /// The row as it was, in the columns that hold the values of the source.
    fn guard(
        &self,
        before: &[Cell],
        after: Option<&[Cell]>,
        ranks: impl Iterator<Item = usize>,
    ) -> Vec<String> {
        let columns = &self.table.request.columns;
        ranks
            .filter(|&rank| !self.is_masked(rank) && !columns[rank].added)
            .filter_map(|rank| {
                let column = &columns[rank];
                let is = |cell: &Cell| {
                    let value = self.engine.literal(cell, &column.data_type)?;
                    let name = quote(&column.name);
                    Some(format!("{name} IS NOT DISTINCT FROM {value}"))
                };
                let was = is(&before[rank])?;
                // A cascade of the source may have moved it already.
                match after.filter(|_| self.table.is_link(rank)) {
                    Some(after) => Some(format!("({was} OR {})", is(&after[rank])?)),
                    None => Some(was),
                }
            })
            .collect()
    }

    fn write(&self, change: &RowChange) -> Result<String, ExclusionReason> {
        let request = &self.table.request;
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
            conditions.push(self.engine.key_condition(
                &quote(name),
                &self.literal(cell, column)?,
                &column.data_type,
            ));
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
                let others = changed.into_iter().filter(|rank| !is_key(rank));
                conditions.extend(self.guard(before, Some(after), others));
                Ok(format!(
                    "UPDATE {table} SET {} WHERE {};",
                    assignments.join(", "),
                    conditions.join(" AND ")
                ))
            }
            (RowChangeKind::Deleted, Some(before), _) => {
                conditions.extend(self.guard(before, None, all.filter(|rank| !is_key(rank))));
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
