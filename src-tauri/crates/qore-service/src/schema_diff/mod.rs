// SPDX-License-Identifier: BUSL-1.1

//! Compares whole schemas and writes the migration that separates them (Pro).
//!
//! [`capture_schema`] reads every table of a database, [`compare_schemas`]
//! tells what differs between two of these snapshots, and
//! [`generate_migration`] writes both directions. The callers check the
//! licence.

mod capture;
mod compare;
mod generate;
mod legacy;

use std::collections::BTreeMap;

use qore_core::types::Namespace;
use qore_sql::ddl::TableDefinition;
use serde::{Deserialize, Serialize};

pub use capture::{CapturedSchema, capture_schema};
pub use compare::{CompareOptions, SchemaDelta, compare_schemas};
pub use generate::{GeneratedMigration, generate_migration};

/// Snapshots without a format come from the interface of QoreDB 0.1.43 and
/// before, which read less of a table.
const SNAPSHOT_FORMAT: u32 = 2;

fn legacy_format() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaSnapshot {
    #[serde(default = "legacy_format")]
    pub format: u32,
    pub captured_at: String,
    pub driver: String,
    /// The database it is limited to, if any.
    pub database: Option<String>,
    /// By `database.schema.table`.
    pub tables: BTreeMap<String, TableDefinition>,
}

impl SchemaSnapshot {
    pub fn is_legacy(&self) -> bool {
        self.format < SNAPSHOT_FORMAT
    }
}

fn table_key(namespace: &Namespace, table: &str) -> String {
    let schema = namespace.schema.as_deref().unwrap_or_default();
    format!("{}.{schema}.{table}", namespace.database)
}

#[cfg(test)]
mod tests;
