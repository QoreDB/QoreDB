// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, HashSet};

use qore_core::types::CheckConstraint;
use serde::{Deserialize, Serialize};

use super::dialect::{is_default_method, is_generated_name};
use super::{ColumnDef, DdlDialect, ForeignKeyDef, IndexDef, TableDefinition};

/// One change to a table. The dropped objects are whole, so that whoever shows
/// or reverts the change knows what it removes.
#[allow(clippy::large_enum_variant)] // A handful of them live at a time.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AlterOp {
    DropForeignKey {
        foreign_key: ForeignKeyDef,
    },
    DropCheck {
        check: CheckConstraint,
    },
    DropIndex {
        index: IndexDef,
    },
    DropPrimaryKey {
        name: Option<String>,
        columns: Vec<String>,
    },
    DropColumn {
        column: ColumnDef,
    },
    RenameColumn {
        from: String,
        to: String,
    },
    AddColumn {
        column: ColumnDef,
    },
    AlterColumn {
        before: ColumnDef,
        after: ColumnDef,
    },
    AddPrimaryKey {
        name: Option<String>,
        columns: Vec<String>,
    },
    AddIndex {
        index: IndexDef,
    },
    AddCheck {
        check: CheckConstraint,
    },
    AddForeignKey {
        foreign_key: ForeignKeyDef,
    },
    SetTableComment {
        before: String,
        comment: String,
    },
    RenameTable {
        from: String,
        to: String,
    },
}

/// Names that changed, which two definitions alone cannot tell from a removal
/// and an addition.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Renames {
    /// Old name, new name.
    pub columns: Vec<(String, String)>,
}

/// What separates two columns of the same name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ColumnDifferences {
    pub data_type: bool,
    pub collation: bool,
    pub nullable: bool,
    pub default_value: bool,
    pub generated: bool,
    pub identity: bool,
    pub auto_increment: bool,
    pub comment: bool,
}

impl ColumnDifferences {
    pub fn between(before: &ColumnDef, after: &ColumnDef, dialect: DdlDialect) -> Self {
        Self {
            data_type: comparable_type(before, dialect) != comparable_type(after, dialect),
            collation: before.collation != after.collation,
            nullable: before.nullable != after.nullable,
            default_value: before.default_text() != after.default_text(),
            generated: before.generated != after.generated,
            identity: before.identity != after.identity,
            // Elsewhere, another field says it.
            auto_increment: (dialect.is_mysql() || dialect == DdlDialect::SqlServer)
                && before.is_auto_increment != after.is_auto_increment,
            comment: before.comment_text() != after.comment_text(),
        }
    }

    pub fn any(self) -> bool {
        self != Self::default()
    }
}

/// MySQL 8.0.19 stopped showing the display width of integers: `int(11)` and
/// `int` are one type. `tinyint(1)` stays apart, being how a boolean is written.
fn comparable_type(column: &ColumnDef, dialect: DdlDialect) -> String {
    let full = column.full_type();
    if !dialect.is_mysql() {
        return full;
    }
    let lower = full.to_ascii_lowercase();
    if lower.starts_with("tinyint(1)") || lower.contains("zerofill") {
        return lower;
    }
    match (lower.find('('), lower.find(')')) {
        (Some(open), Some(close)) if lower[..open].ends_with("int") => {
            format!("{}{}", &lower[..open], &lower[close + 1..])
        }
        // The values of an enum have a case.
        _ if lower.starts_with("enum") || lower.starts_with("set") => full,
        _ => lower,
    }
}

/// Lists what turns `before` into `after`, in an order that can be run: what
/// depends on a column goes before it is dropped, and comes back once the
/// columns are there. The table is renamed last, every other change being
/// written against its first name.
pub fn diff_tables(
    before: &TableDefinition,
    after: &TableDefinition,
    dialect: DdlDialect,
    renames: &Renames,
) -> Vec<AlterOp> {
    let new_names: HashMap<&str, &str> = renames
        .columns
        .iter()
        .filter(|(from, to)| from != to)
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect();
    let old_names: HashMap<&str, &str> = new_names.iter().map(|(from, to)| (*to, *from)).collect();
    let find = |table: &TableDefinition, name: &str| -> Option<ColumnDef> {
        table
            .columns
            .iter()
            .find(|column| column.name == name)
            .cloned()
    };

    let mut dropped = Vec::new();
    let mut renamed = Vec::new();
    let mut changed = Vec::new();
    // Ranked: a foreign key needs the unique key it points to, which may be of
    // this table.
    let mut adds: Vec<(u8, AlterOp)> = Vec::new();
    // Columns that are dropped and added again, along with what covers them.
    let mut replaced: HashSet<String> = HashSet::new();

    for column in &before.columns {
        let name = column.name.as_str();
        // A name that a rename gives to another column does not keep this one.
        let is_kept = find(after, name).is_some() && !old_names.contains_key(name);
        if !is_kept && !new_names.contains_key(name) {
            dropped.push(AlterOp::DropColumn {
                column: column.clone(),
            });
        }
    }
    for column in &after.columns {
        let old_name = old_names.get(column.name.as_str()).copied();
        // The column that had this name may now have another.
        let previous = find(before, old_name.unwrap_or(&column.name)).filter(|previous| {
            old_name.is_some() || !new_names.contains_key(previous.name.as_str())
        });
        let Some(previous) = previous else {
            changed.push(AlterOp::AddColumn {
                column: column.clone(),
            });
            continue;
        };
        let differences = ColumnDifferences::between(&previous, column, dialect);
        if differences.generated {
            replaced.insert(previous.name.clone());
            replaced.insert(column.name.clone());
            dropped.push(AlterOp::DropColumn { column: previous });
            changed.push(AlterOp::AddColumn {
                column: column.clone(),
            });
            continue;
        }
        if let Some(from) = old_name {
            renamed.push(AlterOp::RenameColumn {
                from: from.to_string(),
                to: column.name.clone(),
            });
        }
        let is_covered = after.indexes.iter().any(|index| {
            index.unique && index.predicate.is_none() && index.columns == [column.name.as_str()]
        });
        if column.is_unique && !previous.is_unique && !column.is_primary_key && !is_covered {
            adds.push((
                1,
                AlterOp::AddIndex {
                    index: IndexDef {
                        name: format!("{}_{}_key", before.table_name, column.name),
                        columns: vec![column.name.clone()],
                        unique: true,
                        is_constraint: true,
                        ..Default::default()
                    },
                },
            ));
        }
        if differences.any() {
            // MySQL only counts on a column that already has its key.
            let needs_key =
                dialect.is_mysql() && column.is_auto_increment && !previous.is_auto_increment;
            let op = AlterOp::AlterColumn {
                before: previous,
                after: column.clone(),
            };
            match needs_key {
                true => adds.push((2, op)),
                false => changed.push(op),
            }
        }
    }
    // A computed column goes before those it reads, and comes after them. It
    // may read the computed ones that precede it.
    let is_computed = |op: &AlterOp| {
        matches!(op, AlterOp::DropColumn { column } | AlterOp::AddColumn { column }
            if column.generated.is_some())
    };
    let position = |op: &AlterOp| match op {
        AlterOp::DropColumn { column } => before.columns.iter().position(|c| c.name == column.name),
        _ => None,
    };
    dropped.sort_by_key(|op| (!is_computed(op), std::cmp::Reverse(position(op))));
    changed.sort_by_key(is_computed);

    // Objects follow a renamed column by themselves: both sides are compared
    // under the new names, whichever they use.
    let current = |names: &[String]| -> Vec<String> {
        names
            .iter()
            .map(|name| {
                let name = name.as_str();
                (*new_names.get(name).unwrap_or(&name)).to_string()
            })
            .collect()
    };
    let is_replaced = |names: &[String]| names.iter().any(|name| replaced.contains(name));
    let mentions_replaced = |text: &str| replaced.iter().any(|name| text.contains(name.as_str()));

    let mut drops = Vec::new();

    compare(
        &before.foreign_keys,
        &after.foreign_keys,
        |key| match &key.name {
            Some(name) if !is_generated_name(name, dialect) => name.clone(),
            _ => format!("{:?}", foreign_key_shape(key, before, &current)),
        },
        |old, new| {
            foreign_key_shape(old, before, &current) == foreign_key_shape(new, after, &current)
                && !is_replaced(&old.columns)
        },
        |foreign_key| drops.push(AlterOp::DropForeignKey { foreign_key }),
        |foreign_key| adds.push((3, AlterOp::AddForeignKey { foreign_key })),
    );
    compare(
        &before.checks,
        &after.checks,
        |check| match &check.name {
            Some(name) if !is_generated_name(name, dialect) => name.clone(),
            _ => check.expression.clone(),
        },
        |old, new| old.expression == new.expression && !mentions_replaced(&old.expression),
        |check| drops.push(AlterOp::DropCheck { check }),
        |check| adds.push((2, AlterOp::AddCheck { check })),
    );
    compare(
        &before.indexes,
        &after.indexes,
        |index| match is_generated_name(&index.name, dialect) {
            true => format!("{:?}", current(&index.columns)),
            false => index.name.clone(),
        },
        |old, new| {
            index_shape(old, &current) == index_shape(new, &current)
                && !is_replaced(&old.columns)
                && !old.body.as_deref().is_some_and(mentions_replaced)
        },
        |index| drops.push(AlterOp::DropIndex { index }),
        |index| adds.push((1, AlterOp::AddIndex { index })),
    );

    let owned = |names: Vec<&str>| -> Vec<String> {
        names.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let old_key = owned(before.key_columns());
    let renamed_after = TableDefinition {
        primary_key: current(&after.primary_key),
        columns: after.columns.clone(),
        ..Default::default()
    };
    let new_key = owned(renamed_after.key_columns());
    if current(&old_key) != current(&new_key) || is_replaced(&old_key) {
        // MySQL counts on a column as long as it has a key, so the old one stays
        // until the new one, or another index, is there.
        let is_counting = dialect.is_mysql()
            && before.columns.iter().any(|column| {
                column.is_auto_increment
                    && old_key.contains(&column.name)
                    && (new_names.contains_key(column.name.as_str())
                        || find(after, &column.name).is_some())
            });
        if !old_key.is_empty() {
            let op = AlterOp::DropPrimaryKey {
                name: before.primary_key_name.clone(),
                columns: old_key,
            };
            match (is_counting, new_key.is_empty()) {
                (false, _) => drops.push(op),
                (true, false) => adds.push((0, op)),
                (true, true) => adds.push((2, op)),
            }
        }
        if !new_key.is_empty() {
            adds.push((
                0,
                AlterOp::AddPrimaryKey {
                    name: after
                        .primary_key_name
                        .clone()
                        .filter(|_| !dialect.is_mysql()),
                    columns: new_key,
                },
            ));
        }
    }
    adds.sort_by_key(|(rank, _)| *rank);

    let mut ops = drops;
    ops.extend(dropped);
    ops.extend(renamed);
    ops.extend(changed);
    ops.extend(adds.into_iter().map(|(_, op)| op));
    let comment = |table: &TableDefinition| table.comment.clone().unwrap_or_default();
    if comment(before) != comment(after) {
        ops.push(AlterOp::SetTableComment {
            before: comment(before),
            comment: comment(after),
        });
    }
    if before.table_name != after.table_name {
        ops.push(AlterOp::RenameTable {
            from: before.table_name.clone(),
            to: after.table_name.clone(),
        });
    }
    ops
}

/// Pairs the objects of two tables, and hands over those that are not the same
/// on both sides.
fn compare<T: Clone>(
    before: &[T],
    after: &[T],
    identity: impl Fn(&T) -> String,
    same: impl Fn(&T, &T) -> bool,
    mut dropped: impl FnMut(T),
    mut added: impl FnMut(T),
) {
    let keyed = |items: &[T]| -> HashMap<String, usize> {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| (identity(item), index))
            .collect()
    };
    let (old, new) = (keyed(before), keyed(after));
    for item in before {
        let next = new.get(&identity(item)).map(|index| &after[*index]);
        if !next.is_some_and(|next| same(item, next)) {
            dropped(item.clone());
        }
    }
    for item in after {
        let previous = old.get(&identity(item)).map(|index| &before[*index]);
        if !previous.is_some_and(|previous| same(previous, item)) {
            added(item.clone());
        }
    }
}

type Rename<'a> = dyn Fn(&[String]) -> Vec<String> + 'a;

fn foreign_key_shape(
    key: &ForeignKeyDef,
    table: &TableDefinition,
    current: &Rename<'_>,
) -> impl PartialEq + std::fmt::Debug {
    let action = |action: &Option<String>| {
        action
            .clone()
            .filter(|action| !action.is_empty() && action != "NO ACTION")
    };
    (
        current(&key.columns),
        key.ref_database.clone(),
        key.ref_schema
            .clone()
            .or_else(|| table.namespace.schema.clone()),
        key.ref_table.clone(),
        key.ref_columns.clone(),
        action(&key.on_delete),
        action(&key.on_update),
    )
}

fn index_shape(index: &IndexDef, current: &Rename<'_>) -> impl PartialEq {
    (
        current(&index.columns),
        index.unique,
        index.is_constraint,
        index
            .method
            .as_deref()
            .filter(|method| !is_default_method(method))
            .map(str::to_ascii_lowercase),
        index.predicate.clone().filter(|text| !text.is_empty()),
        index.body.clone(),
    )
}
