// SPDX-License-Identifier: Apache-2.0

//! Several tables at once: what they reference decides of their order.

use std::collections::HashSet;

use qore_core::types::Namespace;

use super::{
    AlterOp, DdlDialect, DdlScript, ForeignKeyDef, TableDefinition, alter_table, create_table,
};

/// A table, by what its name is relative to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableId {
    container: String,
    table: String,
}

impl TableId {
    fn new(namespace: &Namespace, table: &str, dialect: DdlDialect) -> Self {
        Self {
            container: dialect.container(namespace).unwrap_or_default().to_string(),
            table: table.to_string(),
        }
    }

    pub fn of(table: &TableDefinition, dialect: DdlDialect) -> Self {
        Self::new(&table.namespace, &table.table_name, dialect)
    }

    /// The table that a foreign key of `table` points to.
    pub fn referenced_by(
        key: &ForeignKeyDef,
        table: &TableDefinition,
        dialect: DdlDialect,
    ) -> Self {
        Self::new(&key.target_namespace(table), &key.ref_table, dialect)
    }
}

/// Orders tables so that each comes after those that it points to. In a cycle,
/// the first one given comes first.
pub fn referenced_first(
    mut waiting: Vec<&TableDefinition>,
    dialect: DdlDialect,
) -> Vec<&TableDefinition> {
    let mut pending: HashSet<TableId> = waiting
        .iter()
        .map(|table| TableId::of(table, dialect))
        .collect();
    let mut ordered = Vec::with_capacity(waiting.len());
    while !waiting.is_empty() {
        let next = waiting
            .iter()
            .position(|table| {
                let own = TableId::of(table, dialect);
                table.foreign_keys.iter().all(|key| {
                    let target = TableId::referenced_by(key, table, dialect);
                    target == own || !pending.contains(&target)
                })
            })
            .unwrap_or(0);
        let table = waiting.remove(next);
        pending.remove(&TableId::of(table, dialect));
        ordered.push(table);
    }
    ordered
}

/// The keys of tables in that order that still point to a later one. They
/// have a statement of their own, where the engine has one.
pub fn crossing_keys<'a>(
    tables: impl Iterator<Item = &'a TableDefinition> + Clone,
    dialect: DdlDialect,
) -> Vec<(&'a TableDefinition, &'a ForeignKeyDef)> {
    let mut crossing = Vec::new();
    if !dialect.can_add_foreign_keys() {
        return crossing;
    }
    let mut later: HashSet<TableId> = tables
        .clone()
        .map(|table| TableId::of(table, dialect))
        .collect();
    for table in tables {
        later.remove(&TableId::of(table, dialect));
        for key in &table.foreign_keys {
            if later.contains(&TableId::referenced_by(key, table, dialect)) {
                crossing.push((table, key));
            }
        }
    }
    crossing
}

type TableScripts<'a> = Vec<(&'a TableDefinition, DdlScript)>;

/// What creates each table in the order given, then the keys that had to wait
/// for all of them to exist.
pub fn create_tables<'a>(
    tables: &[&'a TableDefinition],
    dialect: DdlDialect,
) -> (TableScripts<'a>, TableScripts<'a>) {
    let crossing = crossing_keys(tables.iter().copied(), dialect);
    let created = tables
        .iter()
        .map(|table| {
            let own = TableId::of(table, dialect);
            let mut written = (*table).clone();
            written.foreign_keys.retain(|key| {
                !crossing
                    .iter()
                    .any(|(other, later)| *later == key && TableId::of(other, dialect) == own)
            });
            (*table, create_table(&written, dialect))
        })
        .collect();
    let added = crossing
        .into_iter()
        .map(|(table, key)| {
            let op = AlterOp::AddForeignKey {
                foreign_key: key.clone(),
            };
            (table, alter_table(table, &[op], dialect))
        })
        .collect();
    (created, added)
}
