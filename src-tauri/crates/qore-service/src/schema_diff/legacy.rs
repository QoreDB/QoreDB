// SPDX-License-Identifier: BUSL-1.1

use qore_sql::ddl::{ColumnDef, ForeignKeyDef, IndexDef, TableDefinition};

/// Completes a table captured by an older version with what that version could
/// not read, taken from the current table. What it did read is kept, so that
/// a real change still shows; the rest counts as unchanged.
pub(super) fn complete(old: &TableDefinition, current: &TableDefinition) -> TableDefinition {
    let columns = old
        .columns
        .iter()
        .map(|column| {
            match current
                .columns
                .iter()
                .find(|other| other.name == column.name)
            {
                Some(other) => complete_column(column, other),
                None => column.clone(),
            }
        })
        .collect();
    let mut completed = TableDefinition {
        columns,
        foreign_keys: complete_foreign_keys(&old.foreign_keys, &current.foreign_keys),
        indexes: complete_indexes(&old.indexes, &current.indexes),
        checks: current.checks.clone(),
        comment: current.comment.clone(),
        primary_key_name: old
            .primary_key_name
            .clone()
            .or_else(|| current.primary_key_name.clone()),
        primary_key: Vec::new(),
        gaps: current.gaps.clone(),
        ..old.clone()
    };
    let sorted = |table: &TableDefinition| {
        let mut key: Vec<String> = table
            .key_columns()
            .into_iter()
            .map(str::to_string)
            .collect();
        key.sort();
        key
    };
    // Its order was not read.
    if sorted(&completed) == sorted(current) {
        completed.primary_key = current.primary_key.clone();
    }
    completed
}

fn complete_column(old: &ColumnDef, current: &ColumnDef) -> ColumnDef {
    let mut column = ColumnDef {
        nullable: old.nullable,
        is_primary_key: old.is_primary_key,
        is_auto_increment: old.is_auto_increment,
        ..current.clone()
    };
    if !is_same_type(&old.full_type(), &current.full_type()) {
        column.data_type = old.data_type.clone();
        column.length = old.length;
        column.precision = old.precision;
        column.scale = old.scale;
    }
    let bare = |value: &Option<String>| {
        value
            .as_deref()
            .unwrap_or_default()
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '\''))
            .to_string()
    };
    if current.generated.is_none() && bare(&old.default_value) != bare(&current.default_value) {
        column.default_value = old.default_value.clone();
    }
    column
}

/// The lengths of PostgreSQL and SQL Server were lost, and so were the names
/// of enums and the elements of arrays.
fn is_same_type(old: &str, current: &str) -> bool {
    let words = |text: &str| {
        text.to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (old, current) = (words(old), words(current));
    if old == current || old == "user-defined" {
        return true;
    }
    if old == "array" {
        return current.ends_with("[]");
    }
    !old.contains('(') && old == without_arguments(&current)
}

fn without_arguments(data_type: &str) -> String {
    match (data_type.find('('), data_type.rfind(')')) {
        (Some(open), Some(close)) if open < close => {
            format!(
                "{}{}",
                data_type[..open].trim_end(),
                &data_type[close + 1..]
            )
        }
        _ => data_type.to_string(),
    }
}

/// An index on an expression was read without it, or not at all.
fn complete_indexes(old: &[IndexDef], current: &[IndexDef]) -> Vec<IndexDef> {
    let mut indexes: Vec<IndexDef> = old
        .iter()
        .map(|index| {
            current
                .iter()
                .find(|other| {
                    other.name == index.name
                        && other.unique == index.unique
                        && (other.body.is_some() || other.columns == index.columns)
                })
                .unwrap_or(index)
                .clone()
        })
        .collect();
    let is_known = |index: &IndexDef| old.iter().any(|other| other.name == index.name);
    indexes.extend(
        current
            .iter()
            .filter(|index| index.body.is_some() && !is_known(index))
            .cloned(),
    );
    indexes
}

/// Keys came as one entry per pair of columns, sometimes with every column
/// paired to every other, and without their actions.
fn complete_foreign_keys(old: &[ForeignKeyDef], current: &[ForeignKeyDef]) -> Vec<ForeignKeyDef> {
    let mut whole: Vec<ForeignKeyDef> = Vec::new();
    for key in old {
        match whole
            .iter_mut()
            .find(|other| key.name.is_some() && other.name == key.name)
        {
            Some(other) => {
                for (column, target) in key.columns.iter().zip(&key.ref_columns) {
                    if !other.columns.contains(column) && !other.ref_columns.contains(target) {
                        other.columns.push(column.clone());
                        other.ref_columns.push(target.clone());
                    }
                }
            }
            None => whole.push(key.clone()),
        }
    }
    let sorted = |columns: &[String]| {
        let mut columns = columns.to_vec();
        columns.sort();
        columns
    };
    whole
        .into_iter()
        .map(|key| {
            current
                .iter()
                .find(|other| {
                    // SQLite does not name them.
                    (key.name.is_none() || other.name.is_none() || other.name == key.name)
                        && other.ref_table == key.ref_table
                        && sorted(&other.columns) == sorted(&key.columns)
                })
                .cloned()
                .unwrap_or(key)
        })
        .collect()
}
