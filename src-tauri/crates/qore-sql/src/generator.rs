// SPDX-License-Identifier: Apache-2.0

//! Driver-specific INSERT / UPDATE / DELETE generation for sandbox
//! migration scripts.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use qore_core::types::TableSchema;
use qore_core::{Namespace, RowData, Value};

/// Type of sandbox change operation
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxChangeType {
    Insert,
    Update,
    Delete,
}

/// DTO for a single sandbox change
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxChangeDto {
    pub change_type: SandboxChangeType,
    pub namespace: Namespace,
    pub table_name: String,
    pub primary_key: Option<RowData>,
    pub old_values: Option<HashMap<String, Value>>,
    pub new_values: Option<HashMap<String, Value>>,
}

/// Generated migration script
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationScript {
    pub sql: String,
    pub statement_count: usize,
    pub warnings: Vec<String>,
}

/// SQL dialect for different database drivers
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    Postgres,
    MySql,
    /// Speaks the protocol of MySQL, without its character set introducers.
    MySqlCompatible,
    Sqlite,
    SqlServer,
    Snowflake,
    BigQuery,
}

impl SqlDialect {
    pub fn from_driver_id(driver_id: &str) -> Option<Self> {
        match driver_id.to_lowercase().as_str() {
            // The managed Postgres drivers speak the same DML as Postgres; they
            // differ in connection handling, not in generated SQL.
            "postgres" | "postgresql" | "cockroachdb" | "cockroach" | "neon" | "supabase"
            | "timescaledb" | "yugabytedb" => Some(SqlDialect::Postgres),
            "mysql" | "mariadb" | "planetscale" | "tidb" => Some(SqlDialect::MySql),
            "starrocks" | "doris" | "singlestore" => Some(SqlDialect::MySqlCompatible),
            "sqlite" => Some(SqlDialect::Sqlite),
            "sqlserver" | "mssql" | "azuresql" | "synapse" => Some(SqlDialect::SqlServer),
            "snowflake" => Some(SqlDialect::Snowflake),
            "bigquery" => Some(SqlDialect::BigQuery),
            _ => None,
        }
    }

    /// Quote an identifier per the dialect's escaping rules.
    pub fn quote_ident(&self, name: &str) -> String {
        match self {
            SqlDialect::Postgres | SqlDialect::Sqlite | SqlDialect::Snowflake => {
                format!("\"{}\"", name.replace('"', "\"\""))
            }
            SqlDialect::MySql | SqlDialect::MySqlCompatible => {
                format!("`{}`", name.replace('`', "``"))
            }
            SqlDialect::BigQuery => {
                format!("`{}`", name.replace('`', "\\`"))
            }
            SqlDialect::SqlServer => {
                format!("[{}]", name.replace(']', "]]"))
            }
        }
    }

    /// Format a fully-qualified table name (schema.table or database.table).
    pub fn qualified_table(&self, namespace: &Namespace, table_name: &str) -> String {
        match self {
            SqlDialect::Postgres => {
                let schema = namespace.schema.as_deref().unwrap_or("public");
                format!(
                    "{}.{}",
                    self.quote_ident(schema),
                    self.quote_ident(table_name)
                )
            }
            SqlDialect::MySql | SqlDialect::MySqlCompatible => {
                format!(
                    "{}.{}",
                    self.quote_ident(&namespace.database),
                    self.quote_ident(table_name)
                )
            }
            SqlDialect::Sqlite => self.quote_ident(table_name),
            SqlDialect::SqlServer => {
                let schema = namespace.schema.as_deref().unwrap_or("dbo");
                format!(
                    "{}.{}",
                    self.quote_ident(schema),
                    self.quote_ident(table_name)
                )
            }
            // The SQL API keeps no session, so a script may run against any
            // database: the name is fully qualified.
            SqlDialect::Snowflake | SqlDialect::BigQuery => {
                let schema = namespace.schema.as_deref().unwrap_or("PUBLIC");
                let mut out = String::new();
                if !namespace.database.is_empty() {
                    out.push_str(&self.quote_ident(&namespace.database));
                    out.push('.');
                }
                out.push_str(&self.quote_ident(schema));
                out.push('.');
                out.push_str(&self.quote_ident(table_name));
                out
            }
        }
    }

    /// Format a value as a SQL literal.
    pub fn format_value(&self, value: &Value) -> String {
        match value {
            Value::Null => "NULL".to_string(),
            Value::Bool(b) => match self {
                SqlDialect::Postgres => if *b { "TRUE" } else { "FALSE" }.to_string(),
                SqlDialect::MySql | SqlDialect::MySqlCompatible => {
                    if *b { "1" } else { "0" }.to_string()
                }
                SqlDialect::Sqlite => if *b { "1" } else { "0" }.to_string(),
                SqlDialect::SqlServer => if *b { "1" } else { "0" }.to_string(),
                SqlDialect::Snowflake | SqlDialect::BigQuery => {
                    if *b { "TRUE" } else { "FALSE" }.to_string()
                }
            },
            Value::Int(i) => i.to_string(),
            Value::Float(f) => {
                if f.is_nan() {
                    "'NaN'".to_string()
                } else if f.is_infinite() {
                    if *f > 0.0 {
                        "'Infinity'"
                    } else {
                        "'-Infinity'"
                    }
                    .to_string()
                } else {
                    format!("{}", f)
                }
            }
            Value::Text(s) => self.escape_string(s),
            Value::Bytes(b) => self.format_bytes(b),
            Value::Json(j) => {
                let json_str = serde_json::to_string(j).unwrap_or_else(|_| "null".to_string());
                self.escape_string(&json_str)
            }
            Value::Array(arr) => {
                match self {
                    // `ARRAY['…']` would be a `text[]`, which the other array
                    // columns refuse.
                    SqlDialect::Postgres => self.escape_string(&postgres_array(arr)),
                    // MySQL/SQLite/SQL Server have no portable array literal —
                    // serialize as JSON text.
                    SqlDialect::MySql
                    | SqlDialect::MySqlCompatible
                    | SqlDialect::Sqlite
                    | SqlDialect::SqlServer => {
                        let json = value.to_json().to_string();
                        self.escape_string(&json)
                    }
                    SqlDialect::Snowflake => {
                        let json = value.to_json().to_string();
                        format!("PARSE_JSON({})", self.escape_string(&json))
                    }
                    SqlDialect::BigQuery => {
                        let elements: Vec<String> =
                            arr.iter().map(|v| self.format_value(v)).collect();
                        format!("[{}]", elements.join(", "))
                    }
                }
            }
        }
    }

    /// Escape a string literal for SQL.
    fn escape_string(&self, s: &str) -> String {
        match self {
            SqlDialect::Postgres => {
                let escaped = s
                    .replace('\\', "\\\\")
                    .replace('\'', "''")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t");
                // Without the prefix, a backslash stands for itself.
                let prefix = if escaped.contains('\\') { "E" } else { "" };
                format!("{prefix}'{escaped}'")
            }
            // Whether `\` is an escape depends on the session that runs the script.
            // The introducer, unlike `CONVERT`, leaves its collation to the column.
            SqlDialect::MySql if s.contains(['\\', '\0']) => {
                format!("_utf8mb4 X'{}'", hex(s.as_bytes()))
            }
            SqlDialect::MySql => format!("'{}'", s.replace('\'', "''")),
            SqlDialect::Sqlite => {
                format!("'{}'", s.replace('\'', "''"))
            }
            SqlDialect::SqlServer => {
                // N-prefix marks the literal as nvarchar (Unicode-safe).
                format!("N'{}'", s.replace('\'', "''"))
            }
            // These honour backslash escapes in every string literal.
            SqlDialect::MySqlCompatible | SqlDialect::Snowflake | SqlDialect::BigQuery => {
                let escaped = s
                    .replace('\\', "\\\\")
                    .replace('\'', "''")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t")
                    .replace('\0', "\\0");
                format!("'{}'", escaped)
            }
        }
    }

    /// Format a byte string as a SQL literal.
    fn format_bytes(&self, bytes: &[u8]) -> String {
        let hex_string = hex(bytes);
        match self {
            SqlDialect::Postgres => {
                format!("'\\x{}'", hex_string)
            }
            SqlDialect::MySql | SqlDialect::MySqlCompatible => {
                format!("X'{}'", hex_string)
            }
            SqlDialect::Sqlite => {
                format!("X'{}'", hex_string)
            }
            SqlDialect::SqlServer => {
                format!("0x{}", hex_string)
            }
            SqlDialect::Snowflake => {
                format!("TO_BINARY('{}', 'HEX')", hex_string)
            }
            SqlDialect::BigQuery => {
                format!("FROM_HEX('{}')", hex_string)
            }
        }
    }

    pub fn terminator(&self) -> &'static str {
        ";"
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The way PostgreSQL writes an array.
pub fn postgres_array(items: &[Value]) -> String {
    let quoted = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let items: Vec<String> = items
        .iter()
        .map(|item| match item {
            Value::Null => "NULL".to_string(),
            Value::Array(inner) => postgres_array(inner),
            Value::Bytes(bytes) => quoted(&format!("\\x{}", hex(bytes))),
            Value::Text(text) => quoted(text),
            Value::Float(number) => quoted(&number.to_string()),
            item => quoted(&item.to_json().to_string()),
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

/// A value of the interface as the type of its column has it: bytes come from
/// there as base64, and arrays as documents.
fn typed(dialect: SqlDialect, value: &Value, data_type: &str) -> Value {
    let name = data_type.to_ascii_lowercase();
    let base = name.split('(').next().unwrap_or_default().trim();
    match value {
        Value::Text(text)
            if base.ends_with("blob")
                || matches!(base, "bytea" | "bytes" | "image")
                || base.ends_with("binary") =>
        {
            match STANDARD.decode(text) {
                Ok(bytes) => Value::Bytes(bytes),
                Err(_) => value.clone(),
            }
        }
        Value::Json(serde_json::Value::Array(items))
            if dialect == SqlDialect::Postgres && base.ends_with("[]") =>
        {
            let member = &name[..name.len() - 2];
            Value::Array(
                items
                    .iter()
                    .map(|item| member_value(dialect, item, member))
                    .collect(),
            )
        }
        // The text of a document has its own quotes.
        Value::Text(text)
            if dialect == SqlDialect::Postgres && matches!(base, "json" | "jsonb") =>
        {
            Value::Json(serde_json::from_str(text).unwrap_or_else(|_| text.clone().into()))
        }
        _ => value.clone(),
    }
}

fn member_value(dialect: SqlDialect, item: &serde_json::Value, member: &str) -> Value {
    use serde_json::Value as Json;
    match item {
        Json::Null => Value::Null,
        item if member.starts_with("json") => Value::Json(item.clone()),
        Json::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| member_value(dialect, item, member))
                .collect(),
        ),
        Json::String(text) => typed(dialect, &Value::Text(text.clone()), member),
        item => Value::Json(item.clone()),
    }
}

/// Gives the values of a change the types that `table` declares.
pub fn type_change(driver_id: &str, change: &mut SandboxChangeDto, table: &TableSchema) {
    let Some(dialect) = SqlDialect::from_driver_id(driver_id) else {
        return;
    };
    let key = change.primary_key.as_mut().map(|key| &mut key.columns);
    for (name, value) in [key, change.new_values.as_mut()]
        .into_iter()
        .flatten()
        .flatten()
    {
        if let Some(column) = table.columns.iter().find(|column| column.name == *name) {
            *value = typed(dialect, value, &column.data_type);
        }
    }
}

pub fn generate_insert(
    dialect: SqlDialect,
    namespace: &Namespace,
    table_name: &str,
    data: &HashMap<String, Value>,
) -> String {
    let table = dialect.qualified_table(namespace, table_name);

    let mut column_names: Vec<&String> = data.keys().collect();
    column_names.sort();

    let mut columns: Vec<String> = Vec::with_capacity(column_names.len());
    let mut values: Vec<String> = Vec::with_capacity(column_names.len());

    for col in column_names {
        if let Some(val) = data.get(col) {
            columns.push(dialect.quote_ident(col));
            values.push(dialect.format_value(val));
        }
    }

    format!(
        "INSERT INTO {} ({}) VALUES ({})",
        table,
        columns.join(", "),
        values.join(", ")
    )
}

pub fn generate_update(
    dialect: SqlDialect,
    namespace: &Namespace,
    table_name: &str,
    primary_key: &RowData,
    data: &HashMap<String, Value>,
) -> Result<String, String> {
    if primary_key.columns.is_empty() {
        return Err("Cannot generate UPDATE without primary key".to_string());
    }

    let table = dialect.qualified_table(namespace, table_name);

    let set_parts: Vec<String> = data
        .iter()
        .map(|(col, val)| {
            format!(
                "{} = {}",
                dialect.quote_ident(col),
                dialect.format_value(val)
            )
        })
        .collect();

    let where_parts: Vec<String> = primary_key
        .columns
        .iter()
        .map(|(col, val)| {
            format!(
                "{} = {}",
                dialect.quote_ident(col),
                dialect.format_value(val)
            )
        })
        .collect();

    Ok(format!(
        "UPDATE {} SET {} WHERE {}",
        table,
        set_parts.join(", "),
        where_parts.join(" AND ")
    ))
}

pub fn generate_delete(
    dialect: SqlDialect,
    namespace: &Namespace,
    table_name: &str,
    primary_key: &RowData,
) -> Result<String, String> {
    if primary_key.columns.is_empty() {
        return Err("Cannot generate DELETE without primary key".to_string());
    }

    let table = dialect.qualified_table(namespace, table_name);

    let where_parts: Vec<String> = primary_key
        .columns
        .iter()
        .map(|(col, val)| {
            format!(
                "{} = {}",
                dialect.quote_ident(col),
                dialect.format_value(val)
            )
        })
        .collect();

    Ok(format!(
        "DELETE FROM {} WHERE {}",
        table,
        where_parts.join(" AND ")
    ))
}

/// Render a MongoDB shell-style operation string (for display only).
pub fn generate_mongo_operation(change: &SandboxChangeDto) -> String {
    let collection = &change.table_name;
    let db = &change.namespace.database;

    match change.change_type {
        SandboxChangeType::Insert => {
            let doc = change
                .new_values
                .as_ref()
                .map(|v| serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".to_string()))
                .unwrap_or_else(|| "{}".to_string());
            format!(
                "db.getSiblingDB(\"{}\").{}.insertOne({})",
                db, collection, doc
            )
        }
        SandboxChangeType::Update => {
            let filter = change
                .primary_key
                .as_ref()
                .map(|pk| serde_json::to_string(&pk.columns).unwrap_or_else(|_| "{}".to_string()))
                .unwrap_or_else(|| "{}".to_string());
            let update = change
                .new_values
                .as_ref()
                .map(|v| {
                    format!(
                        "{{ $set: {} }}",
                        serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string())
                    )
                })
                .unwrap_or_else(|| "{ $set: {} }".to_string());
            format!(
                "db.getSiblingDB(\"{}\").{}.updateOne({}, {})",
                db, collection, filter, update
            )
        }
        SandboxChangeType::Delete => {
            let filter = change
                .primary_key
                .as_ref()
                .map(|pk| serde_json::to_string(&pk.columns).unwrap_or_else(|_| "{}".to_string()))
                .unwrap_or_else(|| "{}".to_string());
            format!(
                "db.getSiblingDB(\"{}\").{}.deleteOne({})",
                db, collection, filter
            )
        }
    }
}

/// Generate a complete migration script from a list of changes.
pub fn generate_migration_script(driver_id: &str, changes: &[SandboxChangeDto]) -> MigrationScript {
    let mut statements: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if matches!(driver_id.to_lowercase().as_str(), "mongodb" | "documentdb") {
        for change in changes {
            statements.push(generate_mongo_operation(change));
        }

        return MigrationScript {
            sql: statements.join("\n\n"),
            statement_count: statements.len(),
            warnings,
        };
    }

    let dialect = match SqlDialect::from_driver_id(driver_id) {
        Some(d) => d,
        None => {
            warnings.push(format!(
                "Unknown driver '{}', defaulting to PostgreSQL syntax",
                driver_id
            ));
            SqlDialect::Postgres
        }
    };

    for (idx, change) in changes.iter().enumerate() {
        let stmt_result = match change.change_type {
            SandboxChangeType::Insert => {
                if let Some(ref new_values) = change.new_values {
                    Ok(generate_insert(
                        dialect,
                        &change.namespace,
                        &change.table_name,
                        new_values,
                    ))
                } else {
                    Err("INSERT missing new_values".to_string())
                }
            }
            SandboxChangeType::Update => {
                if let (Some(pk), Some(new_values)) = (&change.primary_key, &change.new_values) {
                    generate_update(
                        dialect,
                        &change.namespace,
                        &change.table_name,
                        pk,
                        new_values,
                    )
                } else {
                    Err("UPDATE missing primary_key or new_values".to_string())
                }
            }
            SandboxChangeType::Delete => {
                if let Some(ref pk) = change.primary_key {
                    generate_delete(dialect, &change.namespace, &change.table_name, pk)
                } else {
                    Err("DELETE missing primary_key".to_string())
                }
            }
        };

        match stmt_result {
            Ok(stmt) => {
                statements.push(format!("{}{}", stmt, dialect.terminator()));
            }
            Err(e) => {
                warnings.push(format!("Change {}: {}", idx + 1, e));
            }
        }
    }

    let header = match dialect {
        SqlDialect::Postgres => {
            "-- PostgreSQL Migration Script\n-- Generated by QoreDB Sandbox\n\n"
        }
        SqlDialect::MySql | SqlDialect::MySqlCompatible => {
            "-- MySQL Migration Script\n-- Generated by QoreDB Sandbox\n\n"
        }
        SqlDialect::Sqlite => "-- SQLite Migration Script\n-- Generated by QoreDB Sandbox\n\n",
        SqlDialect::SqlServer => {
            "-- SQL Server Migration Script\n-- Generated by QoreDB Sandbox\n\n"
        }
        SqlDialect::Snowflake => {
            "-- Snowflake Migration Script\n-- Generated by QoreDB Sandbox\n\n"
        }
        SqlDialect::BigQuery => "-- BigQuery Migration Script\n-- Generated by QoreDB Sandbox\n\n",
    };

    let sql = if statements.is_empty() {
        format!("{}-- No changes to apply", header)
    } else {
        let begin = match dialect {
            SqlDialect::SqlServer | SqlDialect::BigQuery => "BEGIN TRANSACTION",
            _ => "BEGIN",
        };
        format!(
            "{}{};\n\n{}\n\nCOMMIT;",
            header,
            begin,
            statements.join("\n")
        )
    };

    MigrationScript {
        sql,
        statement_count: statements.len(),
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_edit_wire_values_keep_exact_digits_in_sql() {
        let change: SandboxChangeDto = serde_json::from_value(serde_json::json!({
            "change_type": "update",
            "namespace": { "database": "test" },
            "table_name": "items",
            "primary_key": { "columns": { "id": { "$qoreInt": "9223372036854775807" } } },
            "new_values": {
                "amount": { "$qoreInt": "9007199254740993" },
                "price": "0.123456789012345678901",
                "optional": null
            }
        }))
        .unwrap();
        let values = change.new_values.as_ref().unwrap();
        assert!(matches!(values["amount"], Value::Int(9007199254740993)));
        assert!(matches!(values["price"], Value::Text(_)));
        for driver in [
            "postgres",
            "mysql",
            "sqlite",
            "sqlserver",
            "snowflake",
            "bigquery",
        ] {
            let script = generate_migration_script(driver, std::slice::from_ref(&change));
            assert_eq!(script.statement_count, 1, "{driver}");
            assert!(script.sql.contains(" = 9007199254740993"), "{driver}");
            assert!(script.sql.contains(" = 9223372036854775807"), "{driver}");
            assert!(script.sql.contains("'0.123456789012345678901'"), "{driver}");
            assert!(script.sql.contains(" = NULL"), "{driver}");
        }
    }

    #[test]
    fn a_backslash_reads_back_as_itself() {
        let path = Value::Text("C:\\new".into());
        let expected = [
            (SqlDialect::Postgres, r"E'C:\\new'"),
            (SqlDialect::MySql, "_utf8mb4 X'433a5c6e6577'"),
            (SqlDialect::MySqlCompatible, r"'C:\\new'"),
            (SqlDialect::Sqlite, r"'C:\new'"),
        ];
        for (dialect, literal) in expected {
            assert_eq!(dialect.format_value(&path), literal);
        }
        // A session of QoreDB takes `\n` for two characters.
        let lines = Value::Text("a\nb".into());
        assert_eq!(SqlDialect::MySql.format_value(&lines), "'a\nb'");
    }

    #[test]
    fn an_array_fits_any_column() {
        let array = Value::Array(vec![
            Value::Text("a\"b".into()),
            Value::Null,
            Value::Array(vec![Value::Int(1)]),
        ]);
        let postgres = SqlDialect::Postgres;
        assert_eq!(postgres.format_value(&array), r#"E'{"a\\"b",NULL,{"1"}}'"#);
        assert_eq!(postgres.format_value(&Value::Array(Vec::new())), "'{}'");
    }

    #[test]
    fn a_change_takes_the_types_of_its_table() {
        let mut change: SandboxChangeDto = serde_json::from_value(serde_json::json!({
            "change_type": "insert",
            "namespace": { "database": "test" },
            "table_name": "items",
            "new_values": { "photo": "AP9B", "tags": ["a"], "note": "\"text\"", "name": "AP9B" }
        }))
        .unwrap();
        let column = |name: &str, data_type: &str| {
            serde_json::json!({
                "name": name, "data_type": data_type, "nullable": true,
                "default_value": null, "is_primary_key": false
            })
        };
        let table: TableSchema = serde_json::from_value(serde_json::json!({
            "columns": [
                column("photo", "bytea"),
                column("tags", "text[]"),
                column("note", "jsonb"),
                column("name", "text")
            ],
            "primary_key": null, "foreign_keys": [], "row_count_estimate": null, "indexes": []
        }))
        .unwrap();
        type_change("postgres", &mut change, &table);
        let sql = generate_migration_script("postgres", &[change]).sql;
        let values = r#"VALUES ('AP9B', '"text"', '\x00ff41', '{"a"}')"#;
        assert!(sql.contains(values), "{sql}");
    }

    #[test]
    fn managed_postgres_drivers_resolve_to_postgres() {
        for driver in [
            "cockroachdb",
            "neon",
            "supabase",
            "timescaledb",
            "yugabytedb",
        ] {
            assert_eq!(
                SqlDialect::from_driver_id(driver),
                Some(SqlDialect::Postgres),
                "{driver} must not fall through to the unknown-driver branch"
            );
        }
    }

    #[test]
    fn wire_compatible_drivers_resolve_to_their_sql_dialect() {
        assert_eq!(SqlDialect::from_driver_id("tidb"), Some(SqlDialect::MySql));
        for driver in ["starrocks", "doris", "singlestore"] {
            assert_eq!(
                SqlDialect::from_driver_id(driver),
                Some(SqlDialect::MySqlCompatible)
            );
        }
        for driver in ["azuresql", "synapse"] {
            assert_eq!(
                SqlDialect::from_driver_id(driver),
                Some(SqlDialect::SqlServer)
            );
        }
    }

    #[test]
    fn non_sql_drivers_have_no_dialect() {
        for driver in ["mongodb", "redis", "valkey", "elasticsearch"] {
            assert_eq!(SqlDialect::from_driver_id(driver), None);
        }
    }

    #[test]
    fn test_quote_ident_postgres() {
        let dialect = SqlDialect::Postgres;
        assert_eq!(dialect.quote_ident("users"), "\"users\"");
        assert_eq!(dialect.quote_ident("user\"name"), "\"user\"\"name\"");
    }

    #[test]
    fn test_quote_ident_mysql() {
        let dialect = SqlDialect::MySql;
        assert_eq!(dialect.quote_ident("users"), "`users`");
        assert_eq!(dialect.quote_ident("user`name"), "`user``name`");
    }

    #[test]
    fn test_format_value_string() {
        let dialect = SqlDialect::Postgres;
        assert_eq!(
            dialect.format_value(&Value::Text("hello".to_string())),
            "'hello'"
        );
        assert_eq!(
            dialect.format_value(&Value::Text("it's".to_string())),
            "'it''s'"
        );
    }

    #[test]
    fn test_generate_insert() {
        let dialect = SqlDialect::Postgres;
        let namespace = Namespace::with_schema("mydb", "public");
        let mut data = HashMap::new();
        data.insert("name".to_string(), Value::Text("John".to_string()));
        data.insert("age".to_string(), Value::Int(30));

        let sql = generate_insert(dialect, &namespace, "users", &data);
        assert!(sql.contains("INSERT INTO"));
        assert!(sql.contains("\"public\".\"users\""));
    }

    #[test]
    fn test_generate_update() {
        let dialect = SqlDialect::Postgres;
        let namespace = Namespace::with_schema("mydb", "public");
        let mut pk = RowData::new();
        pk.columns.insert("id".to_string(), Value::Int(1));
        let mut data = HashMap::new();
        data.insert("name".to_string(), Value::Text("Jane".to_string()));

        let sql = generate_update(dialect, &namespace, "users", &pk, &data).unwrap();
        assert!(sql.contains("UPDATE"));
        assert!(sql.contains("SET"));
        assert!(sql.contains("WHERE"));
    }

    #[test]
    fn test_generate_delete() {
        let dialect = SqlDialect::Postgres;
        let namespace = Namespace::with_schema("mydb", "public");
        let mut pk = RowData::new();
        pk.columns.insert("id".to_string(), Value::Int(1));

        let sql = generate_delete(dialect, &namespace, "users", &pk).unwrap();
        assert!(sql.contains("DELETE FROM"));
        assert!(sql.contains("WHERE"));
    }
}
