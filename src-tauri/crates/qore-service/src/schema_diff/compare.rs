// SPDX-License-Identifier: BUSL-1.1

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use qore_core::types::SchemaGap;
use qore_sql::ddl::{
    AlterOp, ColumnDef, ColumnDifferences, DdlDialect, Renames, TableDefinition, diff_tables,
};
use serde::{Deserialize, Serialize};

use super::{SchemaSnapshot, legacy};
use crate::error::ServiceError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TableStatus {
    Added,
    Removed,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnChangeKind {
    Added,
    Removed,
    TypeChanged,
    NullabilityChanged,
    DefaultChanged,
    CommentChanged,
    IdentityChanged,
    ExpressionChanged,
    CollationChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ColumnChange {
    pub kind: ColumnChangeKind,
    pub column: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectChangeKind {
    Added,
    Removed,
    Modified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectChange {
    pub kind: ObjectChangeKind,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableChange {
    /// `database.schema.table`, or `schema.table` across databases.
    pub key: String,
    pub table: String,
    pub schema: Option<String>,
    pub status: TableStatus,
    pub columns: Vec<ColumnChange>,
    pub indexes: Vec<ObjectChange>,
    pub foreign_keys: Vec<ObjectChange>,
    pub checks: Vec<ObjectChange>,
    pub primary_key: Vec<ObjectChange>,
    pub is_comment_changed: bool,
}

/// What the comparison leaves out, unless it is known to be the same.
#[derive(Debug, Clone, Serialize)]
pub struct Uncompared {
    pub key: String,
    pub gaps: Vec<SchemaGap>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeltaSummary {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaDelta {
    pub changes: Vec<TableChange>,
    pub has_changes: bool,
    pub summary: DeltaSummary,
    pub uncompared: Vec<Uncompared>,
    /// One side was captured by a version that read less of a table: what it
    /// lacks counts as unchanged.
    pub is_legacy: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompareOptions {
    /// Matches the tables of two databases that do not have the same name.
    pub ignore_database: bool,
    /// Tables to leave out, by their full key: those that could not be read.
    pub ignore_tables: Vec<String>,
}

pub(super) fn dialect_of(snapshot: &SchemaSnapshot) -> Result<DdlDialect, ServiceError> {
    DdlDialect::from_driver_id(&snapshot.driver).ok_or_else(|| {
        ServiceError::Message(format!(
            "Schemas cannot be compared for the driver {}",
            snapshot.driver
        ))
    })
}

/// The tables to compare `live` with, completed when they come from a version
/// that read less.
pub(super) fn comparable<'a>(
    snapshot: &'a SchemaSnapshot,
    live: &SchemaSnapshot,
) -> Cow<'a, BTreeMap<String, TableDefinition>> {
    if !snapshot.is_legacy() || live.is_legacy() {
        return Cow::Borrowed(&snapshot.tables);
    }
    Cow::Owned(
        snapshot
            .tables
            .iter()
            .map(|(key, table)| {
                let table = match live.tables.get(key) {
                    Some(current) => legacy::complete(table, current),
                    None => table.clone(),
                };
                (key.clone(), table)
            })
            .collect(),
    )
}

/// What separates `right`, the current schema, from `left`, the reference.
pub fn compare_schemas(
    left: &SchemaSnapshot,
    right: &SchemaSnapshot,
    options: &CompareOptions,
) -> Result<SchemaDelta, ServiceError> {
    let dialect = dialect_of(right)?;
    if dialect_of(left)? != dialect {
        return Err(ServiceError::Message(
            "Both schemas must come from the same database driver.".to_string(),
        ));
    }
    let (before, after) = (comparable(left, right), comparable(right, left));
    let ignored: HashSet<String> = options
        .ignore_tables
        .iter()
        .map(|key| match options.ignore_database {
            true => without_database(key).to_string(),
            false => key.clone(),
        })
        .collect();
    let index = |tables: &'_ BTreeMap<String, TableDefinition>| {
        tables
            .iter()
            .map(|(key, table)| match options.ignore_database {
                true => (
                    format!(
                        "{}.{}",
                        table.namespace.schema.as_deref().unwrap_or_default(),
                        table.table_name
                    ),
                    table.clone(),
                ),
                false => (key.clone(), table.clone()),
            })
            .filter(|(key, _)| !ignored.contains(key))
            .collect::<BTreeMap<_, _>>()
    };
    let (before, after) = (index(&before), index(&after));

    let mut changes = Vec::new();
    let mut uncompared = Vec::new();
    let mut summary = DeltaSummary::default();
    for key in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let (old, new) = (before.get(key), after.get(key));
        let Some(table) = new.or(old) else { continue };
        let (status, ops) = match (old, new) {
            (Some(old), Some(new)) => {
                let is_same = |gap: &SchemaGap| {
                    gap.detail.is_some() && old.gaps.contains(gap) && new.gaps.contains(gap)
                };
                let mut gaps: Vec<SchemaGap> = Vec::new();
                for gap in old.gaps.iter().chain(&new.gaps) {
                    if !is_same(gap) && !gaps.contains(gap) {
                        gaps.push(gap.clone());
                    }
                }
                if !gaps.is_empty() {
                    uncompared.push(Uncompared {
                        key: key.clone(),
                        gaps,
                    });
                }
                let ops = diff_tables(old, new, dialect, &Renames::default());
                if ops.is_empty() {
                    continue;
                }
                summary.modified += 1;
                (TableStatus::Modified, ops)
            }
            (Some(_), None) => {
                summary.removed += 1;
                (TableStatus::Removed, Vec::new())
            }
            _ => {
                summary.added += 1;
                (TableStatus::Added, Vec::new())
            }
        };
        let mut change = TableChange {
            key: key.clone(),
            table: table.table_name.clone(),
            schema: table.namespace.schema.clone(),
            status,
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            primary_key: Vec::new(),
            is_comment_changed: false,
        };
        for op in &ops {
            describe(op, dialect, &mut change);
        }
        changes.push(change);
    }
    Ok(SchemaDelta {
        has_changes: !changes.is_empty(),
        changes,
        summary,
        uncompared,
        is_legacy: left.is_legacy() || right.is_legacy(),
    })
}

fn without_database(key: &str) -> &str {
    key.split_once('.').map_or(key, |(_, rest)| rest)
}

fn describe(op: &AlterOp, dialect: DdlDialect, change: &mut TableChange) {
    use ObjectChangeKind::{Added, Removed};
    match op {
        AlterOp::AddColumn { column } => {
            // An expression changes by dropping the column and adding it back.
            let dropped = change.columns.iter_mut().find(|other| {
                other.kind == ColumnChangeKind::Removed && other.column == column.name
            });
            match dropped {
                Some(dropped) => dropped.kind = ColumnChangeKind::ExpressionChanged,
                None => change.columns.push(ColumnChange {
                    kind: ColumnChangeKind::Added,
                    column: column.name.clone(),
                    detail: Some(column.full_type()),
                }),
            }
        }
        AlterOp::DropColumn { column } => change.columns.push(ColumnChange {
            kind: ColumnChangeKind::Removed,
            column: column.name.clone(),
            detail: None,
        }),
        AlterOp::AlterColumn { before, after } => {
            change
                .columns
                .extend(column_changes(before, after, dialect));
        }
        AlterOp::AddIndex { index } => note(&mut change.indexes, Added, &index.name),
        AlterOp::DropIndex { index } => note(&mut change.indexes, Removed, &index.name),
        AlterOp::AddForeignKey { foreign_key } => {
            note(&mut change.foreign_keys, Added, &foreign_key.label());
        }
        AlterOp::DropForeignKey { foreign_key } => {
            note(&mut change.foreign_keys, Removed, &foreign_key.label());
        }
        AlterOp::AddCheck { check } => note(
            &mut change.checks,
            Added,
            check.name.as_deref().unwrap_or(&check.expression),
        ),
        AlterOp::DropCheck { check } => note(
            &mut change.checks,
            Removed,
            check.name.as_deref().unwrap_or(&check.expression),
        ),
        AlterOp::AddPrimaryKey { columns, .. } => {
            note(&mut change.primary_key, Added, &columns.join(", "));
        }
        AlterOp::DropPrimaryKey { columns, .. } => {
            note(&mut change.primary_key, Removed, &columns.join(", "));
        }
        AlterOp::SetTableComment { .. } => change.is_comment_changed = true,
        AlterOp::RenameColumn { .. } | AlterOp::RenameTable { .. } => {}
    }
}

/// An object that is dropped and added again under its name has changed.
fn note(changes: &mut Vec<ObjectChange>, kind: ObjectChangeKind, name: &str) {
    let previous = changes
        .iter_mut()
        .find(|other| other.name == name && other.kind == ObjectChangeKind::Removed);
    match previous {
        Some(previous) if kind == ObjectChangeKind::Added => {
            previous.kind = ObjectChangeKind::Modified;
        }
        _ => changes.push(ObjectChange {
            kind,
            name: name.to_string(),
        }),
    }
}

fn column_changes(before: &ColumnDef, after: &ColumnDef, dialect: DdlDialect) -> Vec<ColumnChange> {
    let differences = ColumnDifferences::between(before, after, dialect);
    let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "∅".to_string());
    let nullability = |column: &ColumnDef| if column.nullable { "NULL" } else { "NOT NULL" };
    let identity = |column: &ColumnDef| match (&column.identity, column.is_auto_increment) {
        (Some(identity), _) => identity.clone(),
        (None, true) => "AUTO_INCREMENT".to_string(),
        (None, false) => "∅".to_string(),
    };
    let mut changes = Vec::new();
    let mut push = |kind, detail: Option<String>| {
        changes.push(ColumnChange {
            kind,
            column: after.name.clone(),
            detail,
        });
    };
    if differences.data_type {
        let detail = format!("{} → {}", before.full_type(), after.full_type());
        push(ColumnChangeKind::TypeChanged, Some(detail));
    }
    if differences.nullable {
        let detail = format!("{} → {}", nullability(before), nullability(after));
        push(ColumnChangeKind::NullabilityChanged, Some(detail));
    }
    if differences.default_value {
        let detail = format!(
            "{} → {}",
            text(&before.default_value),
            text(&after.default_value)
        );
        push(ColumnChangeKind::DefaultChanged, Some(detail));
    }
    if differences.identity || differences.auto_increment {
        let detail = format!("{} → {}", identity(before), identity(after));
        push(ColumnChangeKind::IdentityChanged, Some(detail));
    }
    if differences.collation {
        let detail = format!("{} → {}", text(&before.collation), text(&after.collation));
        push(ColumnChangeKind::CollationChanged, Some(detail));
    }
    if differences.comment {
        push(ColumnChangeKind::CommentChanged, None);
    }
    changes
}
