// SPDX-License-Identifier: BUSL-1.1

use std::collections::{BTreeMap, HashSet};

use qore_core::types::SchemaGap;
use qore_sql::ddl::{
    AlterOp, DdlDialect, DdlScript, DdlWarning, Renames, TableDefinition, TableId, alter_table,
    create_tables, crossing_keys, describe_gap, diff_tables, drop_table, referenced_first,
};
use serde::Serialize;

use super::SchemaSnapshot;
use super::compare::{comparable, dialect_of};
use crate::error::ServiceError;

type Tables = BTreeMap<String, TableDefinition>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedMigration {
    pub up: String,
    pub down: String,
    pub warnings: Vec<DdlWarning>,
    /// `down` holds statements that would bring back a structure without its
    /// data: they are commented out.
    pub has_irreversible: bool,
    /// The two schemas are the same.
    pub is_empty: bool,
    /// What `up` does not do. The schemas differ there and the script does not
    /// say so: it must not be kept.
    pub unexpressed: Vec<String>,
}

/// Writes what turns `before` into `after`, and back.
pub fn generate_migration(
    before: &SchemaSnapshot,
    after: &SchemaSnapshot,
) -> Result<GeneratedMigration, ServiceError> {
    let dialect = dialect_of(after)?;
    if dialect_of(before)? != dialect {
        return Err(ServiceError::Message(
            "Both schemas must come from the same database driver.".to_string(),
        ));
    }
    let old = portable(&comparable(before, after), before, dialect);
    let new = portable(&comparable(after, before), after, dialect);

    let forth = Changes::between(&old, &new, dialect);
    let back = Changes::between(&new, &old, dialect);
    let is_empty = forth.is_empty();
    let (up, down) = (forth.write(false), back.write(true));

    let all: Vec<&str> = up.steps.iter().map(|step| step.sql.as_str()).collect();
    let mut reversible: Vec<String> = Vec::new();
    let mut lossy: Vec<String> = Vec::new();
    for step in &down.steps {
        match step.is_lossy {
            true => lossy.push(commented(&step.sql)),
            false => reversible.push(step.sql.clone()),
        }
    }
    let has_irreversible = !lossy.is_empty();
    if !down.unexpressed.is_empty() {
        reversible.push(commented(&format!(
            "Not reverted, this database cannot do it in place: {}",
            down.unexpressed.join(", ")
        )));
    }
    if has_irreversible {
        lossy.insert(
            0,
            commented(
                "The statements below are IRREVERSIBLE (data loss) and are commented out.\n\
                 Review and complete the rollback manually before applying.",
            ),
        );
        reversible.push(lossy.join("\n"));
    }

    let mut warnings = up.warnings;
    for warning in down.warnings {
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
    Ok(GeneratedMigration {
        up: all.join("\n\n"),
        down: reversible.join("\n\n"),
        warnings,
        has_irreversible,
        is_empty,
        unexpressed: up.unexpressed,
    })
}

/// A migration is applied to databases that do not all have the name of this
/// one, and the runner selects the target. Only MySQL writes that name.
fn portable(tables: &Tables, snapshot: &SchemaSnapshot, dialect: DdlDialect) -> Tables {
    let mut tables = tables.clone();
    let Some(database) = snapshot.database.as_ref().filter(|_| dialect.is_mysql()) else {
        return tables;
    };
    for table in tables.values_mut() {
        if table.namespace.database == *database {
            table.namespace.database.clear();
        }
    }
    tables
}

fn commented(sql: &str) -> String {
    sql.lines()
        .map(|line| format!("-- {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

struct Step {
    sql: String,
    /// Gives back a structure whose data is gone, or needs one that does.
    is_lossy: bool,
}

#[derive(Default)]
struct Script {
    steps: Vec<Step>,
    warnings: Vec<DdlWarning>,
    unexpressed: Vec<String>,
}

impl Script {
    fn add(&mut self, written: DdlScript, is_lossy: bool) {
        for warning in written.warnings {
            self.warn(warning);
        }
        self.unexpressed.extend(written.unexpressed);
        if !written.statements.is_empty() {
            self.steps.push(Step {
                sql: written.statements.join("\n"),
                is_lossy,
            });
        }
    }

    fn warn(&mut self, warning: DdlWarning) {
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }
}

/// Everything that turns one set of tables into another.
struct Changes<'a> {
    dialect: DdlDialect,
    /// Those they point to come first.
    created: Vec<&'a TableDefinition>,
    /// Those that point to them come first.
    dropped: Vec<&'a TableDefinition>,
    modified: Vec<(&'a TableDefinition, &'a TableDefinition, Vec<AlterOp>)>,
}

impl<'a> Changes<'a> {
    fn between(before: &'a Tables, after: &'a Tables, dialect: DdlDialect) -> Self {
        let only_in = |some: &'a Tables, others: &Tables| -> Vec<&'a TableDefinition> {
            some.iter()
                .filter(|(key, _)| !others.contains_key(*key))
                .map(|(_, table)| table)
                .collect()
        };
        let mut dropped = referenced_first(only_in(before, after), dialect);
        dropped.reverse();
        Self {
            dialect,
            created: referenced_first(only_in(after, before), dialect),
            dropped,
            modified: before
                .iter()
                .filter_map(|(key, old)| {
                    let new = after.get(key)?;
                    let ops = diff_tables(old, new, dialect, &Renames::default());
                    (!ops.is_empty()).then_some((old, new, ops))
                })
                .collect(),
        }
    }

    fn is_empty(&self) -> bool {
        self.created.is_empty() && self.dropped.is_empty() && self.modified.is_empty()
    }

    /// Foreign keys go first and come back last, so that no statement meets a
    /// table or a unique key that is no longer, or not yet, there. Tables are
    /// dropped before any is created: a table renamed by hand keeps the names
    /// of its indexes, which must be free again. `splits` puts what is lossy in
    /// steps of its own, which come after the others of the same table.
    fn write(&self, splits: bool) -> Script {
        let dialect = self.dialect;
        let mut script = Script::default();
        let mut dropped_keys: Vec<(&TableDefinition, Vec<AlterOp>, bool)> = Vec::new();
        let mut changes: Vec<(&TableDefinition, Vec<AlterOp>, bool)> = Vec::new();
        let mut added_keys: Vec<(&TableDefinition, Vec<AlterOp>, bool)> = Vec::new();

        for (table, key) in crossing_keys(self.dropped.iter().rev().copied(), dialect) {
            let op = AlterOp::DropForeignKey {
                foreign_key: key.clone(),
            };
            dropped_keys.push((table, vec![op], false));
        }
        let recreated: HashSet<TableId> = self
            .created
            .iter()
            .map(|table| TableId::of(table, dialect))
            .collect();
        for (_, new, ops) in &self.modified {
            let columns = LossyColumns::of(ops);
            let is_lossy = |op: &AlterOp| match op {
                AlterOp::AddForeignKey { foreign_key } => {
                    recreated.contains(&TableId::referenced_by(foreign_key, new, dialect))
                        || columns.reach(op)
                }
                _ => columns.reach(op),
            };
            let is_key_lossy = ops
                .iter()
                .any(|op| matches!(op, AlterOp::AddPrimaryKey { .. }) && is_lossy(op));
            for part in [false, true] {
                let (mut first, mut middle, mut last) = (Vec::new(), Vec::new(), Vec::new());
                for op in ops {
                    let is_part = splits
                        && match op {
                            // Without its replacement, the table would have none.
                            AlterOp::DropPrimaryKey { columns, .. } => {
                                is_key_lossy && !drops_any(ops, columns)
                            }
                            _ => is_lossy(op),
                        };
                    if is_part != part {
                        continue;
                    }
                    match op {
                        AlterOp::DropForeignKey { .. } if dialect.can_add_foreign_keys() => {
                            first.push(op.clone());
                        }
                        AlterOp::AddForeignKey { .. } if dialect.can_add_foreign_keys() => {
                            last.push(op.clone());
                        }
                        _ => middle.push(op.clone()),
                    }
                }
                dropped_keys.push((new, first, part));
                changes.push((new, middle, part));
                added_keys.push((new, last, part));
            }
        }

        for (table, ops, is_lossy) in dropped_keys {
            script.add(alter_table(table, &ops, dialect), is_lossy);
        }
        for table in &self.dropped {
            let statement = drop_table(&table.namespace, &table.table_name, dialect);
            let written = DdlScript {
                statements: vec![statement],
                ..Default::default()
            };
            script.add(written, false);
            if !splits {
                script.warn(deleted(&table.table_name));
            }
        }
        for (table, ops, is_lossy) in changes {
            for op in &ops {
                match op {
                    AlterOp::DropColumn { column } if !splits && column.generated.is_none() => {
                        script.warn(deleted(&format!("{}.{}", table.table_name, column.name)));
                    }
                    _ => {}
                }
            }
            script.add(alter_table(table, &ops, dialect), is_lossy);
        }
        let (created, crossing) = create_tables(&self.created, dialect);
        for (table, written) in created {
            script.add(written, true);
            warn_of_gaps(&mut script, table, &table.gaps);
        }
        for (_, written) in crossing {
            script.add(written, true);
        }
        for (table, ops, is_lossy) in added_keys {
            script.add(alter_table(table, &ops, dialect), is_lossy);
        }
        for (old, new, _) in &self.modified {
            let gaps: Vec<SchemaGap> = new
                .gaps
                .iter()
                .filter(|gap| !old.gaps.contains(gap))
                .cloned()
                .collect();
            warn_of_gaps(&mut script, new, &gaps);
        }
        script
    }
}

/// The columns that changes bring back empty, and those computed from them.
struct LossyColumns<'a>(HashSet<&'a str>);

impl<'a> LossyColumns<'a> {
    fn of(ops: &'a [AlterOp]) -> Self {
        let mut lossy = Self(HashSet::new());
        // A computed column comes after those it reads.
        for op in ops {
            if let AlterOp::AddColumn { column } = op
                && (column.generated.is_none() || lossy.reach(op))
            {
                lossy.0.insert(column.name.as_str());
            }
        }
        lossy
    }

    /// Whether the change is one of them, or needs one of them.
    fn reach(&self, op: &AlterOp) -> bool {
        let any = |columns: &[String]| columns.iter().any(|name| self.0.contains(name.as_str()));
        let named = |text: &str| self.0.iter().any(|name| text.contains(name));
        match op {
            AlterOp::AddColumn { column } => {
                self.0.contains(column.name.as_str())
                    || column
                        .generated
                        .as_ref()
                        .is_some_and(|generated| named(&generated.expression))
            }
            AlterOp::AddIndex { index } => {
                any(&index.columns)
                    || index.body.as_deref().is_some_and(named)
                    || index.predicate.as_deref().is_some_and(named)
            }
            AlterOp::AddCheck { check } => named(&check.expression),
            AlterOp::AddPrimaryKey { columns, .. } => any(columns),
            AlterOp::AddForeignKey { foreign_key } => any(&foreign_key.columns),
            _ => false,
        }
    }
}

fn drops_any(ops: &[AlterOp], columns: &[String]) -> bool {
    ops.iter()
        .any(|op| matches!(op, AlterOp::DropColumn { column } if columns.contains(&column.name)))
}

fn deleted(name: &str) -> DdlWarning {
    DdlWarning::new("data.deleted", &[("name", name)])
}

fn warn_of_gaps(script: &mut Script, table: &TableDefinition, gaps: &[SchemaGap]) {
    if gaps.is_empty() {
        return;
    }
    let objects: Vec<String> = gaps.iter().map(describe_gap).collect();
    script.warn(DdlWarning::new(
        "schema.notWritten",
        &[
            ("table", &table.table_name),
            ("objects", &objects.join(", ")),
        ],
    ));
}
