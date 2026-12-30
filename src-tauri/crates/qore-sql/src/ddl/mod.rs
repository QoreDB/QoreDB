// SPDX-License-Identifier: Apache-2.0

//! Generates and compares table definitions.
//!
//! A [`TableDefinition`] comes from a described table ([`TableDefinition::from_schema`])
//! or from a form. [`create_table`] and [`alter_table`] write it in the dialect
//! of an engine, and [`diff_tables`] tells what separates two of them. What an
//! engine cannot do is reported, never left out in silence: `unexpressed` lists
//! the changes that the statements do not make.

mod alter;
mod create;
mod dialect;
mod diff;
mod from_schema;
mod order;

use std::collections::BTreeMap;

use qore_core::types::{CheckConstraint, GeneratedColumn, Namespace, SchemaGap, SchemaGapKind};
use serde::{Deserialize, Serialize};

pub use alter::alter_table;
pub use create::{create_table, drop_table};
pub use dialect::DdlDialect;
pub use diff::{AlterOp, ColumnDifferences, Renames, diff_tables};
pub use order::{TableId, create_tables, crossing_keys, referenced_first};

/// Names what a table has that its definition does not say.
pub fn describe_gap(gap: &SchemaGap) -> String {
    let kind = match gap.kind {
        SchemaGapKind::Trigger => "TRIGGER",
        SchemaGapKind::RowSecurity => "ROW LEVEL SECURITY",
        SchemaGapKind::Partitioning => "PARTITION BY",
        SchemaGapKind::Inheritance => "INHERITS",
        SchemaGapKind::Constraint | SchemaGapKind::ConstraintOption => "CONSTRAINT",
        SchemaGapKind::StorageOption => "WITH",
        SchemaGapKind::Type => "TYPE",
        SchemaGapKind::IdentityOption => "IDENTITY",
        SchemaGapKind::Unavailable => "",
    };
    format!("{kind} {}", gap.name).trim().to_string()
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableDefinition {
    pub namespace: Namespace,
    pub table_name: String,
    pub columns: Vec<ColumnDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_keys: Vec<ForeignKeyDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<IndexDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckConstraint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Name of the primary key constraint, which most engines need to drop it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_key_name: Option<String>,
    /// Order of the key, when it is not the order of the columns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub primary_key: Vec<String>,
    /// What the driver knows the table has and this definition does not say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<SchemaGap>,
}

impl TableDefinition {
    /// The columns of the key: those marked as such, in the order of
    /// `primary_key`, then the others.
    pub fn key_columns(&self) -> Vec<&str> {
        let marked = |name: &str| {
            self.columns
                .iter()
                .any(|column| column.is_primary_key && column.name == name)
        };
        let mut key: Vec<&str> = self
            .primary_key
            .iter()
            .map(String::as_str)
            .filter(|name| marked(name))
            .collect();
        for column in self.columns.iter().filter(|column| column.is_primary_key) {
            if !key.contains(&column.name.as_str()) {
                key.push(&column.name);
            }
        }
        key
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ColumnDef {
    pub name: String,
    #[serde(rename = "type")]
    pub data_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    pub nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    pub is_primary_key: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub is_unique: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub is_auto_increment: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<GeneratedColumn>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collation: Option<String>,
}

impl ColumnDef {
    pub fn full_type(&self) -> String {
        match (self.length, self.precision, self.scale) {
            (Some(length), _, _) if length > 0 => format!("{}({length})", self.data_type),
            (_, Some(precision), Some(scale)) if precision > 0 && scale > 0 => {
                format!("{}({precision}, {scale})", self.data_type)
            }
            (_, Some(precision), _) if precision > 0 => format!("{}({precision})", self.data_type),
            _ => self.data_type.clone(),
        }
    }

    pub(crate) fn default_text(&self) -> Option<&str> {
        self.default_value
            .as_deref()
            .filter(|value| !value.trim().is_empty())
    }

    pub(crate) fn comment_text(&self) -> Option<&str> {
        self.comment.as_deref().filter(|value| !value.is_empty())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForeignKeyDef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub columns: Vec<String>,
    /// When the referenced table is in another database than this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_database: Option<String>,
    pub ref_schema: Option<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_delete: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_update: Option<String>,
}

impl ForeignKeyDef {
    /// Where the referenced table is, the key being one of `table`.
    pub fn target_namespace(&self, table: &TableDefinition) -> Namespace {
        let own = &table.namespace;
        Namespace {
            database: self
                .ref_database
                .clone()
                .unwrap_or_else(|| own.database.clone()),
            schema: self.ref_schema.clone().or_else(|| own.schema.clone()),
        }
    }

    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.columns.join(", "))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IndexDef {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub unique: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(rename = "where", skip_serializing_if = "Option::is_none")]
    pub predicate: Option<String>,
    /// What follows the table in the statement that creates it, when the fields
    /// above do not say it all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Exists through a constraint: UNIQUE, or an exclusion when not unique.
    #[serde(skip_serializing_if = "is_false")]
    pub is_constraint: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DdlWarning {
    /// Key of the message in the interface.
    pub code: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

impl DdlWarning {
    pub fn new(code: &str, params: &[(&str, &str)]) -> Self {
        Self {
            code: code.to_string(),
            params: params
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DdlScript {
    pub statements: Vec<String>,
    pub warnings: Vec<DdlWarning>,
    /// The changes that no statement makes, one label each.
    pub unexpressed: Vec<String>,
}

impl DdlScript {
    fn push(&mut self, statement: impl Into<String>) {
        self.statements.push(statement.into());
    }

    fn warn(&mut self, code: &str, params: &[(&str, &str)]) {
        let warning = DdlWarning::new(code, params);
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    /// Reports a change that the engine cannot make.
    fn refuse(&mut self, label: &str, code: &str, params: &[(&str, &str)]) {
        self.warn(code, params);
        self.unexpressed.push(label.to_string());
    }
}

impl DdlDialect {
    /// ClickHouse alone reads escapes in a plain literal: the MySQL family is
    /// opened with `NO_BACKSLASH_ESCAPES`.
    pub(crate) fn comment_literal(self, text: &str) -> String {
        let quoted = quote_text(text);
        if self == DdlDialect::ClickHouse {
            quoted.replace('\\', "\\\\")
        } else {
            quoted
        }
    }
}

pub(crate) fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

#[cfg(test)]
mod tests;
