// SPDX-License-Identifier: BUSL-1.1

//! Rollback SQL Generator
//!
//! Generates SQL statements to undo a set of changelog entries.
//! Inverts each operation: INSERT→DELETE, UPDATE→restore before, DELETE→INSERT.
//! Statements are generated in reverse chronological order.

use std::collections::HashMap;

use qore_core::types::{TableColumn, TableSchema};
use qore_sql::generator::SqlDialect;
use serde_json::Value;

use super::privacy::value_is_unavailable;
use super::types::{ChangeOperation, ChangelogEntry};

/// Result of rollback SQL generation.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RollbackResult {
    /// Complete SQL script (with BEGIN/COMMIT wrapper)
    pub sql: String,
    /// Number of individual statements
    pub statements_count: usize,
    /// Warnings about entries that couldn't be fully reversed
    pub warnings: Vec<String>,
}

/// Generate rollback SQL for a set of changelog entries.
///
/// Entries are processed in reverse chronological order (most recent first).
/// The SQL uses literal values (no placeholders) for manual review in the query editor.
///
/// `table` is what the entries were read from, as it is now. Without it, an array
/// cannot be told from a document, nor a computed column from another.
pub fn generate_rollback_statements(
    entries: &[ChangelogEntry],
    driver_id: &str,
    table: Option<&TableSchema>,
) -> RollbackResult {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));

    let writer = Writer {
        quoter: get_quoter(driver_id),
        dialect: SqlDialect::from_driver_id(driver_id),
        columns: table
            .map(|table| table.columns.as_slice())
            .unwrap_or_default(),
    };
    let quoter = &writer.quoter;
    let mut statements = Vec::new();
    let mut warnings = Vec::new();

    for entry in &sorted {
        if entry.primary_key.is_empty() {
            warnings.push("timeTravel.rollbackIncompleteCapture".to_string());
            continue;
        }
        // A lossy snapshot cannot be used to restore data or narrow a mutation.
        // Skip the whole entry rather than silently dropping part of a key/row.
        let unavailable_key = entry.primary_key.values().any(value_is_unavailable);
        let unavailable_restore = entry.before.as_ref().is_some_and(|before| {
            before.iter().any(|(column, value)| {
                let restored = match entry.operation {
                    ChangeOperation::Insert => false,
                    ChangeOperation::Delete => true,
                    ChangeOperation::Update => {
                        if entry.changed_columns.is_empty() {
                            !entry.primary_key.contains_key(column)
                        } else {
                            entry.changed_columns.contains(column)
                        }
                    }
                };
                restored && value_is_unavailable(value)
            })
        });
        if unavailable_key || unavailable_restore {
            warnings.push(format!(
                "Entry {}: redacted or binary data prevents a safe rollback (skipped)",
                &entry.id.to_string()[..8]
            ));
            continue;
        }

        let table_ref = format_table_ref(
            &entry.namespace.database,
            &entry.namespace.schema,
            &entry.table_name,
            quoter,
        );

        match entry.operation {
            ChangeOperation::Insert => {
                let pk_clause = writer.key_condition(&entry.primary_key);
                if pk_clause.is_empty() {
                    warnings.push(format!(
                        "Entry {}: INSERT has no primary key, cannot generate DELETE",
                        &entry.id.to_string()[..8]
                    ));
                    continue;
                }
                statements.push(format!(
                    "-- Undo INSERT ({}, {})\nDELETE FROM {}\n  WHERE {};",
                    format_pk_summary(&entry.primary_key),
                    entry.timestamp.format("%Y-%m-%d %H:%M:%S"),
                    table_ref,
                    pk_clause,
                ));
            }
            ChangeOperation::Update => {
                match &entry.before {
                    Some(before) => {
                        if entry.after.is_none() {
                            warnings.push("timeTravel.rollbackIncompleteCapture".to_string());
                            continue;
                        }
                        let pk_clause = writer.key_condition(&entry.primary_key);
                        if pk_clause.is_empty() {
                            warnings.push(format!(
                                "Entry {}: UPDATE has no primary key, cannot generate rollback",
                                &entry.id.to_string()[..8]
                            ));
                            continue;
                        }

                        // Restore changed columns only; if none were tracked, restore every non-PK column.
                        let set_columns: Vec<String> = if entry.changed_columns.is_empty() {
                            before
                                .iter()
                                .filter(|(k, _)| !entry.primary_key.contains_key(*k))
                                .filter(|(k, _)| writer.is_writable(k))
                                .map(|(k, v)| writer.set_clause(k, v))
                                .collect()
                        } else {
                            entry
                                .changed_columns
                                .iter()
                                .filter(|col| writer.is_writable(col))
                                .filter_map(|col| {
                                    before.get(col).map(|v| writer.set_clause(col, v))
                                })
                                .collect()
                        };

                        if set_columns.is_empty() {
                            warnings.push(format!(
                                "Entry {}: UPDATE before-image has no restorable columns",
                                &entry.id.to_string()[..8]
                            ));
                            continue;
                        }

                        statements.push(format!(
                            "-- Undo UPDATE ({}, {})\nUPDATE {}\n  SET {}\n  WHERE {};",
                            format_pk_summary(&entry.primary_key),
                            entry.timestamp.format("%Y-%m-%d %H:%M:%S"),
                            table_ref,
                            set_columns.join(", "),
                            pk_clause,
                        ));
                    }
                    None => {
                        warnings.push(format!(
                            "Entry {}: UPDATE has no before-image (skipped)",
                            &entry.id.to_string()[..8]
                        ));
                    }
                }
            }
            ChangeOperation::Delete => {
                match &entry.before {
                    Some(before) => {
                        let (columns, values): (Vec<String>, Vec<String>) = before
                            .iter()
                            .filter(|(k, _)| writer.is_writable(k))
                            .filter_map(|(k, v)| {
                                writer.literal(k, v).map(|lit| (quoter.quote_ident(k), lit))
                            })
                            .unzip();

                        if columns.is_empty() {
                            warnings.push(format!(
                                "Entry {}: DELETE before-image has no restorable columns",
                                &entry.id.to_string()[..8]
                            ));
                            continue;
                        }

                        // Warn for binary columns that format_literal rejected.
                        let skipped: Vec<&String> = before
                            .iter()
                            .filter(|(_, v)| is_binary_value(v))
                            .map(|(k, _)| k)
                            .collect();
                        for col in skipped {
                            warnings.push(format!(
                                "Entry {}: Column \"{}\" contains binary data (excluded from restore)",
                                &entry.id.to_string()[..8],
                                col
                            ));
                        }

                        let (open, overriding, close) = writer.identity_clauses(before, &table_ref);
                        statements.push(format!(
                            "-- Undo DELETE ({}, {})\n{open}INSERT INTO {} ({}){overriding}\n  VALUES ({});{close}",
                            format_pk_summary(&entry.primary_key),
                            entry.timestamp.format("%Y-%m-%d %H:%M:%S"),
                            table_ref,
                            columns.join(", "),
                            values.join(", "),
                        ));
                    }
                    None => {
                        warnings.push(format!(
                            "Entry {}: DELETE has no before-image (skipped)",
                            &entry.id.to_string()[..8]
                        ));
                    }
                }
            }
        }
    }

    let statements_count = statements.len();

    let mut sql_parts = vec![
        format!("-- Rollback generated by QoreDB Time-Travel"),
        format!(
            "-- Generated at: {}",
            chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
        ),
        format!("-- Statements: {}", statements_count),
    ];
    if !warnings.is_empty() {
        sql_parts.push(format!("-- Warnings: {}", warnings.len()));
    }
    sql_parts.push(String::new());
    let begin = match writer.dialect {
        Some(SqlDialect::SqlServer) => "BEGIN TRANSACTION;",
        _ => "BEGIN;",
    };
    sql_parts.push(begin.to_string());
    sql_parts.push(String::new());

    for stmt in &statements {
        sql_parts.push(stmt.clone());
        sql_parts.push(String::new());
    }

    sql_parts.push("COMMIT;".to_string());

    RollbackResult {
        sql: sql_parts.join("\n"),
        statements_count,
        warnings,
    }
}

/// Identifier quoting strategy per driver.
struct Quoter {
    left: &'static str,
    right: &'static str,
}

impl Quoter {
    fn quote_ident(&self, ident: &str) -> String {
        format!(
            "{}{}{}",
            self.left,
            ident.replace(self.right, &self.right.repeat(2)),
            self.right
        )
    }
}

fn get_quoter(driver_id: &str) -> Quoter {
    match driver_id {
        "mysql" | "mariadb" | "planetscale" | "tidb" | "starrocks" | "doris" | "singlestore" => {
            Quoter {
                left: "`",
                right: "`",
            }
        }
        "sqlserver" | "azuresql" | "synapse" => Quoter {
            left: "[",
            right: "]",
        },
        _ => Quoter {
            left: "\"",
            right: "\"",
        },
    }
}

fn format_table_ref(
    database: &str,
    schema: &Option<String>,
    table: &str,
    quoter: &Quoter,
) -> String {
    if let Some(schema) = schema {
        format!(
            "{}.{}",
            quoter.quote_ident(schema),
            quoter.quote_ident(table)
        )
    } else {
        // MySQL/MariaDB have no schema layer; qualify with the database instead.
        format!(
            "{}.{}",
            quoter.quote_ident(database),
            quoter.quote_ident(table)
        )
    }
}

struct Writer<'a> {
    quoter: Quoter,
    dialect: Option<SqlDialect>,
    /// Empty when the table could not be read.
    columns: &'a [TableColumn],
}

impl Writer<'_> {
    fn column(&self, name: &str) -> Option<&TableColumn> {
        self.columns.iter().find(|column| column.name == name)
    }

    /// Whether the server lets a statement give the column a value.
    fn is_writable(&self, name: &str) -> bool {
        self.column(name).is_none_or(|column| {
            let is_version = self.dialect == Some(SqlDialect::SqlServer)
                && matches!(column.data_type.as_str(), "timestamp" | "rowversion");
            column.generated.is_none() && !is_version
        })
    }

    /// What goes before an INSERT, inside it and after it for the server to take
    /// the value of a column it numbers itself.
    fn identity_clauses(
        &self,
        row: &HashMap<String, Value>,
        table_ref: &str,
    ) -> (String, &'static str, String) {
        let has = |matches: fn(&TableColumn) -> bool| {
            row.keys().filter_map(|name| self.column(name)).any(matches)
        };
        match self.dialect {
            Some(SqlDialect::Postgres) if has(|c| c.identity.as_deref() == Some("ALWAYS")) => {
                (String::new(), " OVERRIDING SYSTEM VALUE", String::new())
            }
            Some(SqlDialect::SqlServer) if has(|c| c.is_auto_increment) => (
                format!("SET IDENTITY_INSERT {table_ref} ON;\n"),
                "",
                format!("\nSET IDENTITY_INSERT {table_ref} OFF;"),
            ),
            _ => Default::default(),
        }
    }

    fn key_condition(&self, key: &HashMap<String, Value>) -> String {
        let clauses: Vec<String> = key
            .iter()
            .filter_map(|(name, value)| {
                let column = self.quoter.quote_ident(name);
                match value {
                    Value::Null => Some(format!("{column} IS NULL")),
                    value => Some(format!("{column} = {}", self.literal(name, value)?)),
                }
            })
            .collect();
        clauses.join(" AND ")
    }

    fn set_clause(&self, name: &str, value: &Value) -> String {
        let literal = self.literal(name, value).unwrap_or_else(|| "NULL".into());
        format!("{} = {literal}", self.quoter.quote_ident(name))
    }

    /// `None` for a binary value, which was not kept.
    fn literal(&self, name: &str, value: &Value) -> Option<String> {
        if is_binary_value(value) {
            return None;
        }
        let data_type = self.column(name).map(|column| column.data_type.as_str());
        // Elsewhere a document is read, and kept, as the text it is stored as.
        let is_document = matches!(data_type, Some("json" | "jsonb"))
            && matches!(self.dialect, Some(SqlDialect::Postgres | SqlDialect::MySql));
        Some(match value {
            Value::Null => "NULL".to_string(),
            // The text of a document has its own quotes.
            value if is_document => self.text(&value.to_string()),
            Value::Array(items)
                if self.dialect == Some(SqlDialect::Postgres)
                    && data_type.is_some_and(|name| name.ends_with("[]")) =>
            {
                let holds_documents = data_type.is_some_and(|name| name.starts_with("json"));
                self.text(&array_text(items, holds_documents))
            }
            Value::Bool(value) if self.dialect == Some(SqlDialect::SqlServer) => {
                u8::from(*value).to_string()
            }
            Value::Bool(value) => value.to_string().to_uppercase(),
            Value::Number(number) => number.to_string(),
            Value::String(text) => self.text(text),
            Value::Array(_) | Value::Object(_) => self.text(&value.to_string()),
        })
    }

    fn text(&self, text: &str) -> String {
        match self.dialect {
            // A backslash stands for itself, whatever the session.
            None | Some(SqlDialect::Postgres) => format!("'{}'", text.replace('\'', "''")),
            Some(dialect) => dialect.format_value(&qore_core::types::Value::Text(text.into())),
        }
    }
}

/// The way PostgreSQL writes an array.
fn array_text(items: &[Value], holds_documents: bool) -> String {
    let quoted = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let items: Vec<String> = items
        .iter()
        .map(|item| match item {
            Value::Null => "NULL".to_string(),
            item if holds_documents => quoted(&item.to_string()),
            Value::Array(inner) => array_text(inner, false),
            Value::String(text) => quoted(text),
            item => quoted(&item.to_string()),
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

fn format_pk_summary(pk: &HashMap<String, serde_json::Value>) -> String {
    let mut pairs: Vec<_> = pk.iter().collect();
    pairs.sort_by_key(|(k, _)| *k);
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", k, format_value_short(v)))
        .collect::<Vec<_>>()
        .join(", ")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

fn format_value_short(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "NULL".to_string(),
        serde_json::Value::String(s) => {
            if s.len() > 20 {
                format!("'{:.17}...'", s)
            } else {
                format!("'{}'", s)
            }
        }
        other => other.to_string(),
    }
}

fn is_binary_value(value: &serde_json::Value) -> bool {
    matches!(value, serde_json::Value::String(s) if s.starts_with("<binary ") && s.ends_with(" bytes>"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::Namespace;
    use chrono::Utc;
    use uuid::Uuid;

    #[test]
    fn rollback_refuses_missing_keys_and_unread_after_images() {
        for operation in [
            ChangeOperation::Insert,
            ChangeOperation::Update,
            ChangeOperation::Delete,
        ] {
            let image =
                HashMap::from([("name".into(), serde_json::json!("not a unique identity"))]);
            let entry = make_entry(operation, HashMap::new(), Some(image.clone()), Some(image));
            assert_eq!(
                generate_rollback_statements(&[entry], "sqlite", None).statements_count,
                0
            );
        }
        let entry = make_entry(
            ChangeOperation::Update,
            HashMap::from([("id".into(), serde_json::json!(1))]),
            Some(HashMap::from([(
                "name".into(),
                serde_json::json!("before"),
            )])),
            None,
        );
        assert_eq!(
            generate_rollback_statements(&[entry], "sqlite", None).statements_count,
            0
        );
    }
    fn make_entry(
        op: ChangeOperation,
        pk: HashMap<String, serde_json::Value>,
        before: Option<HashMap<String, serde_json::Value>>,
        after: Option<HashMap<String, serde_json::Value>>,
    ) -> ChangelogEntry {
        ChangelogEntry {
            id: Uuid::new_v4(),
            timestamp: Utc::now(),
            session_id: "s1".to_string(),
            workspace_id: Some("test-workspace".into()),
            connection_id: None,
            driver_id: "postgres".to_string(),
            namespace: Namespace {
                database: "mydb".to_string(),
                schema: Some("public".to_string()),
            },
            table_name: "users".to_string(),
            operation: op,
            primary_key: pk,
            before,
            after,
            changed_columns: vec!["name".to_string()],
            connection_name: None,
            environment: "development".to_string(),
        }
    }

    #[test]
    fn privacy_nested_redaction_or_display_placeholders_prevent_rollback() {
        for unavailable in [
            serde_json::json!({"contacts": [{"secret": "[REDACTED]"}]}),
            serde_json::json!("••••••"),
        ] {
            let mut entry = make_entry(
                ChangeOperation::Update,
                HashMap::from([("id".into(), serde_json::json!(1))]),
                Some(HashMap::from([("profile".into(), unavailable.clone())])),
                None,
            );
            entry.changed_columns = vec!["profile".into()];
            assert_eq!(
                generate_rollback_statements(&[entry.clone()], "postgres", None).statements_count,
                0
            );
            entry.primary_key.insert("id".into(), unavailable);
            entry.operation = ChangeOperation::Insert;
            assert_eq!(
                generate_rollback_statements(&[entry], "postgres", None).statements_count,
                0
            );
        }
    }

    #[test]
    fn test_insert_generates_delete() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(42))]);
        let entries = vec![make_entry(
            ChangeOperation::Insert,
            pk,
            None,
            Some(HashMap::from([
                ("id".to_string(), serde_json::json!(42)),
                ("name".to_string(), serde_json::json!("Alice")),
            ])),
        )];

        let result = generate_rollback_statements(&entries, "postgres", None);
        assert_eq!(result.statements_count, 1);
        assert!(result.sql.contains("DELETE FROM"));
        assert!(result.sql.contains("\"id\" = 42"));
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn test_update_restores_before() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(42))]);
        let before = HashMap::from([
            ("id".to_string(), serde_json::json!(42)),
            ("name".to_string(), serde_json::json!("Alice")),
        ]);
        let after = HashMap::from([
            ("id".to_string(), serde_json::json!(42)),
            ("name".to_string(), serde_json::json!("Bob")),
        ]);
        let entries = vec![make_entry(
            ChangeOperation::Update,
            pk,
            Some(before),
            Some(after),
        )];

        let result = generate_rollback_statements(&entries, "postgres", None);
        assert_eq!(result.statements_count, 1);
        assert!(result.sql.contains("UPDATE"));
        assert!(result.sql.contains("\"name\" = 'Alice'"));
        assert!(result.sql.contains("WHERE \"id\" = 42"));
    }

    #[test]
    fn test_delete_generates_insert() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(42))]);
        let before = HashMap::from([
            ("id".to_string(), serde_json::json!(42)),
            ("name".to_string(), serde_json::json!("Alice")),
        ]);
        let entries = vec![make_entry(ChangeOperation::Delete, pk, Some(before), None)];

        let result = generate_rollback_statements(&entries, "postgres", None);
        assert_eq!(result.statements_count, 1);
        assert!(result.sql.contains("INSERT INTO"));
        assert!(result.sql.contains("'Alice'"));
    }

    #[test]
    fn test_mysql_quoting() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let entries = vec![make_entry(ChangeOperation::Insert, pk, None, None)];

        let result = generate_rollback_statements(&entries, "mysql", None);
        assert!(result.sql.contains("`id`"));
    }

    #[test]
    fn test_sqlserver_quoting() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let entries = vec![make_entry(ChangeOperation::Insert, pk, None, None)];

        let result = generate_rollback_statements(&entries, "sqlserver", None);
        assert!(result.sql.contains("[id]"));
    }

    #[test]
    fn test_update_without_before_warns() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(42))]);
        let entries = vec![make_entry(ChangeOperation::Update, pk, None, None)];

        let result = generate_rollback_statements(&entries, "postgres", None);
        assert_eq!(result.statements_count, 0);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("no before-image"));
    }

    #[test]
    fn test_string_escaping() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let before = HashMap::from([
            ("id".to_string(), serde_json::json!(1)),
            ("name".to_string(), serde_json::json!("O'Brien")),
        ]);
        let entries = vec![make_entry(ChangeOperation::Delete, pk, Some(before), None)];

        let result = generate_rollback_statements(&entries, "postgres", None);
        assert!(result.sql.contains("'O''Brien'"));
    }

    #[test]
    fn a_backslash_never_ends_a_text() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let before = HashMap::from([
            ("id".to_string(), serde_json::json!(1)),
            (
                "name".to_string(),
                serde_json::json!("C:\\new\\'; DROP TABLE users; --"),
            ),
        ]);
        let entry = make_entry(ChangeOperation::Delete, pk, Some(before), None);
        for (driver, expected) in [
            ("mysql", "_utf8mb4 X'433a5c6e6577"),
            ("singlestore", "'C:\\\\new\\\\''; DROP"),
            ("postgres", "'C:\\new\\''; DROP"),
            ("sqlite", "'C:\\new\\''; DROP"),
        ] {
            let sql = generate_rollback_statements(&[entry.clone()], driver, None).sql;
            assert!(sql.contains(expected), "{driver}: {sql}");
        }
    }

    #[test]
    fn test_binary_column_warning() {
        let pk = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let before = HashMap::from([
            ("id".to_string(), serde_json::json!(1)),
            (
                "avatar".to_string(),
                serde_json::json!("<binary 1024 bytes>"),
            ),
        ]);
        let entries = vec![make_entry(ChangeOperation::Delete, pk, Some(before), None)];

        let result = generate_rollback_statements(&entries, "postgres", None);
        assert!(result.warnings.iter().any(|w| w.contains("binary data")));
    }

    #[test]
    fn test_reverse_chronological_order() {
        let pk1 = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let pk2 = HashMap::from([("id".to_string(), serde_json::json!(2))]);

        let mut e1 = make_entry(ChangeOperation::Insert, pk1, None, None);
        e1.timestamp = Utc::now() - chrono::Duration::seconds(10);

        let e2 = make_entry(ChangeOperation::Insert, pk2, None, None);

        let result = generate_rollback_statements(&[e1, e2], "postgres", None);
        assert_eq!(result.statements_count, 2);
        // e2 (most recent) should be first in the SQL
        let delete_positions: Vec<_> = result
            .sql
            .match_indices("Undo INSERT")
            .map(|(pos, _)| pos)
            .collect();
        assert_eq!(delete_positions.len(), 2);
        // id=2 should come before id=1 in the output
        let first_section = &result.sql[delete_positions[0]..delete_positions[1]];
        assert!(first_section.contains("id=2") || first_section.contains("\"id\" = 2"));
    }

    #[test]
    fn unavailable_values_never_become_restored_data_or_partial_keys() {
        for unavailable in ["[REDACTED]", "<binary 1024 bytes>"] {
            for operation in [ChangeOperation::Update, ChangeOperation::Delete] {
                let pk = HashMap::from([("id".into(), serde_json::json!(1))]);
                let before = HashMap::from([
                    ("id".into(), serde_json::json!(1)),
                    ("name".into(), serde_json::json!(unavailable)),
                ]);
                let entry = make_entry(operation, pk, Some(before), None);
                let result = generate_rollback_statements(&[entry], "postgres", None);
                assert_eq!(result.statements_count, 0, "{operation}: {unavailable}");
                assert!(!result.warnings.is_empty());
            }
            let pk = HashMap::from([
                ("tenant".into(), serde_json::json!(unavailable)),
                ("id".into(), serde_json::json!(1)),
            ]);
            let entry = make_entry(ChangeOperation::Insert, pk, None, None);
            let result = generate_rollback_statements(&[entry], "postgres", None);
            assert_eq!(result.statements_count, 0);
            assert!(!result.warnings.is_empty());
        }
    }

    #[test]
    fn rollback_escapes_identifiers_and_preserves_null_key_predicates() {
        for (driver, column, quoted) in [
            ("postgres", "tenant\"key", "\"tenant\"\"key\""),
            ("mysql", "tenant`key", "`tenant``key`"),
            ("sqlserver", "tenant]key", "[tenant]]key]"),
        ] {
            let pk = HashMap::from([
                (column.into(), serde_json::Value::Null),
                ("id".into(), serde_json::json!(1)),
            ]);
            let entry = make_entry(ChangeOperation::Insert, pk, None, None);
            let result = generate_rollback_statements(&[entry], driver, None);
            assert!(
                result.sql.contains(&format!("{quoted} IS NULL")),
                "{}",
                result.sql
            );
            assert!(!result.sql.contains("= NULL"));
        }
    }

    #[test]
    fn rollback_comments_cannot_contain_new_sql_lines_from_keys() {
        let pk = HashMap::from([(
            "id\nDELETE FROM other;--".into(),
            serde_json::json!("a\r\nCOMMIT;"),
        )]);
        let entry = make_entry(ChangeOperation::Insert, pk, None, None);
        let result = generate_rollback_statements(&[entry], "postgres", None);
        let comment = result
            .sql
            .split("-- Undo INSERT (")
            .nth(1)
            .unwrap()
            .split(")\nDELETE")
            .next()
            .unwrap();
        assert!(!comment.contains(['\n', '\r']));
    }

    #[test]
    fn a_document_stored_as_text_is_restored_as_that_text() {
        let table = TableSchema {
            columns: vec![TableColumn {
                name: "doc".into(),
                data_type: "json".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let row = HashMap::from([("doc".to_string(), serde_json::json!(r#"{"a":1}"#))]);
        let key = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let entry = make_entry(ChangeOperation::Delete, key, Some(row), None);
        let sql = generate_rollback_statements(&[entry], "sqlite", Some(&table)).sql;
        assert!(sql.contains(r#"'{"a":1}'"#), "{sql}");
    }

    #[test]
    fn a_restored_row_is_written_the_way_its_columns_want() {
        let column = |name: &str, data_type: &str| TableColumn {
            name: name.into(),
            data_type: data_type.into(),
            ..Default::default()
        };
        let mut id = column("id", "integer");
        id.identity = Some("ALWAYS".into());
        let mut twice = column("twice", "integer");
        twice.generated = Some(qore_core::types::GeneratedColumn {
            expression: "id * 2".into(),
            stored: true,
        });
        let table = TableSchema {
            columns: vec![
                id,
                twice,
                column("tags", "text[]"),
                column("grid", "integer[]"),
                column("doc", "jsonb"),
            ],
            ..Default::default()
        };
        let row = HashMap::from([
            ("id".to_string(), serde_json::json!(1)),
            ("twice".to_string(), serde_json::json!(2)),
            (
                "tags".to_string(),
                serde_json::json!(["a\"b", "it's", null, "c\\d"]),
            ),
            ("grid".to_string(), serde_json::json!([[1, 2], [3, 4]])),
            ("doc".to_string(), serde_json::json!("text")),
        ]);
        let key = HashMap::from([("id".to_string(), serde_json::json!(1))]);
        let entry = make_entry(
            ChangeOperation::Delete,
            key.clone(),
            Some(row.clone()),
            None,
        );
        let sql = generate_rollback_statements(&[entry], "postgres", Some(&table)).sql;
        assert!(!sql.contains("twice"), "{sql}");
        for expected in [
            ") OVERRIDING SYSTEM VALUE\n",
            r#"'{"a\"b","it''s",NULL,"c\\d"}'"#,
            r#"'{{"1","2"},{"3","4"}}'"#,
            r#"'"text"'"#,
        ] {
            assert!(sql.contains(expected), "{expected}: {sql}");
        }

        let mut entry = make_entry(ChangeOperation::Update, key, Some(row.clone()), Some(row));
        entry.changed_columns = vec!["tags".into(), "twice".into()];
        let sql = generate_rollback_statements(&[entry], "postgres", Some(&table)).sql;
        assert!(
            sql.contains("SET \"tags\" = '{") && !sql.contains("twice"),
            "{sql}"
        );
    }
}
