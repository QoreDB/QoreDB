// SPDX-License-Identifier: Apache-2.0

//! SQLite Driver
//!
//! Implements the DataEngine trait for SQLite databases using SQLx.
//!
//! ## SQLite Specifics
//!
//! - SQLite is a file-based database, so `host` in ConnectionConfig contains the file path
//! - Supports `:memory:` for in-memory databases
//! - Uses WAL mode for better concurrency
//! - Single namespace per file (no schema switching)
//!
//! ## Transaction Handling
//!
//! Same architecture as PostgreSQL/MySQL: dedicated connection acquired from pool
//! on BEGIN and released on COMMIT/ROLLBACK.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use futures::StreamExt;
use sqlx::pool::PoolConnection;
use sqlx::sqlite::{
    Sqlite, SqliteColumn, SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow,
};
use sqlx::{Column, Executor, Row, SqlSafeStr, SqliteConnection, Statement, TypeInfo, ValueRef};
use tokio::sync::{Mutex, RwLock};

use crate::bytes;
use crate::create_table_sql;
use crate::pinned::{PinnedConnections, StatementConnection, is_open};
use qore_core::branch::{BranchEngine, UNTOUCHED_FILE_OPTION};
use qore_core::cursor::KeysetPlan;
use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::{DataEngine, StreamEvent, StreamSender};
use qore_core::types::{
    CancelSupport, Collection, CollectionList, CollectionListOptions, CollectionType, ColumnInfo,
    ConnectionConfig, FilterOperator, ForeignKey, MaintenanceMessage, MaintenanceMessageLevel,
    MaintenanceOperationInfo, MaintenanceOperationType, MaintenanceRequest, MaintenanceResult,
    Namespace, PaginatedQueryResult, PaginationCapability, QueryId, QueryResult, Row as QRow,
    RowData, RowInsertResult, SchemaGap, SchemaGapKind, SearchMode, SessionId, SnapshotSupport,
    SortDirection, TableColumn, TableIndex, TableQueryOptions, TableSchema, Trigger,
    TriggerDefinition, TriggerEvent, TriggerList, TriggerListOptions, TriggerOperationResult,
    TriggerTiming, TruncateAllResult, Value,
};
use qore_sql::safety;

/// Holds the connection state for a SQLite session.
pub struct SqliteSession {
    pub pool: SqlitePool,
    pub transaction_conn: Mutex<Option<PoolConnection<Sqlite>>>,
    pub db_path: String,
    pinned: PinnedConnections<PoolConnection<Sqlite>>,
    /// Shared with the pool, which applies it to its connections.
    read_only: Arc<AtomicBool>,
}

impl SqliteSession {
    pub fn new(pool: SqlitePool, db_path: String, read_only: Arc<AtomicBool>) -> Self {
        Self {
            pool,
            transaction_conn: Mutex::new(None),
            db_path,
            pinned: PinnedConnections::default(),
            read_only,
        }
    }

    async fn acquire(&self) -> EngineResult<PoolConnection<Sqlite>> {
        self.pool
            .acquire()
            .await
            .map_err(|e| EngineError::connection_failed(e.to_string()))
    }

    async fn statement_connection(
        &self,
        query_id: QueryId,
    ) -> EngineResult<StatementConnection<'_, PoolConnection<Sqlite>>> {
        if let Some(pinned) = self.pinned.get(query_id).await? {
            return Ok(StatementConnection::Pinned(pinned));
        }
        let transaction = self.transaction_conn.lock().await;
        if transaction.is_some() {
            return Ok(StatementConnection::Transaction(transaction));
        }
        drop(transaction);
        Ok(StatementConnection::Pooled(self.acquire().await?))
    }
}

pub struct SqliteDriver {
    sessions: Arc<RwLock<HashMap<SessionId, Arc<SqliteSession>>>>,
}

impl SqliteDriver {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn insert_row_impl(
        &self,
        session: SessionId,
        table: &str,
        data: &RowData,
        returning_columns: &[String],
    ) -> EngineResult<RowInsertResult> {
        let sqlite_session = self.get_session(session).await?;
        let data = &*Self::restore_bytes(&sqlite_session, table, data).await?;

        let table_name = Self::quote_ident(table);

        let mut keys: Vec<&String> = data.columns.keys().collect();
        keys.sort();

        let mut sql = if keys.is_empty() {
            format!("INSERT INTO {} DEFAULT VALUES", table_name)
        } else {
            let cols_str = keys
                .iter()
                .map(|k| Self::quote_ident(k))
                .collect::<Vec<_>>()
                .join(", ");
            let params_str = vec!["?"; keys.len()].join(", ");
            format!(
                "INSERT INTO {} ({}) VALUES ({})",
                table_name, cols_str, params_str
            )
        };

        if !returning_columns.is_empty() {
            sql.push_str(" RETURNING ");
            sql.push_str(
                &returning_columns
                    .iter()
                    .map(|column| Self::quote_ident(column))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        for k in &keys {
            let val = data.columns.get(*k).unwrap();
            query = Self::bind_param(query, val);
        }

        let start = Instant::now();
        let mut tx_guard = sqlite_session.transaction_conn.lock().await;
        if !returning_columns.is_empty() {
            let rows = if let Some(ref mut conn) = *tx_guard {
                query.fetch_all(&mut **conn).await
            } else {
                query.fetch_all(&sqlite_session.pool).await
            }
            .map_err(|error| EngineError::execution_error(error.to_string()))?;
            let returned_values = if rows.len() == 1 {
                let row = &rows[0];
                let decoded = convert_row_with_decoders(row, &build_decoders(row.columns()));
                Some(RowData {
                    columns: row
                        .columns()
                        .iter()
                        .zip(decoded.values)
                        .map(|(column, value)| (column.name().to_string(), value))
                        .collect(),
                })
            } else {
                None
            };
            return Ok(RowInsertResult {
                result: QueryResult::with_affected_rows(
                    rows.len() as u64,
                    start.elapsed().as_secs_f64() * 1000.0,
                ),
                returned_values,
            });
        }
        let result = if let Some(ref mut conn) = *tx_guard {
            query.execute(&mut **conn).await
        } else {
            query.execute(&sqlite_session.pool).await
        };

        let result = result.map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(QueryResult::with_affected_rows(
            result.rows_affected(),
            start.elapsed().as_micros() as f64 / 1000.0,
        )
        .into())
    }

    async fn create_pool(
        config: &ConnectionConfig,
        max_connections: u32,
        min_connections: u32,
        acquire_timeout_secs: u64,
        run_test_query: bool,
        read_only: Arc<AtomicBool>,
    ) -> EngineResult<SqlitePool> {
        let opts = Self::build_connect_options(config);
        // SQLite itself then refuses a write that the analysis of the SQL missed.
        async fn apply_read_only(
            conn: &mut SqliteConnection,
            read_only: bool,
        ) -> Result<(), sqlx::Error> {
            let pragma = match read_only {
                true => "PRAGMA query_only = ON",
                false => "PRAGMA query_only = OFF",
            };
            sqlx::query(pragma).execute(conn).await.map(|_| ())
        }
        let read_only_when_idle = Arc::clone(&read_only);

        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .min_connections(min_connections)
            .acquire_timeout(std::time::Duration::from_secs(acquire_timeout_secs))
            .after_connect(move |conn, _| {
                let read_only = read_only.load(Ordering::Acquire);
                Box::pin(apply_read_only(conn, read_only))
            })
            // The setting of the connection may have changed since.
            .before_acquire(move |conn, _| {
                let read_only = read_only_when_idle.load(Ordering::Acquire);
                Box::pin(async move { apply_read_only(conn, read_only).await.map(|()| true) })
            })
            .connect_with(opts)
            .await
            .map_err(|e| EngineError::connection_failed(e.to_string()))?;

        if run_test_query {
            sqlx::query("SELECT 1")
                .execute(&pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
        }

        Ok(pool)
    }

    pub(crate) async fn get_session(&self, session: SessionId) -> EngineResult<Arc<SqliteSession>> {
        let sessions = self.sessions.read().await;
        sessions
            .get(&session)
            .cloned()
            .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))
    }

    /// SQLite looks for the name of a new index in what the connection last
    /// knew of the schema. When another one has dropped it since, `CREATE INDEX`
    /// fails, and does nothing at all with `IF NOT EXISTS`.
    async fn refresh_schema(conn: &mut SqliteConnection, query: &str) -> EngineResult<()> {
        let text = query.trim_start();
        // A comment may hide the keyword, and the extra read costs nothing.
        if text.starts_with(['-', '/'])
            || text
                .get(..6)
                .is_some_and(|word| word.eq_ignore_ascii_case("create"))
        {
            sqlx::query("SELECT 1 FROM sqlite_schema LIMIT 1")
                .fetch_optional(conn)
                .await
                .map_err(|error| EngineError::execution_error(error.to_string()))?;
        }
        Ok(())
    }

    /// The column at `rank`, from 1, in the primary key of `table`.
    async fn primary_key_column(
        pool: &SqlitePool,
        table: &str,
        rank: i64,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?) WHERE pk = ?")
            .bind(table)
            .bind(rank)
            .fetch_optional(pool)
            .await
    }

    /// SQLite ignores the setting of the foreign keys inside a transaction.
    async fn begin(
        &self,
        session: SessionId,
        statement: &str,
        foreign_keys: bool,
    ) -> EngineResult<()> {
        let sqlite_session = self.get_session(session).await?;
        let mut tx = sqlite_session.transaction_conn.lock().await;

        if tx.is_some() {
            return Err(EngineError::transaction_error(
                "A transaction is already active on this session",
            ));
        }

        let mut conn = sqlite_session.pool.acquire().await.map_err(|e| {
            EngineError::connection_failed(format!(
                "Failed to acquire connection for transaction: {}",
                e
            ))
        })?;

        let failed =
            |e| EngineError::execution_error(format!("Failed to begin transaction: {}", e));
        if !foreign_keys {
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&mut *conn)
                .await
                .map_err(failed)?;
        }
        let begun = sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&mut *conn)
            .await;
        if let Err(error) = begun {
            Self::enforce_foreign_keys(conn).await;
            return Err(failed(error));
        }

        *tx = Some(conn);
        Ok(())
    }

    /// Before the connection serves anything else.
    async fn enforce_foreign_keys(mut conn: PoolConnection<Sqlite>) {
        let enforced = sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *conn)
            .await;
        if let Err(error) = enforced {
            tracing::warn!(%error, "Closing a connection without foreign keys");
            conn.close_on_drop();
        }
    }

    /// Whether a transaction was open. SQLite ends some by itself, for instance
    /// when the disk is full, and then refuses the `ROLLBACK`.
    async fn roll_back(conn: &mut PoolConnection<Sqlite>) -> bool {
        sqlx::query("ROLLBACK").execute(&mut **conn).await.is_ok()
    }

    fn quote_ident(name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    fn build_connect_options(config: &ConnectionConfig) -> SqliteConnectOptions {
        // A path is no URL: `%20` and `?` are part of the name of the file.
        let options = Self::in_memory()
            .filter(|_| Self::is_in_memory(&config.host))
            .unwrap_or_else(|| SqliteConnectOptions::new().filename(&config.host))
            .busy_timeout(std::time::Duration::from_secs(30));
        if config
            .options
            .get(UNTOUCHED_FILE_OPTION)
            .is_some_and(|value| value == "1")
        {
            return options.read_only(true);
        }
        // The journal mode is written in the file: reading it changes nothing.
        if config.read_only {
            return options;
        }
        options
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
    }

    fn in_memory() -> Option<SqliteConnectOptions> {
        "sqlite::memory:".parse().ok()
    }

    fn is_in_memory(path: &str) -> bool {
        matches!(path.trim(), ":memory:" | "sqlite::memory:")
    }

    /// `row` with the bytes of the columns declared to hold some. A type binds
    /// nothing here: what is not bytes is stored as the text it is.
    async fn restore_bytes<'a>(
        session: &SqliteSession,
        table: &str,
        row: &'a RowData,
    ) -> EngineResult<Cow<'a, RowData>> {
        if !bytes::has_text(row) {
            return Ok(Cow::Borrowed(row));
        }
        let mut binary = Self::binary_columns(session, table).await?;
        binary.retain(|name, declared| {
            let text = row.columns.get(name).and_then(Value::as_text);
            // Hexadecimal digits in a BINARY(16) are no base64: it would not fit.
            text.and_then(bytes::from_text)
                .is_some_and(|bytes| declared_length(declared).is_none_or(|n| bytes.len() <= n))
        });
        let written_as_bytes = binary.into_keys().collect();
        bytes::restore(row, &written_as_bytes)
    }

    /// The columns declared to hold bytes, with their type. They can hold anything
    /// all the same.
    async fn binary_columns(
        session: &SqliteSession,
        table: &str,
    ) -> EngineResult<HashMap<String, String>> {
        let query = sqlx::query_as::<_, (String, String)>(
            "SELECT name, type FROM pragma_table_info(?) \
             WHERE type LIKE '%BLOB%' OR type LIKE '%BINARY%'",
        )
        .bind(table);
        let mut transaction = session.transaction_conn.lock().await;
        let names = match transaction.as_mut() {
            Some(conn) => query.fetch_all(&mut **conn).await,
            None => query.fetch_all(&session.pool).await,
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;
        Ok(names.into_iter().collect())
    }

    /// The condition that finds the value shown in `column`, and what it binds.
    ///
    /// Bytes are shown as base64, whatever the declared type of their column. In
    /// a `BLOB` column, a text is too. Each term can use an index.
    fn key_condition(
        column: &str,
        value: &Value,
        binary: &HashMap<String, String>,
        bound: &mut Vec<Value>,
    ) -> String {
        let is_text_shown_as_bytes = binary
            .get(column)
            .is_some_and(|declared| is_decoded_as_blob(declared));
        let column = Self::quote_ident(column);
        let Some(key) = value.as_text().and_then(bytes::from_text) else {
            bound.push(value.clone());
            return format!("{column} = ?");
        };
        let key = Value::Bytes(key);
        if is_text_shown_as_bytes {
            bound.extend([key.clone(), key]);
            format!("({column} = ? OR {column} = CAST(? AS TEXT))")
        } else {
            bound.extend([value.clone(), key]);
            format!("({column} = ? OR {column} = ?)")
        }
    }

    fn bind_param<'q>(
        query: sqlx::query::Query<'q, Sqlite, sqlx::sqlite::SqliteArguments>,
        value: &'q Value,
    ) -> sqlx::query::Query<'q, Sqlite, sqlx::sqlite::SqliteArguments> {
        match value {
            Value::Null => query.bind(Option::<String>::None),
            Value::Bool(b) => query.bind(b),
            Value::Int(i) => query.bind(i),
            Value::Float(f) => query.bind(f),
            Value::Text(s) => query.bind(s.as_str()),
            Value::Bytes(b) => query.bind(b.as_slice()),
            Value::Json(j) => query.bind(j.to_string()),
            Value::Array(_) => query.bind(Option::<String>::None),
        }
    }

    /// Extracts a value from a SqliteRow by inspecting its actual runtime
    /// storage class. Used for columns SQLx could not type statically — it
    /// reports those as `NULL`, e.g. expressions or columns declared without
    /// a type — and as the recovery path when a dispatched decoder fails.
    /// SQLite is dynamically typed, so the storage class is read per value
    /// rather than per column.
    fn extract_value(row: &SqliteRow, idx: usize) -> Value {
        let raw = match row.try_get_raw(idx) {
            Ok(raw) => raw,
            Err(_) => return Value::Null,
        };
        if raw.is_null() {
            return Value::Null;
        }

        // For a non-NULL value, `type_info()` reflects the real storage class.
        let decoded = match raw.type_info().name() {
            "INTEGER" => row.try_get::<i64, _>(idx).map(Value::Int),
            "REAL" => row.try_get::<f64, _>(idx).map(Value::Float),
            "BLOB" => row.try_get::<Vec<u8>, _>(idx).map(Value::Bytes),
            _ => row
                .try_get::<String, _>(idx)
                .map(Value::Text)
                // Not every text is valid UTF-8, and it is no NULL all the same.
                .or_else(|_| row.try_get::<Vec<u8>, _>(idx).map(Value::Bytes)),
        };
        decoded.unwrap_or(Value::Null)
    }

    fn get_column_info(row: &SqliteRow) -> Vec<ColumnInfo> {
        row.columns()
            .iter()
            .map(|col| ColumnInfo {
                name: col.name().into(),
                data_type: col.type_info().name().into(),
                nullable: true, // SQLite doesn't easily expose nullability from row metadata
                masked: false,
            })
            .collect()
    }
    fn validate_path(path: &str) -> EngineResult<()> {
        let path = path.trim();

        if Self::is_in_memory(path) {
            return Ok(());
        }

        if path.eq_ignore_ascii_case("localhost") {
            return Err(EngineError::connection_failed(
                "Invalid SQLite path: 'localhost'. Please select a valid file path.".to_string(),
            ));
        }

        if path.is_empty() {
            return Err(EngineError::connection_failed(
                "SQLite path cannot be empty.".to_string(),
            ));
        }

        let path_lower = path.to_lowercase();
        let valid_extensions = [".db", ".sqlite", ".sqlite3", ".db3", ".s3db", ".sl3"];
        let has_extension = valid_extensions.iter().any(|ext| path_lower.ends_with(ext));

        if !has_extension && path.contains("://") {
            return Err(EngineError::connection_failed(format!(
                "Invalid SQLite path format: {}",
                path
            )));
        }

        Ok(())
    }
}

/// Whether connecting would create the file that is not at `path`.
pub(super) fn check_new_file(path: &Path, read_only: bool) -> EngineResult<()> {
    if read_only {
        return Err(EngineError::connection_failed(format!(
            "The file '{}' does not exist",
            path.display()
        )));
    }
    let folder = path.parent().filter(|folder| *folder != Path::new(""));
    match folder.is_none_or(Path::is_dir) {
        true => Ok(()),
        false => Err(EngineError::connection_failed(format!(
            "The folder of '{}' does not exist",
            path.display()
        ))),
    }
}

impl Default for SqliteDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether SQLx takes a column of this declared type for a `BLOB`, so that even
/// a text comes out of it as bytes. `BINARY(16)` is a type that it does not know.
fn is_decoded_as_blob(declared: &str) -> bool {
    let declared = declared.to_ascii_lowercase();
    declared.contains("blob")
        && !["int", "char", "clob", "text"]
            .iter()
            .any(|other| declared.contains(other))
}

/// The `n` of a type declared as `BINARY(n)`.
fn declared_length(declared: &str) -> Option<usize> {
    let (_, after) = declared.split_once('(')?;
    after.split_once(')')?.0.trim().parse().ok()
}

/// Per-column typed decoder.
///
/// `SqliteColumn::type_info()` reports the type SQLx infers for a statement
/// column: a declared schema type, an inferred storage class, or `NULL` when
/// SQLx cannot determine one (expressions, untyped columns). Dispatching
/// one decoder per column up-front avoids a per-value `try_get` cascade — each
/// failed `try_get` built a `format!()`-ed error message in sqlx, ~28 % of CPU
/// active time on the profiled workload (see `doc/internals/PROFILES.md`,
/// snapshot 2026-04-26).
///
/// Columns SQLx reports as `NULL` carry no usable static type, so they use
/// [`SqliteDecoder::Fallback`], which reads each value's runtime storage class.
#[derive(Clone, Copy)]
enum SqliteDecoder {
    Int,
    Float,
    Bool,
    Text,
    Bytes,
    Fallback,
}

impl SqliteDecoder {
    fn for_type(name: &str) -> Self {
        // sqlx-sqlite reports the dynamic storage class first; we also
        // accept the common declared-type aliases that surface for typed
        // column definitions and computed columns.
        match name {
            "INTEGER" | "INT" | "BIGINT" | "SMALLINT" | "TINYINT" | "MEDIUMINT" | "INT2"
            | "INT4" | "INT8" | "UNSIGNED BIG INT" => Self::Int,
            "REAL" | "DOUBLE" | "DOUBLE PRECISION" | "FLOAT" | "NUMERIC" | "DECIMAL" => Self::Float,
            "BOOLEAN" | "BOOL" => Self::Bool,
            "TEXT" | "CLOB" | "VARCHAR" | "CHARACTER" | "CHAR" | "NCHAR" | "NVARCHAR"
            | "VARYING CHARACTER" | "NATIVE CHARACTER" => Self::Text,
            "BLOB" => Self::Bytes,
            // `NULL` means SQLx could not type the column — fall through to a
            // per-value runtime probe instead of assuming every value is NULL.
            _ => Self::Fallback,
        }
    }

    #[inline]
    fn decode(self, row: &SqliteRow, idx: usize) -> Value {
        match self {
            Self::Int => match row.try_get::<Option<i64>, _>(idx) {
                Ok(Some(v)) => Value::Int(v),
                Ok(None) => Value::Null,
                Err(_) => SqliteDriver::extract_value(row, idx),
            },
            Self::Float => match row.try_get::<Option<f64>, _>(idx) {
                Ok(Some(v)) => Value::Float(v),
                Ok(None) => Value::Null,
                Err(_) => SqliteDriver::extract_value(row, idx),
            },
            // The column can hold any integer, and `2` is no boolean.
            Self::Bool => match SqliteDriver::extract_value(row, idx) {
                Value::Int(flag @ (0 | 1)) => Value::Bool(flag == 1),
                value => value,
            },
            Self::Text => match row.try_get::<Option<String>, _>(idx) {
                Ok(Some(v)) => Value::Text(v),
                Ok(None) => Value::Null,
                Err(_) => SqliteDriver::extract_value(row, idx),
            },
            Self::Bytes => match row.try_get::<Option<Vec<u8>>, _>(idx) {
                Ok(Some(v)) => Value::Bytes(v),
                Ok(None) => Value::Null,
                Err(_) => SqliteDriver::extract_value(row, idx),
            },
            Self::Fallback => SqliteDriver::extract_value(row, idx),
        }
    }
}

/// When a trigger fires, read from its header: its body names other events.
fn trigger_moment(sql: &str) -> (TriggerTiming, TriggerEvent) {
    let mut words = Vec::new();
    let mut rest = sql.trim_start();
    // Longest header: CREATE TEMP TRIGGER IF NOT EXISTS schema.name INSTEAD OF INSERT
    while words.len() < 11 {
        let Some(first) = rest.chars().next() else {
            break;
        };
        let end = match first {
            '-' if rest.starts_with("--") => rest.find('\n').map(|at| (at + 1, false)),
            '/' if rest.starts_with("/*") => rest.find("*/").map(|at| (at + 2, false)),
            '"' | '\'' | '`' | '[' => {
                let close = if first == '[' { ']' } else { first };
                let mut end = rest[1..].find(close).map(|at| at + 2);
                // A doubled quote belongs to the name.
                while let Some(at) = end.filter(|at| rest[*at..].starts_with(close)) {
                    end = rest[at + 1..].find(close).map(|next| at + next + 2);
                }
                end.map(|at| (at, true))
            }
            c if c.is_alphanumeric() || c == '_' => Some((
                rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                    .unwrap_or(rest.len()),
                true,
            )),
            c => Some((c.len_utf8(), c == '.')),
        };
        let Some((end, kept)) = end else { break };
        if kept {
            words.push(rest[..end].to_uppercase());
        }
        rest = rest[end..].trim_start();
    }

    let mut words = words.iter().map(String::as_str).peekable();
    words.by_ref().find(|word| *word == "TRIGGER");
    if words.peek() == Some(&"IF") {
        words.by_ref().take(3).for_each(drop);
    }
    words.next();
    if words.peek() == Some(&".") {
        words.by_ref().take(2).for_each(drop);
    }
    let timing = match words.peek() {
        Some(&"BEFORE") => TriggerTiming::Before,
        Some(&"INSTEAD") => TriggerTiming::InsteadOf,
        // SQLite's own default is BEFORE when the header says nothing.
        Some(&"INSERT" | &"UPDATE" | &"DELETE") => TriggerTiming::Before,
        _ => TriggerTiming::After,
    };
    let event = words
        .find_map(|word| match word {
            "INSERT" => Some(TriggerEvent::Insert),
            "UPDATE" => Some(TriggerEvent::Update),
            "DELETE" => Some(TriggerEvent::Delete),
            _ => None,
        })
        .unwrap_or(TriggerEvent::Insert);
    (timing, event)
}

fn build_decoders(cols: &[SqliteColumn]) -> Vec<SqliteDecoder> {
    cols.iter()
        .map(|col| SqliteDecoder::for_type(col.type_info().name()))
        .collect()
}

fn convert_row_with_decoders(row: &SqliteRow, decoders: &[SqliteDecoder]) -> QRow {
    let mut values = Vec::with_capacity(decoders.len());
    for (idx, decoder) in decoders.iter().enumerate() {
        values.push(decoder.decode(row, idx));
    }
    QRow { values }
}

#[async_trait]
impl DataEngine for SqliteDriver {
    fn driver_id(&self) -> &'static str {
        "sqlite"
    }

    fn driver_name(&self) -> &'static str {
        "SQLite"
    }

    fn branches(&self) -> Option<&dyn BranchEngine> {
        Some(self)
    }

    async fn test_connection(&self, config: &ConnectionConfig) -> EngineResult<()> {
        Self::validate_path(&config.host)?;
        let connects_read_only = config.read_only;
        let mut config = config.clone();
        config.read_only = true;
        // A test leaves nothing behind, neither the file nor its journal mode.
        let path = Path::new(&config.host);
        // SQLite itself reads a URI.
        let is_uri = config.host.starts_with("file:");
        if !is_uri && !Self::is_in_memory(&config.host) && !path.exists() {
            check_new_file(path, connects_read_only)?;
            config.host = ":memory:".into();
        }
        let read_only = Arc::new(AtomicBool::new(true));
        let pool = Self::create_pool(&config, 1, 0, 10, true, read_only).await?;
        pool.close().await;
        Ok(())
    }

    async fn connect(&self, config: &ConnectionConfig) -> EngineResult<SessionId> {
        Self::validate_path(&config.host)?;

        let max_connections = config.pool_max_connections.unwrap_or(5);
        let min_connections = config.pool_min_connections.unwrap_or(0);
        let acquire_timeout = config.pool_acquire_timeout_secs.unwrap_or(30);

        let read_only = Arc::new(AtomicBool::new(config.read_only));
        let pool = Self::create_pool(
            config,
            max_connections,
            min_connections,
            acquire_timeout as u64,
            false,
            Arc::clone(&read_only),
        )
        .await?;

        let session_id = SessionId::new();
        let session = Arc::new(SqliteSession::new(pool, config.host.clone(), read_only));

        let mut sessions = self.sessions.write().await;
        sessions.insert(session_id, session);

        Ok(session_id)
    }

    async fn disconnect(&self, session: SessionId) -> EngineResult<()> {
        let session = {
            let mut sessions = self.sessions.write().await;
            sessions
                .remove(&session)
                .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))?
        };

        {
            let mut tx = session.transaction_conn.lock().await;
            if let Some(mut conn) = tx.take() {
                Self::roll_back(&mut conn).await;
            }
        }
        session.pinned.cancel(None);
        session.pinned.clear();

        session.pool.close().await;
        Ok(())
    }

    async fn ping(&self, session: SessionId) -> EngineResult<()> {
        let session = self.get_session(session).await?;
        sqlx::query("SELECT 1")
            .execute(&session.pool)
            .await
            .map_err(|e| EngineError::connection_failed(format!("Ping failed: {e}")))?;
        Ok(())
    }

    async fn list_namespaces(&self, session: SessionId) -> EngineResult<Vec<Namespace>> {
        let sqlite_session = self.get_session(session).await?;

        // SQLite has one database per file — expose the filename as the namespace.
        let db_name = if sqlite_session.db_path == ":memory:" {
            "memory".to_string()
        } else {
            std::path::Path::new(&sqlite_session.db_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("main")
                .to_string()
        };

        Ok(vec![Namespace::new(db_name)])
    }

    async fn list_collections(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: CollectionListOptions,
    ) -> EngineResult<CollectionList> {
        let sqlite_session = self.get_session(session).await?;
        let pool = &sqlite_session.pool;

        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        let count_query = r#"
            SELECT COUNT(*)
            FROM sqlite_master
            WHERE type IN ('table', 'view')
            AND substr(name, 1, 7) != 'sqlite_'
            AND ($1 IS NULL OR name LIKE $2)
        "#;

        let count_row: (i64,) = sqlx::query_as(count_query)
            .bind(&search_pattern)
            .bind(&search_pattern)
            .fetch_one(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let total_count = count_row.0;

        let mut query_str = r#"
            SELECT name, type
            FROM sqlite_master
            WHERE type IN ('table', 'view')
            AND substr(name, 1, 7) != 'sqlite_'
            AND ($1 IS NULL OR name LIKE $2)
            ORDER BY name
        "#
        .to_string();

        if let Some(limit) = options.page_size {
            query_str.push_str(&format!(" LIMIT {}", limit));
            if let Some(page) = options.page {
                let offset = (page.max(1) - 1) * limit;
                query_str.push_str(&format!(" OFFSET {}", offset));
            }
        }

        let rows: Vec<(String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(query_str.as_str()))
            .bind(&search_pattern)
            .bind(&search_pattern)
            .fetch_all(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let collections = rows
            .into_iter()
            .map(|(name, obj_type)| {
                let collection_type = match obj_type.as_str() {
                    "view" => CollectionType::View,
                    _ => CollectionType::Table,
                };
                Collection {
                    namespace: namespace.clone(),
                    name,
                    collection_type,
                }
            })
            .collect();

        Ok(CollectionList {
            collections,
            total_count: total_count as u32,
        })
    }

    async fn list_triggers(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: TriggerListOptions,
    ) -> EngineResult<TriggerList> {
        let sqlite_session = self.get_session(session).await?;
        let pool = &sqlite_session.pool;

        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        let count_row: (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(*)
            FROM sqlite_master
            WHERE type = 'trigger'
              AND (? IS NULL OR name LIKE ?)
            "#,
        )
        .bind(&search_pattern)
        .bind(&search_pattern)
        .fetch_one(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let total_count = count_row.0;

        let mut query_str = r#"
            SELECT name, tbl_name, sql
            FROM sqlite_master
            WHERE type = 'trigger'
              AND (? IS NULL OR name LIKE ?)
            ORDER BY name
        "#
        .to_string();

        if let Some(limit) = options.page_size {
            query_str.push_str(&format!(" LIMIT {}", limit));
            if let Some(page) = options.page {
                let offset = (page.max(1) - 1) * limit;
                query_str.push_str(&format!(" OFFSET {}", offset));
            }
        }

        let rows: Vec<(String, String, Option<String>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(query_str.as_str()))
                .bind(&search_pattern)
                .bind(&search_pattern)
                .fetch_all(pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let triggers = rows
            .into_iter()
            .map(|(name, table_name, sql)| {
                let (timing, event) = trigger_moment(sql.as_deref().unwrap_or(""));
                let events = vec![event];

                Trigger {
                    namespace: namespace.clone(),
                    name,
                    table_name,
                    timing,
                    events,
                    enabled: true,
                    function_name: None,
                }
            })
            .collect();

        Ok(TriggerList {
            triggers,
            total_count: total_count as u32,
        })
    }

    fn supports_triggers(&self) -> bool {
        true
    }

    async fn get_trigger_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
    ) -> EngineResult<TriggerDefinition> {
        let sqlite_session = self.get_session(session).await?;
        let (table_name, definition): (String, String) = sqlx::query_as(
            "SELECT tbl_name, sql FROM sqlite_master WHERE type = 'trigger' AND name = ?",
        )
        .bind(trigger_name)
        .fetch_optional(&sqlite_session.pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?
        .ok_or_else(|| {
            EngineError::execution_error(format!("Trigger '{trigger_name}' not found"))
        })?;
        let (timing, event) = trigger_moment(&definition);
        Ok(TriggerDefinition {
            name: trigger_name.to_string(),
            namespace: namespace.clone(),
            table_name,
            timing,
            events: vec![event],
            definition,
            enabled: true,
            function_name: None,
        })
    }

    async fn drop_trigger(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        trigger_name: &str,
        _table_name: &str,
    ) -> EngineResult<TriggerOperationResult> {
        let sqlite_session = self.get_session(session).await?;

        let sql = format!("DROP TRIGGER IF EXISTS {}", Self::quote_ident(trigger_name));

        let start = Instant::now();

        let mut tx_guard = sqlite_session.transaction_conn.lock().await;
        let result = if let Some(ref mut conn) = *tx_guard {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .execute(&mut **conn)
                .await
        } else {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .execute(&sqlite_session.pool)
                .await
        };

        result
            .map_err(|e| EngineError::execution_error(format!("Failed to drop trigger: {}", e)))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        Ok(TriggerOperationResult {
            success: true,
            executed_command: sql,
            message: None,
            execution_time_ms,
        })
    }

    async fn create_database(
        &self,
        _session: SessionId,
        _name: &str,
        _options: Option<Value>,
    ) -> EngineResult<()> {
        // SQLite materialises a database by opening a new file path, not by SQL.
        Err(EngineError::not_supported(
            "SQLite databases are created by opening a new file path",
        ))
    }

    async fn drop_database(&self, _session: SessionId, _name: &str) -> EngineResult<()> {
        // SQLite databases are deleted by removing the file.
        Err(EngineError::not_supported(
            "SQLite databases are deleted by removing the file",
        ))
    }

    async fn execute_stream(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        self.execute_stream_in_namespace(session, None, query, query_id, sender)
            .await
    }

    async fn execute_stream_in_namespace(
        &self,
        session: SessionId,
        _namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        if let Some(danger) = safety::classify_sqlite_dangerous(query) {
            return Err(EngineError::not_supported(danger.reason()));
        }
        let sqlite_session = self.get_session(session).await?;

        let returns_rows = safety::returns_rows(self.driver_id(), query)
            .unwrap_or_else(|_| safety::is_select_prefix(query));

        if !returns_rows {
            let result = self
                .execute_in_namespace(session, None, query, query_id)
                .await?;
            let _ = sender
                .send(StreamEvent::Done(result.affected_rows.unwrap_or(0)))
                .await;
            return Ok(());
        }

        let mut conn = sqlite_session.statement_connection(query_id).await?;
        let mut stream = sqlx::query(sqlx::AssertSqlSafe(query)).fetch(&mut **conn);
        let mut columns_sent = false;
        let mut decoders: Vec<SqliteDecoder> = Vec::new();
        let mut row_count = 0;
        let mut stream_error: Option<String> = None;
        let mut batch = Vec::with_capacity(500);

        while let Some(item) = stream.next().await {
            match item {
                Ok(sqlite_row) => {
                    if !columns_sent {
                        let columns = Self::get_column_info(&sqlite_row);
                        decoders = build_decoders(sqlite_row.columns());
                        if sender.send(StreamEvent::Columns(columns)).await.is_err() {
                            break;
                        }
                        columns_sent = true;
                    }

                    let row = convert_row_with_decoders(&sqlite_row, &decoders);
                    batch.push(row);
                    row_count += 1;

                    if batch.len() >= 500 {
                        if sender
                            .send(StreamEvent::RowBatch(std::mem::replace(
                                &mut batch,
                                Vec::with_capacity(500),
                            )))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                Err(e) => {
                    let error_msg = e.to_string();
                    let _ = sender.send(StreamEvent::Error(error_msg.clone())).await;
                    stream_error = Some(error_msg);
                    break;
                }
            }
        }

        drop(stream);
        if !columns_sent && stream_error.is_none() && !sender.is_closed() {
            // An empty result still has a schema. Prepare again only here;
            // populated results keep the runtime types used by their decoders.
            let statement = (&mut **conn)
                .prepare(sqlx::AssertSqlSafe(query).into_sql_str())
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            let columns = statement
                .columns()
                .iter()
                .map(|column| ColumnInfo {
                    name: column.name().into(),
                    data_type: column.type_info().name().into(),
                    nullable: true,
                    masked: false,
                })
                .collect();
            let _ = sender.send(StreamEvent::Columns(columns)).await;
        }

        if !batch.is_empty() {
            let _ = sender.send(StreamEvent::RowBatch(batch)).await;
        }

        if stream_error.is_none() {
            let _ = sender.send(StreamEvent::Done(row_count)).await;
        }

        if let Some(err) = stream_error {
            return Err(EngineError::execution_error(err));
        }

        Ok(())
    }

    async fn execute(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        self.execute_in_namespace(session, None, query, query_id)
            .await
    }

    async fn execute_in_namespace(
        &self,
        session: SessionId,
        _namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        // Block ATTACH DATABASE (mounts arbitrary files past the read-only
        // flag) and the specific destructive PRAGMA assignments
        // (`writable_schema`, `journal_mode = OFF`, `foreign_keys = OFF`).
        // Read-only PRAGMA inspections used by the UI remain allowed. See
        // audit B3-C4 / B3-C5.
        if let Some(danger) = safety::classify_sqlite_dangerous(query) {
            return Err(EngineError::not_supported(danger.reason()));
        }
        let sqlite_session = self.get_session(session).await?;
        let start = Instant::now();

        let returns_rows = safety::returns_rows(self.driver_id(), query)
            .unwrap_or_else(|_| safety::is_select_prefix(query));

        let query_error = |e: sqlx::Error| {
            let msg = e.to_string();
            if msg.contains("syntax") {
                EngineError::syntax_error(msg)
            } else {
                EngineError::execution_error(msg)
            }
        };
        let mut conn = sqlite_session.statement_connection(query_id).await?;

        if returns_rows {
            let sqlite_rows: Vec<SqliteRow> = sqlx::query(sqlx::AssertSqlSafe(query))
                .fetch_all(&mut **conn)
                .await
                .map_err(query_error)?;

            let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
            let Some(first) = sqlite_rows.first() else {
                return Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    affected_rows: None,
                    execution_time_ms,
                });
            };
            let decoders = build_decoders(first.columns());
            return Ok(QueryResult {
                columns: Self::get_column_info(first),
                rows: sqlite_rows
                    .iter()
                    .map(|r| convert_row_with_decoders(r, &decoders))
                    .collect(),
                affected_rows: None,
                execution_time_ms,
            });
        }

        Self::refresh_schema(&mut conn, query).await?;
        let executed = sqlx::query(sqlx::AssertSqlSafe(query))
            .execute(&mut **conn)
            .await;
        // A script that stops within its own transaction would leave it open on
        // a connection of the pool, and the file locked.
        if executed.is_err()
            && matches!(conn, StatementConnection::Pooled(_))
            && query.to_ascii_lowercase().contains("begin")
        {
            let _ = sqlx::query("ROLLBACK").execute(&mut **conn).await;
        }
        Ok(QueryResult::with_affected_rows(
            executed.map_err(query_error)?.rows_affected(),
            start.elapsed().as_micros() as f64 / 1000.0,
        ))
    }

    async fn describe_table(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        table: &str,
    ) -> EngineResult<TableSchema> {
        let sqlite_session = self.get_session(session).await?;
        let pool = &sqlite_session.pool;

        let table_ident = Self::quote_ident(table);
        let failed = |e: sqlx::Error| EngineError::execution_error(e.to_string());

        let objects: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT type, name, sql FROM sqlite_master WHERE tbl_name = ? COLLATE NOCASE",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .map_err(failed)?;
        let source = objects
            .iter()
            .find(|(kind, name, _)| kind == "table" && name.eq_ignore_ascii_case(table))
            .map(|(_, _, sql)| sql.as_deref().and_then(create_table_sql::parse));

        let mut gaps = Vec::new();
        let mut gap = |kind, name: &str| {
            gaps.push(SchemaGap {
                kind,
                name: name.to_string(),
                detail: None,
            })
        };
        // A virtual table, or text that was not understood: what only the text
        // says is missing.
        if matches!(source, Some(None)) {
            gap(SchemaGapKind::Unavailable, table);
        }
        let source = source.flatten().unwrap_or_default();
        if !source.options.is_empty() {
            gap(SchemaGapKind::StorageOption, table);
        }
        for (kind, name, _) in &objects {
            if kind == "trigger" {
                gap(SchemaGapKind::Trigger, name);
            }
        }

        // `table_xinfo` rather than `table_info`, which hides computed columns.
        let pragma_query = format!("PRAGMA table_xinfo({})", table_ident);
        let column_rows: Vec<(i64, String, String, i64, Option<String>, i64, i64)> =
            sqlx::query_as(sqlx::AssertSqlSafe(pragma_query.as_str()))
                .fetch_all(pool)
                .await
                .map_err(failed)?;

        let mut key: Vec<(i64, String)> = Vec::new();
        let mut columns: Vec<TableColumn> = Vec::new();
        for (_cid, name, data_type, notnull, dflt_value, pk, hidden) in column_rows {
            if hidden == 1 {
                continue;
            }
            if pk > 0 {
                key.push((pk, name.clone()));
            }
            let parsed = source
                .columns
                .iter()
                .find(|column| column.name.eq_ignore_ascii_case(&name));
            let collation = parsed
                .and_then(|column| column.collation.clone())
                .filter(|collation| !collation.eq_ignore_ascii_case("binary"));
            let identity = parsed
                .is_some_and(|column| column.autoincrement)
                .then(|| "AUTOINCREMENT".to_string());
            let generated = parsed.and_then(|column| column.generated.clone());
            if hidden > 1 && generated.is_none() {
                gap(SchemaGapKind::Unavailable, &name);
            }
            // The type of a computed column carries the words of its clause.
            let data_type = match generated.is_some() {
                true => data_type
                    .strip_suffix("GENERATED ALWAYS")
                    .map_or(data_type.as_str(), str::trim_end)
                    .to_string(),
                false => data_type,
            };
            columns.push(TableColumn {
                name,
                data_type,
                nullable: notnull == 0,
                default_value: dflt_value,
                is_primary_key: pk > 0,
                generated,
                collation,
                identity,
                ..Default::default()
            });
        }
        key.sort();
        let pk_columns: Vec<String> = key.into_iter().map(|(_, name)| name).collect();

        if pk_columns.len() == 1 {
            if let Some(col) = columns
                .iter_mut()
                .find(|c| c.is_primary_key && c.data_type.eq_ignore_ascii_case("integer"))
            {
                col.is_auto_increment = true;
            }
        }

        let fk_query = format!("PRAGMA foreign_key_list({})", table_ident);
        // The target column is NULL when the key was declared without one.
        let mut fk_rows: Vec<(
            i64,
            i64,
            String,
            String,
            Option<String>,
            String,
            String,
            String,
        )> = sqlx::query_as(sqlx::AssertSqlSafe(fk_query.as_str()))
            .fetch_all(pool)
            .await
            .map_err(failed)?;
        // Keys are listed from the last declared to the first.
        fk_rows.sort_by_key(|row| (std::cmp::Reverse(row.0), row.1));
        let key_count = fk_rows.iter().filter(|row| row.1 == 0).count();
        let named = source.foreign_keys.len() == key_count;

        let mut foreign_keys: Vec<ForeignKey> = Vec::new();
        let mut declared = source.foreign_keys.iter();
        let mut clause = None;
        for (_, seq, ref_table, from_col, to_col, on_update, on_delete, _match) in fk_rows {
            if seq == 0 {
                clause = declared.next().filter(|_| named);
                if clause.is_some_and(|clause| clause.deferrable) {
                    gap(SchemaGapKind::ConstraintOption, &from_col);
                }
            }
            let referenced_column = match to_col {
                Some(column) => column,
                None => Self::primary_key_column(pool, &ref_table, seq + 1)
                    .await
                    .map_err(failed)?
                    .unwrap_or_default(),
            };
            let action = |action: String| (action != "NO ACTION").then_some(action);
            foreign_keys.push(ForeignKey {
                column: from_col,
                referenced_table: ref_table,
                referenced_column,
                constraint_name: clause.and_then(|clause| clause.name.clone()),
                position: seq as u32,
                on_delete: action(on_delete),
                on_update: action(on_update),
                ..Default::default()
            });
        }

        let index_query = format!("PRAGMA index_list({})", table_ident);
        let index_list: Vec<(i64, String, i64, String, i64)> =
            sqlx::query_as(sqlx::AssertSqlSafe(index_query.as_str()))
                .fetch_all(pool)
                .await
                .map_err(failed)?;

        let mut indexes: Vec<TableIndex> = Vec::new();
        for (_seq, name, is_unique, origin, partial) in index_list {
            let index_info_query = format!("PRAGMA index_xinfo({})", Self::quote_ident(&name));
            let mut index_cols: Vec<(i64, i64, Option<String>, i64, String, i64)> =
                sqlx::query_as(sqlx::AssertSqlSafe(index_info_query.as_str()))
                    .fetch_all(pool)
                    .await
                    .map_err(failed)?;
            index_cols.retain(|row| row.5 == 1);

            let sql = objects
                .iter()
                .find(|(kind, object, _)| kind == "index" && *object == name)
                .and_then(|(_, _, sql)| sql.clone());
            let is_plain = index_cols.iter().all(|(_, _, column, desc, collation, _)| {
                column.is_some() && *desc == 0 && collation.eq_ignore_ascii_case("binary")
            });
            let written: Vec<String> = sql
                .as_deref()
                .map(create_table_sql::index_items)
                .unwrap_or_default()
                .into_iter()
                .map(create_table_sql::IndexItem::into_text)
                .collect();
            indexes.push(TableIndex {
                columns: index_cols
                    .into_iter()
                    .enumerate()
                    .filter_map(|(rank, (_, _, column, ..))| {
                        column.or_else(|| written.get(rank).cloned())
                    })
                    .collect(),
                is_unique: is_unique != 0,
                is_primary: origin == "pk",
                is_constraint: origin == "u",
                predicate: sql
                    .as_deref()
                    .filter(|_| partial != 0)
                    .and_then(create_table_sql::index_predicate),
                definition: sql.filter(|_| !is_plain),
                name,
                ..Default::default()
            });
        }

        let count_query = format!("SELECT COUNT(*) FROM {}", table_ident);
        let row_count: Option<(i64,)> = sqlx::query_as(sqlx::AssertSqlSafe(count_query.as_str()))
            .fetch_optional(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let row_count_estimate = row_count.map(|(c,)| c as u64);

        Ok(TableSchema {
            columns,
            primary_key: if pk_columns.is_empty() {
                None
            } else {
                Some(pk_columns)
            },
            foreign_keys,
            row_count_estimate,
            indexes,
            checks: source.checks,
            gaps: Some(gaps),
            ..Default::default()
        })
    }

    async fn preview_table(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        table: &str,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        let query = format!("SELECT * FROM {} LIMIT {}", Self::quote_ident(table), limit);
        self.execute(session, &query, QueryId::new()).await
    }

    fn supports_safe_row_capture(&self) -> bool {
        true
    }

    async fn query_table(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        table: &str,
        options: TableQueryOptions,
    ) -> EngineResult<PaginatedQueryResult> {
        let sqlite_session = self.get_session(session).await?;
        let start = Instant::now();

        let table_ident = Self::quote_ident(table);

        let page = options.effective_page();
        let page_size = options.effective_page_size();
        let fetch_size = options.fetch_size();
        let offset = options.offset();

        let mut where_clauses: Vec<String> = Vec::new();
        let mut bind_values: Vec<Value> = Vec::new();
        let binary = if bytes::may_filter(&options.filters) {
            Self::binary_columns(&sqlite_session, table).await?
        } else {
            HashMap::new()
        };

        if let Some(filters) = &options.filters {
            for filter in filters {
                let col_ident = Self::quote_ident(&filter.column);

                let clause = match filter.operator {
                    FilterOperator::Eq => {
                        // As shown, or as typed.
                        let shown = Self::key_condition(
                            &filter.column,
                            &filter.value,
                            &binary,
                            &mut bind_values,
                        );
                        bind_values.push(filter.value.clone());
                        format!("({shown} OR {col_ident} = ?)")
                    }
                    FilterOperator::Neq => {
                        bind_values.push(filter.value.clone());
                        format!("{} != ?", col_ident)
                    }
                    FilterOperator::Gt => {
                        bind_values.push(filter.value.clone());
                        format!("{} > ?", col_ident)
                    }
                    FilterOperator::Gte => {
                        bind_values.push(filter.value.clone());
                        format!("{} >= ?", col_ident)
                    }
                    FilterOperator::Lt => {
                        bind_values.push(filter.value.clone());
                        format!("{} < ?", col_ident)
                    }
                    FilterOperator::Lte => {
                        bind_values.push(filter.value.clone());
                        format!("{} <= ?", col_ident)
                    }
                    FilterOperator::Like => {
                        // CAST to TEXT so substring search works on every column
                        // type (numbers, booleans…), not just text columns.
                        bind_values.push(filter.value.clone());
                        format!("CAST({} AS TEXT) LIKE ?", col_ident)
                    }
                    FilterOperator::IsNull => format!("{} IS NULL", col_ident),
                    FilterOperator::IsNotNull => format!("{} IS NOT NULL", col_ident),
                    FilterOperator::Regex => {
                        // SQLite REGEXP delegates to a user-defined function; if it's not loaded the
                        // engine surfaces a clear error rather than silently falling back to LIKE.
                        let raw = filter.value.as_text().ok_or_else(|| {
                            EngineError::syntax_error(
                                "regex operator requires a string value in 'value'",
                            )
                        })?;
                        let flags = filter.options.sanitized_regex_flags();
                        let pattern = if flags.contains('i') {
                            Value::Text(format!("(?i){}", raw))
                        } else {
                            Value::Text(raw.to_string())
                        };
                        bind_values.push(pattern);
                        format!("{} REGEXP ?", col_ident)
                    }
                    FilterOperator::Text => {
                        // SQLite has no column-level FTS operator (FTS5 lives in virtual tables) —
                        // fall back to a substring LIKE so the filter still does something useful.
                        let term = filter.value.as_text().ok_or_else(|| {
                            EngineError::syntax_error(
                                "text operator requires a string value in 'value'",
                            )
                        })?;
                        bind_values.push(Value::Text(format!("%{}%", term)));
                        format!("{} LIKE ?", col_ident)
                    }
                };
                where_clauses.push(clause);
            }
        }

        if let Some(search_term) = options.effective_search() {
            if let Some(scope) = options.effective_search_columns() {
                // Caller-supplied scope: no PRAGMA round-trip. The cast covers
                // every non-blob type; anchored mode drops it so an index on the
                // column stays reachable.
                let anchored = options.effective_search_mode() == SearchMode::StartsWith;
                let mut search_clauses: Vec<String> = Vec::new();
                for col_name in scope {
                    bind_values.push(Value::Text(options.search_pattern(search_term)));
                    let col_ident = Self::quote_ident(col_name);
                    search_clauses.push(if anchored {
                        format!("{} LIKE ?", col_ident)
                    } else {
                        format!("CAST({} AS TEXT) LIKE ?", col_ident)
                    });
                }
                if !search_clauses.is_empty() {
                    where_clauses.push(format!("({})", search_clauses.join(" OR ")));
                }
            } else {
                let pragma_query = format!("PRAGMA table_info({})", table_ident);
                let columns_rows: Vec<(i64, String, String, i64, Option<String>, i64)> =
                    sqlx::query_as(sqlx::AssertSqlSafe(pragma_query.as_str()))
                        .fetch_all(&sqlite_session.pool)
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;

                let mut search_clauses: Vec<String> = Vec::new();
                for (_, col_name, data_type, _, _, _) in &columns_rows {
                    let upper = data_type.to_uppercase();
                    if upper.contains("BLOB") {
                        continue;
                    }

                    let col_ident = Self::quote_ident(col_name);
                    bind_values.push(Value::Text(format!("%{}%", search_term)));

                    // CAST(col AS TEXT) works for every non-blob SQLite type, so use it as a fallback.
                    let is_text = upper.contains("TEXT")
                        || upper.contains("CHAR")
                        || upper.contains("VARCHAR")
                        || upper.contains("CLOB");
                    if is_text {
                        search_clauses.push(format!("{} LIKE ?", col_ident));
                    } else {
                        search_clauses.push(format!("CAST({} AS TEXT) LIKE ?", col_ident));
                    }
                }

                if !search_clauses.is_empty() {
                    where_clauses.push(format!("({})", search_clauses.join(" OR ")));
                }
            }
        }

        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_clauses.join(" AND "))
        };

        let order_sql = if let Some(sort_col) = &options.sort_column {
            let sort_ident = Self::quote_ident(sort_col);
            let direction = match options.sort_direction.unwrap_or_default() {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            format!(" ORDER BY {} {}", sort_ident, direction)
        } else {
            String::new()
        };

        // Cursor binds stay out of `bind_values`: the count must keep counting
        // the filtered set, not what is left after the boundary.
        let keyset = KeysetPlan::new(
            options.sort_column.as_deref(),
            matches!(options.sort_direction, Some(SortDirection::Desc)),
            options.effective_keyset_columns(),
        );
        let mut cursor_values: Vec<Value> = Vec::new();
        let mut cursor_sql = String::new();
        if let (Some(plan), Some(encoded)) = (keyset.as_ref(), options.cursor.as_deref()) {
            let boundary = plan.decode(encoded)?.values;
            cursor_sql = plan.predicate(
                &boundary,
                |col| Self::quote_ident(col),
                |index| {
                    cursor_values.push(boundary[index].clone());
                    "?".to_string()
                },
            );
        }

        let total_rows = if options.wants_exact_total() {
            let count_sql = format!("SELECT COUNT(*) AS cnt FROM {}{}", table_ident, where_sql);
            let mut count_query = sqlx::query(sqlx::AssertSqlSafe(count_sql.as_str()));
            for val in &bind_values {
                count_query = Self::bind_param(count_query, val);
            }

            let count_row: SqliteRow = {
                let mut tx_guard = sqlite_session.transaction_conn.lock().await;
                if let Some(ref mut conn) = *tx_guard {
                    count_query.fetch_one(&mut **conn).await
                } else {
                    count_query.fetch_one(&sqlite_session.pool).await
                }
            }
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let total_rows: i64 = count_row
                .try_get("cnt")
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            Some(total_rows.max(0) as u64)
        } else {
            None
        };

        // Execute data query with pagination
        let data_sql = if let Some(plan) = keyset.as_ref() {
            let data_where = match (where_sql.is_empty(), cursor_sql.is_empty()) {
                (_, true) => where_sql.clone(),
                (true, false) => format!(" WHERE {}", cursor_sql),
                (false, false) => format!("{} AND {}", where_sql, cursor_sql),
            };
            format!(
                "SELECT * FROM {} {} ORDER BY {} LIMIT {} OFFSET {}",
                table_ident,
                data_where,
                plan.order_by(|col| Self::quote_ident(col)),
                fetch_size,
                options.rows_to_skip()
            )
        } else {
            format!(
                "SELECT * FROM {}{}{} LIMIT {} OFFSET {}",
                table_ident, where_sql, order_sql, fetch_size, offset
            )
        };

        let mut data_query = sqlx::query(sqlx::AssertSqlSafe(data_sql.as_str()));
        for val in &bind_values {
            data_query = Self::bind_param(data_query, val);
        }
        for val in &cursor_values {
            data_query = Self::bind_param(data_query, val);
        }

        let sqlite_rows: Vec<SqliteRow> = {
            let mut tx_guard = sqlite_session.transaction_conn.lock().await;
            if let Some(ref mut conn) = *tx_guard {
                data_query.fetch_all(&mut **conn).await
            } else {
                data_query.fetch_all(&sqlite_session.pool).await
            }
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        let result = if sqlite_rows.is_empty() {
            // No rows means no driver column metadata — fetch it from PRAGMA instead.
            let pragma_col_sql = format!("PRAGMA table_info({})", table_ident);
            let pragma_rows: Vec<(i64, String, String, i64, Option<String>, i64)> =
                sqlx::query_as(sqlx::AssertSqlSafe(pragma_col_sql.as_str()))
                    .fetch_all(&sqlite_session.pool)
                    .await
                    .unwrap_or_default();

            let columns: Vec<ColumnInfo> = pragma_rows
                .iter()
                .map(|(_, name, data_type, notnull, _, _)| ColumnInfo {
                    name: name.as_str().into(),
                    data_type: data_type.as_str().into(),
                    nullable: *notnull == 0,
                    masked: false,
                })
                .collect();

            QueryResult {
                columns,
                rows: Vec::new(),
                affected_rows: None,
                execution_time_ms,
            }
        } else {
            let columns = Self::get_column_info(&sqlite_rows[0]);
            let decoders = build_decoders(sqlite_rows[0].columns());
            let rows: Vec<QRow> = sqlite_rows
                .iter()
                .map(|r| convert_row_with_decoders(r, &decoders))
                .collect();
            QueryResult {
                columns,
                rows,
                affected_rows: None,
                execution_time_ms,
            }
        };

        let mut paginated =
            PaginatedQueryResult::from_optional_total(result, total_rows, page, page_size);

        if let Some(plan) = keyset.as_ref().filter(|_| options.keyset_applies()) {
            // Minted after truncation: the over-fetched row would otherwise
            // become the boundary and skip one row per page.
            let next_cursor = paginated
                .has_more
                .then(|| {
                    let last = paginated.result.rows.last()?;
                    let columns: Vec<String> = paginated
                        .result
                        .columns
                        .iter()
                        .map(|col| col.name.to_string())
                        .collect();
                    plan.mint(&columns, &last.values)
                })
                .flatten();
            paginated = paginated.with_keyset(next_cursor);
        }

        Ok(paginated)
    }

    async fn peek_foreign_key(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        foreign_key: &ForeignKey,
        value: &Value,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        let sqlite_session = self.get_session(session).await?;
        let limit = limit.max(1).min(50);

        let table_ref = Self::quote_ident(&foreign_key.referenced_table);
        let binary = Self::binary_columns(&sqlite_session, &foreign_key.referenced_table).await?;
        let mut bound = Vec::new();
        let sql = format!(
            "SELECT * FROM {} WHERE {} LIMIT {}",
            table_ref,
            Self::key_condition(&foreign_key.referenced_column, value, &binary, &mut bound),
            limit
        );

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        for value in &bound {
            query = Self::bind_param(query, value);
        }

        let start = Instant::now();
        let mut tx_guard = sqlite_session.transaction_conn.lock().await;
        let sqlite_rows: Vec<SqliteRow> = if let Some(ref mut conn) = *tx_guard {
            query.fetch_all(&mut **conn).await
        } else {
            query.fetch_all(&sqlite_session.pool).await
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        if sqlite_rows.is_empty() {
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: None,
                execution_time_ms,
            });
        }

        let columns = Self::get_column_info(&sqlite_rows[0]);
        let decoders = build_decoders(sqlite_rows[0].columns());
        let rows: Vec<QRow> = sqlite_rows
            .iter()
            .map(|r| convert_row_with_decoders(r, &decoders))
            .collect();

        Ok(QueryResult {
            columns,
            rows,
            affected_rows: None,
            execution_time_ms,
        })
    }

    async fn cancel(&self, _session: SessionId, _query_id: Option<QueryId>) -> EngineResult<()> {
        // Cancellation requires `sqlite3_interrupt` on the same connection running the query —
        // the pool architecture can't reach the busy connection from another thread.
        Err(EngineError::not_supported(
            "SQLite does not support query cancellation",
        ))
    }

    fn pagination_capability(&self) -> PaginationCapability {
        PaginationCapability {
            keyset: true,
            requires_unique_key: true,
            supports_backward: false,
            snapshot: SnapshotSupport::Transaction,
            max_offset_window: None,
        }
    }

    fn cancel_support(&self) -> CancelSupport {
        CancelSupport::None
    }

    async fn begin_transaction(&self, session: SessionId) -> EngineResult<()> {
        self.begin(session, "BEGIN", true).await
    }

    async fn begin_without_foreign_keys(&self, session: SessionId) -> EngineResult<()> {
        self.begin(session, "BEGIN", false).await
    }

    async fn begin_transaction_with(
        &self,
        session: SessionId,
        statement: &str,
    ) -> EngineResult<()> {
        self.begin(session, statement, true).await
    }

    async fn pin_connection(
        &self,
        session: SessionId,
        _namespace: Option<&Namespace>,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        let sqlite_session = self.get_session(session).await?;
        if sqlite_session.transaction_conn.lock().await.is_some() {
            return Ok(false);
        }
        let mut conn = sqlite_session.acquire().await?;
        // What the script leaves behind must not reach the other queries. A
        // database in memory only lasts as long as its connection.
        if !Self::is_in_memory(&sqlite_session.db_path) {
            conn.close_on_drop();
        }
        sqlite_session.pinned.insert(query_id, conn);
        Ok(true)
    }

    async fn release_connection(
        &self,
        session: SessionId,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        let sqlite_session = self.get_session(session).await?;
        match sqlite_session.pinned.remove(query_id).await {
            Some(mut conn) => Ok(Self::roll_back(&mut conn).await),
            None => Ok(false),
        }
    }

    async fn set_read_only(&self, session: SessionId, read_only: bool) {
        if let Ok(sqlite_session) = self.get_session(session).await {
            sqlite_session.read_only.store(read_only, Ordering::Release);
        }
    }

    async fn has_open_transaction(&self, session: SessionId) -> Option<bool> {
        let sqlite_session = self.get_session(session).await.ok()?;
        Some(is_open(&sqlite_session.transaction_conn).await)
    }

    async fn commit(&self, session: SessionId) -> EngineResult<()> {
        let sqlite_session = self.get_session(session).await?;
        let mut tx = sqlite_session.transaction_conn.lock().await;

        let mut conn = tx
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to commit"))?;

        if let Err(e) = sqlx::query("COMMIT").execute(&mut *conn).await {
            // The connection goes back to the pool: not with an open transaction.
            Self::roll_back(&mut conn).await;
            Self::enforce_foreign_keys(conn).await;
            return Err(EngineError::execution_error(format!(
                "Failed to commit transaction: {e}"
            )));
        }
        Self::enforce_foreign_keys(conn).await;

        Ok(())
    }

    async fn rollback(&self, session: SessionId) -> EngineResult<()> {
        let sqlite_session = self.get_session(session).await?;
        let mut tx = sqlite_session.transaction_conn.lock().await;

        let mut conn = tx
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to rollback"))?;

        Self::roll_back(&mut conn).await;
        Self::enforce_foreign_keys(conn).await;

        Ok(())
    }

    fn supports_transactions(&self) -> bool {
        true
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_explain(&self) -> bool {
        true
    }

    async fn insert_row(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        table: &str,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        self.insert_row_impl(session, table, data, &[])
            .await
            .map(|outcome| outcome.result)
    }

    async fn insert_row_returning(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        table: &str,
        data: &RowData,
        returning_columns: &[String],
    ) -> EngineResult<RowInsertResult> {
        self.insert_row_impl(session, table, data, returning_columns)
            .await
    }

    async fn update_row(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        let sqlite_session = self.get_session(session).await?;

        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for update operations".to_string(),
            ));
        }

        if data.columns.is_empty() {
            return Ok(QueryResult::with_affected_rows(0, 0.0));
        }

        let data = &*Self::restore_bytes(&sqlite_session, table, data).await?;
        let table_name = Self::quote_ident(table);

        let mut data_keys: Vec<&String> = data.columns.keys().collect();
        data_keys.sort();

        let mut pk_keys: Vec<&String> = primary_key.columns.keys().collect();
        pk_keys.sort();

        let set_clauses: Vec<String> = data_keys
            .iter()
            .map(|k| format!("{}=?", Self::quote_ident(k)))
            .collect();

        let binary = Self::binary_columns(&sqlite_session, table).await?;
        let mut key = Vec::new();
        let where_clauses: Vec<String> = pk_keys
            .iter()
            .map(|k| Self::key_condition(k, &primary_key.columns[*k], &binary, &mut key))
            .collect();

        let sql = format!(
            "UPDATE {} SET {} WHERE {}",
            table_name,
            set_clauses.join(", "),
            where_clauses.join(" AND ")
        );

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));

        // Bind data values
        for k in &data_keys {
            let val = data.columns.get(*k).unwrap();
            query = Self::bind_param(query, val);
        }

        // Bind PK values
        for val in &key {
            query = Self::bind_param(query, val);
        }

        let start = Instant::now();
        let mut tx_guard = sqlite_session.transaction_conn.lock().await;
        let result = if let Some(ref mut conn) = *tx_guard {
            query.execute(&mut **conn).await
        } else {
            query.execute(&sqlite_session.pool).await
        };

        let result = result.map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(QueryResult::with_affected_rows(
            result.rows_affected(),
            start.elapsed().as_micros() as f64 / 1000.0,
        ))
    }

    async fn delete_row(
        &self,
        session: SessionId,
        _namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
    ) -> EngineResult<QueryResult> {
        let sqlite_session = self.get_session(session).await?;

        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for delete operations".to_string(),
            ));
        }

        let table_name = Self::quote_ident(table);

        let mut pk_keys: Vec<&String> = primary_key.columns.keys().collect();
        pk_keys.sort();

        let binary = Self::binary_columns(&sqlite_session, table).await?;
        let mut key = Vec::new();
        let where_clauses: Vec<String> = pk_keys
            .iter()
            .map(|k| Self::key_condition(k, &primary_key.columns[*k], &binary, &mut key))
            .collect();

        let sql = format!(
            "DELETE FROM {} WHERE {}",
            table_name,
            where_clauses.join(" AND ")
        );

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        for val in &key {
            query = Self::bind_param(query, val);
        }

        let start = Instant::now();
        let mut tx_guard = sqlite_session.transaction_conn.lock().await;
        let result = if let Some(ref mut conn) = *tx_guard {
            query.execute(&mut **conn).await
        } else {
            query.execute(&sqlite_session.pool).await
        };

        let result = result.map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(QueryResult::with_affected_rows(
            result.rows_affected(),
            start.elapsed().as_micros() as f64 / 1000.0,
        ))
    }

    fn supports_mutations(&self) -> bool {
        true
    }

    fn supports_maintenance(&self) -> bool {
        true
    }

    async fn list_maintenance_operations(
        &self,
        _session: SessionId,
        _namespace: &Namespace,
        _table: &str,
    ) -> EngineResult<Vec<MaintenanceOperationInfo>> {
        Ok(vec![
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Vacuum,
                is_heavy: true,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Analyze,
                is_heavy: false,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Reindex,
                is_heavy: false,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::IntegrityCheck,
                is_heavy: false,
                has_options: false,
            },
        ])
    }

    async fn run_maintenance(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        request: &MaintenanceRequest,
    ) -> EngineResult<MaintenanceResult> {
        let sqlite_session = self.get_session(session).await?;
        let _ = namespace; // SQLite has a single namespace.

        let sql = match request.operation {
            // SQLite VACUUM operates on the entire database; the table argument is ignored.
            MaintenanceOperationType::Vacuum => "VACUUM".to_string(),
            MaintenanceOperationType::Analyze => {
                format!("ANALYZE {}", Self::quote_ident(table))
            }
            MaintenanceOperationType::Reindex => {
                format!("REINDEX {}", Self::quote_ident(table))
            }
            MaintenanceOperationType::IntegrityCheck => {
                format!("PRAGMA integrity_check('{}')", table.replace('\'', "''"))
            }
            _ => {
                return Err(EngineError::not_supported(
                    "Operation not supported for SQLite",
                ));
            }
        };

        let start = Instant::now();

        if request.operation == MaintenanceOperationType::IntegrityCheck {
            // PRAGMA integrity_check yields a single text column per row ("ok" on success).
            let rows: Vec<SqliteRow> = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .fetch_all(&sqlite_session.pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

            let messages: Vec<MaintenanceMessage> = rows
                .iter()
                .map(|row| {
                    let text: String = row.try_get(0).unwrap_or_default();
                    let level = if text == "ok" {
                        MaintenanceMessageLevel::Status
                    } else {
                        MaintenanceMessageLevel::Warning
                    };
                    MaintenanceMessage { level, text }
                })
                .collect();

            let success = messages
                .iter()
                .all(|m| m.level == MaintenanceMessageLevel::Status);

            Ok(MaintenanceResult {
                executed_command: sql,
                messages,
                execution_time_ms,
                success,
            })
        } else {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .execute(&sqlite_session.pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

            Ok(MaintenanceResult {
                executed_command: sql,
                messages: vec![MaintenanceMessage {
                    level: MaintenanceMessageLevel::Info,
                    text: "Operation completed successfully".into(),
                }],
                execution_time_ms,
                success: true,
            })
        }
    }

    fn supports_truncate_all(&self) -> bool {
        true
    }

    async fn truncate_all(
        &self,
        session: SessionId,
        namespace: &Namespace,
    ) -> EngineResult<TruncateAllResult> {
        let _ = namespace;
        let sqlite_session = self.get_session(session).await?;

        let tables: Vec<String> = sqlx::query_scalar::<_, String>(
            "SELECT name FROM sqlite_master \
             WHERE type = 'table' AND substr(name, 1, 7) != 'sqlite_' \
             ORDER BY name",
        )
        .fetch_all(&sqlite_session.pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        if tables.is_empty() {
            return Ok(TruncateAllResult {
                executed_command: String::new(),
                truncated_tables: Vec::new(),
                messages: vec![MaintenanceMessage {
                    level: MaintenanceMessageLevel::Info,
                    text: "No tables to truncate".into(),
                }],
                execution_time_ms: 0.0,
                success: true,
            });
        }

        // PRAGMA foreign_keys is connection-scoped and ignored inside a
        // transaction, so disable it on a dedicated connection before deleting.
        let mut conn = sqlite_session
            .pool
            .acquire()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *conn)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let start = Instant::now();
        let mut executed = Vec::with_capacity(tables.len());
        for table in &tables {
            let stmt = format!("DELETE FROM {}", Self::quote_ident(table));
            if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(stmt.as_str()))
                .execute(&mut *conn)
                .await
            {
                let _ = sqlx::query("PRAGMA foreign_keys = ON")
                    .execute(&mut *conn)
                    .await;
                return Err(EngineError::execution_error(e.to_string()));
            }
            executed.push(stmt);
        }

        // Reset AUTOINCREMENT counters; best-effort (the table only exists when
        // an AUTOINCREMENT column has been used).
        let _ = sqlx::query("DELETE FROM sqlite_sequence")
            .execute(&mut *conn)
            .await;

        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *conn)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
        let count = tables.len();

        Ok(TruncateAllResult {
            executed_command: executed.join(";\n"),
            truncated_tables: tables,
            messages: vec![MaintenanceMessage {
                level: MaintenanceMessageLevel::Info,
                text: format!("Truncated {count} table(s)"),
            }],
            execution_time_ms,
            success: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn config(path: impl AsRef<Path>, read_only: bool) -> ConnectionConfig {
        serde_json::from_value(serde_json::json!({
            "driver": "sqlite", "host": path.as_ref(), "port": 0, "username": "", "password": "",
            "database": null, "ssl": false, "environment": "development", "read_only": read_only,
        }))
        .unwrap()
    }

    async fn memory() -> (SqliteDriver, SessionId, Namespace) {
        let driver = SqliteDriver::new();
        let session = driver.connect(&config(":memory:", false)).await.unwrap();
        (driver, session, Namespace::new("main"))
    }

    #[tokio::test]
    async fn a_script_leaves_a_database_in_memory_as_it_is() {
        for name in [":memory:", "sqlite::memory:", " :memory: "] {
            let driver = SqliteDriver::new();
            let session = driver.connect(&config(name, false)).await.unwrap();
            let run = async |sql: &str| driver.execute(session, sql, QueryId::new()).await;
            run("CREATE TABLE t (id INT)").await.unwrap();
            let script = QueryId::new();
            assert!(driver.pin_connection(session, None, script).await.unwrap());
            driver.release_connection(session, script).await.unwrap();
            run("SELECT * FROM t").await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_file_is_opened_by_its_name_and_left_as_it_is() {
        let folder = tempdir().unwrap();
        let driver = SqliteDriver::new();
        let absent = folder.path().join("a%20b#c.db");
        driver
            .test_connection(&config(&absent, false))
            .await
            .unwrap();
        assert!(!absent.exists());
        assert!(
            driver
                .test_connection(&config(&absent, true))
                .await
                .is_err()
        );
        let lost = folder.path().join("absent").join("a.db");
        assert!(driver.test_connection(&config(lost, false)).await.is_err());
        assert!(driver.connect(&config(&absent, true)).await.is_err());

        let created = SqliteConnectOptions::new()
            .filename(&absent)
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(created).await.unwrap();
        sqlx::query("CREATE TABLE t (id INT)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let plain = folder.path().join("plain.db");
        std::fs::copy(&absent, &plain).unwrap();
        #[cfg(unix)]
        driver
            .test_connection(&config(format!("file:{}", plain.display()), false))
            .await
            .unwrap();

        let journal = |bytes: Vec<u8>| bytes[18..20].to_vec();
        let before = journal(std::fs::read(&absent).unwrap());
        for read_only in [true, false] {
            driver
                .test_connection(&config(&absent, read_only))
                .await
                .unwrap();
        }
        let session = driver.connect(&config(&absent, true)).await.unwrap();
        let listed = driver
            .execute(session, "SELECT name FROM sqlite_master", QueryId::new())
            .await
            .unwrap();
        assert_eq!(listed.rows.len(), 1);
        driver.disconnect(session).await.unwrap();
        assert_eq!(journal(std::fs::read(&absent).unwrap()), before);

        let session = driver.connect(&config(&absent, false)).await.unwrap();
        driver.disconnect(session).await.unwrap();
        assert_ne!(journal(std::fs::read(&absent).unwrap()), before);
    }

    #[tokio::test]
    async fn a_value_is_shown_whatever_its_column_declares() {
        let (driver, session, namespace) = memory().await;
        for sql in [
            "CREATE TABLE sqlitedata (flag BOOLEAN, txt TEXT)",
            "INSERT INTO sqlitedata VALUES (1, 'a'), (2, CAST(x'ff41' AS TEXT)), (NULL, NULL)",
        ] {
            driver.execute(session, sql, QueryId::new()).await.unwrap();
        }
        let read = driver
            .execute(session, "SELECT * FROM sqlitedata", QueryId::new())
            .await
            .unwrap();
        let rows: Vec<_> = read.rows.into_iter().map(|row| row.values).collect();
        assert_eq!(
            rows,
            [
                [Value::Bool(true), Value::Text("a".into())],
                [Value::Int(2), Value::Bytes(vec![0xff, 0x41])],
                [Value::Null, Value::Null],
            ]
        );
        let listed = driver
            .list_collections(session, &namespace, CollectionListOptions::default())
            .await
            .unwrap();
        assert_eq!(listed.collections[0].name, "sqlitedata");
    }

    #[tokio::test]
    async fn a_trigger_is_described_by_its_header() {
        let (driver, session, namespace) = memory().await;
        for sql in [
            "CREATE TABLE t (id INT)",
            "CREATE TABLE log (what TEXT)",
            "CREATE TRIGGER del /* INSERT */ AFTER DELETE ON t \
             BEGIN INSERT INTO log VALUES ('gone'); UPDATE log SET what = 'x'; END",
            "CREATE TRIGGER IF NOT EXISTS main.\"an \"\"after\"\" insert\" UPDATE OF id ON t \
             BEGIN DELETE FROM log; END",
        ] {
            driver.execute(session, sql, QueryId::new()).await.unwrap();
        }
        let triggers = driver
            .list_triggers(session, &namespace, TriggerListOptions::default())
            .await
            .unwrap()
            .triggers;
        assert_eq!(triggers[0].timing, TriggerTiming::Before);
        assert_eq!(triggers[0].events, [TriggerEvent::Update]);
        assert_eq!(triggers[1].timing, TriggerTiming::After);
        assert_eq!(triggers[1].events, [TriggerEvent::Delete]);

        let source = driver
            .get_trigger_definition(session, &namespace, "del")
            .await
            .unwrap();
        assert_eq!(source.table_name, "t");
        assert!(source.definition.starts_with("CREATE TRIGGER del"));
        assert!(
            driver
                .get_trigger_definition(session, &namespace, "absent")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn the_number_of_collections_includes_the_views() {
        let (driver, session, namespace) = memory().await;
        for sql in [
            "CREATE TABLE t (id INT)",
            "CREATE VIEW v AS SELECT id FROM t",
        ] {
            driver.execute(session, sql, QueryId::new()).await.unwrap();
        }
        let listed = driver
            .list_collections(session, &namespace, CollectionListOptions::default())
            .await
            .unwrap();
        assert_eq!(listed.total_count as usize, listed.collections.len());
    }

    #[tokio::test]
    async fn describe_reads_what_the_table_declares() {
        let (driver, session, namespace) = memory().await;
        for sql in [
            "CREATE TABLE parent (a INT, b TEXT, PRIMARY KEY (b, a))",
            "CREATE TABLE t (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pa INT, pb TEXT COLLATE NOCASE,
                price REAL DEFAULT 1.5 CONSTRAINT positive CHECK (price > 0),
                code TEXT NOT NULL UNIQUE,
                total REAL GENERATED ALWAYS AS (price * 2) STORED,
                short TEXT AS (substr(code, 1, 3)),
                owner INT REFERENCES solo,
                CONSTRAINT fk_parent FOREIGN KEY (pb, pa) REFERENCES parent
                    ON DELETE CASCADE ON UPDATE SET NULL DEFERRABLE INITIALLY DEFERRED,
                CHECK (pa <> 3 OR pb IS NULL)
            )",
            "CREATE TABLE solo (id INTEGER PRIMARY KEY)",
            "CREATE INDEX plain ON t (pa, code)",
            "CREATE INDEX part ON t (pa) WHERE pa > 5",
            "CREATE INDEX expr ON t (lower(code), price DESC)",
            "CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END",
        ] {
            driver.execute(session, sql, QueryId::new()).await.unwrap();
        }

        let schema = driver
            .describe_table(session, &namespace, "t")
            .await
            .unwrap();
        let column = |name: &str| schema.columns.iter().find(|c| c.name == name).unwrap();
        assert_eq!(schema.columns.len(), 8);
        let total = column("total").generated.as_ref().unwrap();
        assert_eq!(
            (total.expression.as_str(), total.stored),
            ("price * 2", true)
        );
        assert!(!column("short").generated.as_ref().unwrap().stored);
        assert_eq!(column("total").data_type, "REAL");

        let keys: Vec<_> = schema
            .foreign_keys
            .iter()
            .map(|key| {
                (
                    key.position,
                    key.column.as_str(),
                    key.referenced_column.as_str(),
                    key.constraint_name.as_deref(),
                    key.on_delete.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            keys,
            [
                (0, "owner", "id", None, None),
                (0, "pb", "b", Some("fk_parent"), Some("CASCADE")),
                (1, "pa", "a", Some("fk_parent"), Some("CASCADE")),
            ]
        );
        assert_eq!(
            schema.foreign_keys[1].on_update.as_deref(),
            Some("SET NULL")
        );

        let checks: Vec<_> = schema
            .checks
            .iter()
            .map(|check| (check.name.as_deref(), check.expression.as_str()))
            .collect();
        assert_eq!(
            checks,
            [
                (Some("positive"), "price > 0"),
                (None, "pa <> 3 OR pb IS NULL")
            ]
        );

        let index = |name: &str| schema.indexes.iter().find(|i| i.name == name).unwrap();
        assert_eq!(index("plain").definition, None);
        assert_eq!(index("part").predicate.as_deref(), Some("pa > 5"));
        assert_eq!(index("expr").columns, ["lower(code)", "price"]);
        assert!(index("expr").definition.is_some());
        let unique = index("sqlite_autoindex_t_1");
        assert!(unique.is_constraint && unique.is_unique && !unique.is_primary);

        let mut gaps: Vec<_> = schema
            .gaps
            .unwrap()
            .into_iter()
            .map(|gap| (gap.kind, gap.name))
            .collect();
        gaps.sort();
        assert_eq!(
            gaps,
            [
                (SchemaGapKind::Trigger, "tr".to_string()),
                (SchemaGapKind::ConstraintOption, "pb".to_string()),
            ]
        );

        let parent = driver
            .describe_table(session, &namespace, "parent")
            .await
            .unwrap();
        assert_eq!(parent.primary_key.unwrap(), ["b", "a"]);
        assert_eq!(parent.gaps, Some(Vec::new()));
    }

    #[tokio::test]
    async fn test_empty_stream_reports_columns_before_done() {
        let driver = SqliteDriver::new();
        let dir = tempdir().unwrap();
        let config = ConnectionConfig {
            options: Default::default(),
            driver: "sqlite".to_string(),
            host: dir
                .path()
                .join("empty-stream.db")
                .to_string_lossy()
                .to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database: None,
            ssl: false,
            ssl_mode: None,
            environment: "development".to_string(),
            read_only: false,
            ssh_tunnel: None,
            pool_acquire_timeout_secs: None,
            pool_max_connections: None,
            pool_min_connections: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        };
        let session = driver.connect(&config).await.unwrap();
        driver
            .execute(
                session,
                "CREATE TABLE empty_fixture (id INTEGER NOT NULL, amount TEXT)",
                QueryId::new(),
            )
            .await
            .unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        driver
            .execute_stream(
                session,
                "SELECT id AS identifier, amount FROM empty_fixture",
                QueryId::new(),
                sender,
            )
            .await
            .unwrap();
        let Some(StreamEvent::Columns(columns)) = receiver.recv().await else {
            panic!("empty results must start with column metadata");
        };
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].name, "identifier");
        assert_eq!(columns[0].data_type, "INTEGER");
        assert_eq!(columns[1].name, "amount");
        assert_eq!(columns[1].data_type, "TEXT");
        assert!(matches!(receiver.recv().await, Some(StreamEvent::Done(0))));
        assert!(receiver.recv().await.is_none());
        driver.disconnect(session).await.unwrap();
    }

    #[tokio::test]
    async fn test_inline_update_readback_observes_triggers_and_exact_composite_key() {
        use qore_core::types::{ColumnFilter, CountMode};

        let driver = SqliteDriver::new();
        let dir = tempdir().unwrap();
        let config = ConnectionConfig {
            options: Default::default(),
            driver: "sqlite".to_string(),
            host: dir.path().join("inline.db").to_string_lossy().to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database: None,
            ssl: false,
            ssl_mode: None,
            environment: "development".to_string(),
            read_only: false,
            ssh_tunnel: None,
            pool_acquire_timeout_secs: None,
            pool_max_connections: None,
            pool_min_connections: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        };
        let session = driver.connect(&config).await.unwrap();
        let ns = Namespace {
            database: "main".into(),
            schema: None,
        };
        for sql in [
            "CREATE TABLE items (tenant TEXT NOT NULL, id INTEGER NOT NULL, name TEXT, rank INTEGER, PRIMARY KEY (tenant, id))",
            "INSERT INTO items VALUES ('a::b', 9007199254740993, 'before', 1), ('other', 9007199254740993, 'untouched', 1)",
            "CREATE TRIGGER normalize_name AFTER UPDATE OF name ON items BEGIN UPDATE items SET name = upper(trim(NEW.name)), rank = OLD.rank + 1 WHERE tenant = NEW.tenant AND id = NEW.id; END",
        ] {
            driver.execute(session, sql, QueryId::new()).await.unwrap();
        }
        let key = RowData {
            columns: HashMap::from([
                ("tenant".into(), Value::Text("a::b".into())),
                ("id".into(), Value::Int(9_007_199_254_740_993)),
            ]),
        };
        let options = TableQueryOptions {
            page: Some(1),
            page_size: Some(2),
            count_mode: Some(CountMode::None),
            filters: Some(
                key.columns
                    .iter()
                    .map(|(column, value)| ColumnFilter {
                        column: column.clone(),
                        operator: FilterOperator::Eq,
                        value: value.clone(),
                        options: Default::default(),
                    })
                    .collect(),
            ),
            ..Default::default()
        };
        driver
            .update_row(
                session,
                &ns,
                "items",
                &key,
                &RowData {
                    columns: HashMap::from([("name".into(), Value::Text("  canonical  ".into()))]),
                },
            )
            .await
            .unwrap();
        let fresh = driver
            .query_table(session, &ns, "items", options.clone())
            .await
            .unwrap();
        assert!(!fresh.has_more);
        assert_eq!(fresh.result.rows.len(), 1);
        assert!(matches!(
            fresh.result.rows[0].values.as_slice(),
            [Value::Text(tenant), Value::Int(9_007_199_254_740_993), Value::Text(name), Value::Int(2)]
                if tenant == "a::b" && name == "CANONICAL"
        ));
        assert_eq!(fresh.total_rows, None);

        // A server-side key change must yield a missing old identity so the
        // frontend reloads instead of retaining a row under the wrong key.
        for sql in [
            "DROP TRIGGER normalize_name",
            "CREATE TRIGGER move_key AFTER UPDATE OF name ON items BEGIN UPDATE items SET id = NEW.id + 1 WHERE tenant = NEW.tenant AND id = NEW.id; END",
        ] {
            driver.execute(session, sql, QueryId::new()).await.unwrap();
        }
        driver
            .update_row(
                session,
                &ns,
                "items",
                &key,
                &RowData {
                    columns: HashMap::from([("name".into(), Value::Text("move".into()))]),
                },
            )
            .await
            .unwrap();
        let missing = driver
            .query_table(session, &ns, "items", options)
            .await
            .unwrap();
        assert!(missing.result.rows.is_empty());
        driver.disconnect(session).await.unwrap();
    }

    #[tokio::test]
    async fn test_connect_disconnect() {
        let driver = SqliteDriver::new();
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");

        let config = ConnectionConfig {
            options: Default::default(),
            driver: "sqlite".to_string(),
            host: db_path.to_string_lossy().to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database: None,
            ssl: false,
            ssl_mode: None,
            environment: "development".to_string(),
            read_only: false,
            ssh_tunnel: None,
            pool_acquire_timeout_secs: None,
            pool_max_connections: None,
            pool_min_connections: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        };

        let session_id = driver.connect(&config).await.unwrap();
        driver.disconnect(session_id).await.unwrap();
    }

    /// Date modifiers follow the SQLite release bundled with the driver:
    /// `end of month|year` needs 3.54.
    #[tokio::test]
    async fn bundled_sqlite_knows_the_end_of_modifiers() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let (month, year): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT date('2026-02-10', 'end of month'), date('2026-02-10', 'end of year')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(month.as_deref(), Some("2026-02-28"));
        assert_eq!(year.as_deref(), Some("2026-12-31"));
    }

    #[tokio::test]
    async fn pragma_results_are_returned() {
        let driver = SqliteDriver::new();
        let config: ConnectionConfig = serde_json::from_value(serde_json::json!({
            "driver": "sqlite", "host": ":memory:", "port": 0,
            "username": "", "password": "", "database": null,
            "ssl": false, "environment": "development", "read_only": false,
        }))
        .unwrap();
        let session = driver.connect(&config).await.unwrap();
        let run = |sql: &'static str| driver.execute(session, sql, QueryId::new());

        run("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)")
            .await
            .unwrap();
        let columns = run("PRAGMA table_info(t)").await.unwrap();
        assert_eq!(columns.rows.len(), 2);
        assert!(
            run("PRAGMA foreign_keys = ON")
                .await
                .unwrap()
                .rows
                .is_empty()
        );
        let state = run("PRAGMA foreign_keys").await.unwrap();
        assert!(matches!(state.rows[0].values[0], Value::Int(1)));

        let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
        driver
            .execute_stream(session, "PRAGMA table_info(t)", QueryId::new(), sender)
            .await
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(StreamEvent::Columns(_))
        ));
        driver.disconnect(session).await.unwrap();
    }

    #[tokio::test]
    async fn test_memory_database() {
        let driver = SqliteDriver::new();

        let config = ConnectionConfig {
            options: Default::default(),
            driver: "sqlite".to_string(),
            host: ":memory:".to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database: None,
            ssl: false,
            ssl_mode: None,
            environment: "development".to_string(),
            read_only: false,
            ssh_tunnel: None,
            pool_acquire_timeout_secs: None,
            pool_max_connections: None,
            pool_min_connections: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        };

        let session_id = driver.connect(&config).await.unwrap();

        // Create a table
        let result = driver
            .execute(
                session_id,
                "CREATE TABLE test (id INTEGER PRIMARY KEY, name TEXT)",
                QueryId::new(),
            )
            .await
            .unwrap();
        assert!(result.affected_rows.is_some());

        // Insert data
        let result = driver
            .execute(
                session_id,
                "INSERT INTO test (name) VALUES ('hello')",
                QueryId::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.affected_rows, Some(1));

        // Query data
        let result = driver
            .execute(session_id, "SELECT * FROM test", QueryId::new())
            .await
            .unwrap();
        assert_eq!(result.rows.len(), 1);

        driver.disconnect(session_id).await.unwrap();
    }

    #[tokio::test]
    async fn test_truncate_all() {
        let driver = SqliteDriver::new();
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("truncate.db");

        let config = ConnectionConfig {
            options: Default::default(),
            driver: "sqlite".to_string(),
            host: db_path.to_string_lossy().to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database: None,
            ssl: false,
            ssl_mode: None,
            environment: "development".to_string(),
            read_only: false,
            ssh_tunnel: None,
            pool_acquire_timeout_secs: None,
            pool_max_connections: None,
            pool_min_connections: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        };

        let session_id = driver.connect(&config).await.unwrap();

        driver
            .execute(
                session_id,
                "CREATE TABLE parent (id INTEGER PRIMARY KEY)",
                QueryId::new(),
            )
            .await
            .unwrap();
        driver
            .execute(
                session_id,
                "CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id))",
                QueryId::new(),
            )
            .await
            .unwrap();
        driver
            .execute(
                session_id,
                "INSERT INTO parent (id) VALUES (1)",
                QueryId::new(),
            )
            .await
            .unwrap();
        driver
            .execute(
                session_id,
                "INSERT INTO child (id, parent_id) VALUES (1, 1)",
                QueryId::new(),
            )
            .await
            .unwrap();

        let namespace = Namespace::new("main");
        let result = driver.truncate_all(session_id, &namespace).await.unwrap();
        assert!(result.success);
        assert_eq!(result.truncated_tables.len(), 2);

        let parent = driver
            .execute(session_id, "SELECT * FROM parent", QueryId::new())
            .await
            .unwrap();
        assert_eq!(parent.rows.len(), 0);
        let child = driver
            .execute(session_id, "SELECT * FROM child", QueryId::new())
            .await
            .unwrap();
        assert_eq!(child.rows.len(), 0);

        driver.disconnect(session_id).await.unwrap();
    }

    #[tokio::test]
    async fn an_index_dropped_by_another_connection_can_be_created_again() {
        use sqlx::Connection;
        let file = tempfile::NamedTempFile::new().unwrap();
        let options = SqliteConnectOptions::new().filename(file.path());
        let mut first = SqliteConnection::connect_with(&options).await.unwrap();
        let mut second = SqliteConnection::connect_with(&options).await.unwrap();
        for sql in ["CREATE TABLE t (a)", "CREATE INDEX i ON t (a)"] {
            sqlx::query(sql).execute(&mut first).await.unwrap();
        }
        sqlx::query("SELECT * FROM t")
            .fetch_all(&mut second)
            .await
            .unwrap();
        sqlx::query("DROP INDEX i")
            .execute(&mut first)
            .await
            .unwrap();

        let create = "CREATE INDEX i ON t (a)";
        SqliteDriver::refresh_schema(&mut second, create)
            .await
            .unwrap();
        sqlx::query(create).execute(&mut second).await.unwrap();
    }

    #[tokio::test]
    async fn test_transactions() {
        let driver = SqliteDriver::new();

        let config = ConnectionConfig {
            options: Default::default(),
            driver: "sqlite".to_string(),
            host: ":memory:".to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database: None,
            ssl: false,
            ssl_mode: None,
            environment: "development".to_string(),
            read_only: false,
            ssh_tunnel: None,
            pool_acquire_timeout_secs: None,
            pool_max_connections: None,
            pool_min_connections: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        };

        let session_id = driver.connect(&config).await.unwrap();

        // Create table
        driver
            .execute(
                session_id,
                "CREATE TABLE test (id INTEGER PRIMARY KEY, name TEXT)",
                QueryId::new(),
            )
            .await
            .unwrap();

        // Begin transaction
        driver.begin_transaction(session_id).await.unwrap();

        // Insert within transaction
        driver
            .execute(
                session_id,
                "INSERT INTO test (name) VALUES ('tx_test')",
                QueryId::new(),
            )
            .await
            .unwrap();

        // Rollback
        driver.rollback(session_id).await.unwrap();

        // Verify rollback
        let result = driver
            .execute(session_id, "SELECT * FROM test", QueryId::new())
            .await
            .unwrap();
        assert_eq!(result.rows.len(), 0);

        driver.disconnect(session_id).await.unwrap();
    }

    #[tokio::test]
    async fn a_script_that_fails_does_not_keep_its_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let driver = SqliteDriver::new();
        let config = ConnectionConfig {
            driver: "sqlite".into(),
            host: dir.path().join("script.db").display().to_string(),
            ..Default::default()
        };
        std::fs::File::create(&config.host).unwrap();
        let session = driver.connect(&config).await.unwrap();
        let run = |sql: &'static str| driver.execute(session, sql, QueryId::new());
        run("CREATE TABLE t(id INTEGER PRIMARY KEY)").await.unwrap();
        run("BEGIN; INSERT INTO t VALUES (1); INSERT INTO t VALUES (1); COMMIT;")
            .await
            .unwrap_err();
        // On any connection of the pool, and nothing of the script remains.
        for _ in 0..4 {
            run("INSERT INTO t(id) SELECT coalesce(max(id), 10) + 1 FROM t")
                .await
                .unwrap();
        }
        let rows = run("SELECT count(*), min(id) FROM t").await.unwrap().rows;
        assert!(matches!(
            rows[0].values[..],
            [Value::Int(4), Value::Int(11)]
        ));
        run("BEGIN; DELETE FROM t; COMMIT;").await.unwrap();
        driver.disconnect(session).await.unwrap();
    }

    /// A column declared without a type leaves SQLx unable to infer a static
    /// type — it reports the column as `NULL`. The decoder must then read each
    /// value's runtime storage class instead of blanking the whole column.
    #[tokio::test]
    async fn test_untyped_column_decodes_runtime_value() {
        let driver = SqliteDriver::new();

        let config = ConnectionConfig {
            options: Default::default(),
            driver: "sqlite".to_string(),
            host: ":memory:".to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            database: None,
            ssl: false,
            ssl_mode: None,
            environment: "development".to_string(),
            read_only: false,
            ssh_tunnel: None,
            pool_acquire_timeout_secs: None,
            pool_max_connections: None,
            pool_min_connections: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        };

        let session_id = driver.connect(&config).await.unwrap();

        // `label` is declared without a type, so SQLx cannot type the column.
        driver
            .execute(session_id, "CREATE TABLE items (label)", QueryId::new())
            .await
            .unwrap();
        driver
            .execute(
                session_id,
                "INSERT INTO items (label) VALUES ('hello'), (42)",
                QueryId::new(),
            )
            .await
            .unwrap();

        let result = driver
            .execute(session_id, "SELECT label FROM items", QueryId::new())
            .await
            .unwrap();

        // SQLx reports the untyped column as `NULL`; the decoder must still
        // recover each value from its runtime storage class.
        assert_eq!(result.columns[0].data_type, "NULL");
        assert_eq!(result.rows.len(), 2);
        assert!(matches!(&result.rows[0].values[0], Value::Text(s) if s == "hello"));
        assert!(matches!(&result.rows[1].values[0], Value::Int(42)));

        driver.disconnect(session_id).await.unwrap();
    }
}
