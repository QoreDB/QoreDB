// SPDX-License-Identifier: Apache-2.0

//! Local branches: masked copy of a database and comparison of two copies.

mod compare;
#[cfg(feature = "driver-duckdb")]
mod duckdb;
#[cfg(feature = "driver-sqlite")]
mod sqlite;

use qore_core::branch::{ColumnMask, MaskStrategy, RowChangeKind, TableRef};
use qore_core::error::EngineError;

/// The interface has a message for these.
pub(crate) const CANCELLED: &str = "branch_cancelled";
pub(crate) const TRANSACTION_OPEN: &str = "branch_transaction_open";
pub(crate) const OTHER_DATABASES: &str = "branch_other_databases";
pub(crate) const MASK_REFUSED: &str = "branch_mask_refused";

const CHANGE_KINDS: [RowChangeKind; 3] = [
    RowChangeKind::Inserted,
    RowChangeKind::Updated,
    RowChangeKind::Deleted,
];

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn mask_of<'a>(masks: &'a [ColumnMask], table: &TableRef, column: &str) -> Option<&'a ColumnMask> {
    masks
        .iter()
        .find(|mask| &mask.table == table && mask.column == column)
}

/// The substitutes of one group, held in a temporary table during the copy.
struct GroupColumns<'a> {
    name: &'a str,
    limit: Option<u64>,
    columns: Vec<(&'a TableRef, &'a str)>,
}

fn substituted_groups(masks: &[ColumnMask]) -> Vec<GroupColumns<'_>> {
    let mut groups: Vec<GroupColumns> = Vec::new();
    for mask in masks {
        if mask.strategy != MaskStrategy::Substitute {
            continue;
        }
        let column = (&mask.table, mask.column.as_str());
        match groups.iter_mut().find(|group| group.name == mask.group) {
            Some(group) => {
                group.limit = match (group.limit, mask.limit) {
                    (Some(left), Some(right)) => Some(left.min(right)),
                    (left, right) => left.or(right),
                };
                group.columns.push(column);
            }
            None => groups.push(GroupColumns {
                name: &mask.group,
                limit: mask.limit,
                columns: vec![column],
            }),
        }
    }
    groups
}

fn mask_refused(table: &TableRef, columns: &[&str], cause: &str) -> EngineError {
    EngineError::validation(format!(
        "{MASK_REFUSED}: {}.{}: {cause}",
        table.name,
        columns.join(", ")
    ))
}
