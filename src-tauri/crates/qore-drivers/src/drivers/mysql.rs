// SPDX-License-Identifier: Apache-2.0

//! MySQL Driver
//!
//! Implements the DataEngine trait for MySQL/MariaDB databases using SQLx.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use rust_decimal::Decimal;
use sqlx::mysql::{
    MySql, MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlRow, MySqlSslMode,
};
use sqlx::pool::PoolConnection;
use sqlx::{Column, Executor, Row, TypeInfo};
use tokio::sync::{Mutex, RwLock};
use uuid::Uuid;

use futures::StreamExt;
use qore_core::cursor::KeysetPlan;
use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::DataEngine;
use qore_core::traits::{StreamEvent, StreamSender};
use qore_core::types::{
    CancelSupport, CharsetInfo, CollationInfo, Collection, CollectionList, CollectionListOptions,
    CollectionType, ColumnInfo, ConnectionConfig, CreationOptions, DatabaseEvent, EventDefinition,
    EventList, EventListOptions, EventOperationResult, EventStatus, FilterOperator, ForeignKey,
    MaintenanceMessage, MaintenanceMessageLevel, MaintenanceOperationInfo,
    MaintenanceOperationType, MaintenanceRequest, MaintenanceResult, Namespace,
    PaginatedQueryResult, PaginationCapability, QueryId, QueryResult, Routine, RoutineDefinition,
    RoutineList, RoutineListOptions, RoutineOperationResult, RoutineType, Row as QRow, RowData,
    SessionId, SnapshotSupport, SortDirection, TableColumn, TableIndex, TableQueryOptions,
    TableSchema, Trigger, TriggerDefinition, TriggerEvent, TriggerList, TriggerListOptions,
    TriggerOperationResult, TriggerTiming, TruncateAllResult, Value,
};
use qore_sql::safety;

pub struct MySqlSession {
    pub pool: MySqlPool,
    pub transaction_conn: Mutex<Option<PoolConnection<MySql>>>,
    pub active_queries: Mutex<HashMap<QueryId, u64>>,
}

impl MySqlSession {
    pub fn new(pool: MySqlPool) -> Self {
        Self {
            pool,
            transaction_conn: Mutex::new(None),
            active_queries: Mutex::new(HashMap::new()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MySqlFlavor {
    MySql,
    TiDb,
    StarRocks,
    Doris,
    SingleStore,
}

impl MySqlFlavor {
    fn driver_id(self) -> &'static str {
        match self {
            Self::MySql => "mysql",
            Self::TiDb => "tidb",
            Self::StarRocks => "starrocks",
            Self::Doris => "doris",
            Self::SingleStore => "singlestore",
        }
    }

    fn driver_name(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::TiDb => "TiDB",
            Self::StarRocks => "StarRocks",
            Self::Doris => "Apache Doris",
            Self::SingleStore => "SingleStore",
        }
    }
}

pub struct MySqlDriver {
    flavor: MySqlFlavor,
    sessions: Arc<RwLock<HashMap<SessionId, Arc<MySqlSession>>>>,
}

impl MySqlDriver {
    pub fn new() -> Self {
        Self::with_flavor(MySqlFlavor::MySql)
    }

    pub fn tidb() -> Self {
        Self::with_flavor(MySqlFlavor::TiDb)
    }

    pub fn starrocks() -> Self {
        Self::with_flavor(MySqlFlavor::StarRocks)
    }

    pub fn doris() -> Self {
        Self::with_flavor(MySqlFlavor::Doris)
    }

    pub fn singlestore() -> Self {
        Self::with_flavor(MySqlFlavor::SingleStore)
    }

    fn with_flavor(flavor: MySqlFlavor) -> Self {
        Self {
            flavor,
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn create_pool(
        &self,
        config: &ConnectionConfig,
        max_connections: u32,
        min_connections: u32,
        acquire_timeout_secs: u64,
        classify_auth_error: bool,
        run_test_query: bool,
    ) -> EngineResult<MySqlPool> {
        let opts = Self::build_connect_options(config);
        let set_time_zone = !matches!(self.flavor, MySqlFlavor::SingleStore);

        let pool = MySqlPoolOptions::new()
            .max_connections(max_connections)
            .min_connections(min_connections)
            .acquire_timeout(std::time::Duration::from_secs(acquire_timeout_secs))
            // Force NO_BACKSLASH_ESCAPES + utf8mb4 on every new connection.
            // Without this, the server's default sql_mode controls whether
            // `\'` is interpreted as an escape — turning quote-doubling
            // (`replace('\'', "''")`) into an unsafe defence. utf8mb4 also
            // avoids silent corruption of emoji/4-byte chars when the server
            // default is latin1 / utf8mb3.
            .after_connect(move |conn, _meta| {
                Box::pin(async move {
                    sqlx::query(
                        "SET SESSION sql_mode = CONCAT_WS(',', @@sql_mode, 'NO_BACKSLASH_ESCAPES')",
                    )
                    .execute(&mut *conn)
                    .await?;
                    sqlx::query("SET NAMES utf8mb4").execute(&mut *conn).await?;
                    // Force UTC on the session so TIMESTAMP values render
                    // identically across clients and don't drift with the
                    // server's `@@global.time_zone` (cf. audit B3-H8).
                    // SingleStore exposes this variable as read-only.
                    if set_time_zone {
                        sqlx::query("SET time_zone = '+00:00'")
                            .execute(&mut *conn)
                            .await?;
                    }
                    Ok(())
                })
            })
            .connect_with(opts)
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if classify_auth_error && msg.contains("Access denied") {
                    EngineError::auth_failed(msg)
                } else {
                    EngineError::connection_failed(msg)
                }
            })?;

        if run_test_query {
            sqlx::query("SELECT 1")
                .execute(&pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
        }

        Ok(pool)
    }

    pub(crate) async fn get_session(&self, session: SessionId) -> EngineResult<Arc<MySqlSession>> {
        let sessions = self.sessions.read().await;
        sessions
            .get(&session)
            .cloned()
            .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))
    }

    fn bind_param<'q>(
        query: sqlx::query::Query<'q, MySql, sqlx::mysql::MySqlArguments>,
        value: &'q Value,
    ) -> sqlx::query::Query<'q, MySql, sqlx::mysql::MySqlArguments> {
        match value {
            Value::Null => query.bind(Option::<String>::None),
            Value::Bool(b) => query.bind(b),
            Value::Int(i) => query.bind(i),
            Value::Float(f) => query.bind(f),
            Value::Text(s) => query.bind(s),
            Value::Bytes(b) => query.bind(b),
            Value::Json(j) => query.bind(j),
            // MySQL has no native array binding — drop to NULL rather than emit garbage.
            Value::Array(_) => query.bind(Option::<String>::None),
        }
    }

    async fn fetch_connection_id(conn: &mut PoolConnection<MySql>) -> EngineResult<u64> {
        sqlx::query_scalar("SELECT CONNECTION_ID()")
            .fetch_one(&mut **conn)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))
    }

    /// InnoDB's `table_rows` is sampled from the index statistics and drifts
    /// from the truth by a wide margin — usable as an order of magnitude, never
    /// as a total. MySQL exposes no refresh timestamp for it.
    async fn table_row_estimate(pool: &MySqlPool, database: &str, table: &str) -> Option<u64> {
        let rows: Option<(Option<u64>,)> = sqlx::query_as(
            "SELECT table_rows FROM information_schema.tables \
             WHERE table_schema = ? AND table_name = ?",
        )
        .bind(database)
        .bind(table)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        rows.and_then(|(count,)| count)
    }

    async fn track_query(session: &MySqlSession, query_id: Option<QueryId>, connection_id: u64) {
        if let Some(qid) = query_id {
            session
                .active_queries
                .lock()
                .await
                .insert(qid, connection_id);
        }
    }

    async fn untrack_query(session: &MySqlSession, query_id: Option<QueryId>) {
        if let Some(qid) = query_id {
            session.active_queries.lock().await.remove(&qid);
        }
    }

    /// Resolve SSL mode from config: explicit ssl_mode string takes precedence over boolean.
    fn resolve_ssl_mode(config: &ConnectionConfig) -> MySqlSslMode {
        match config.ssl_mode.as_deref() {
            Some("disabled" | "disable") => MySqlSslMode::Disabled,
            Some("preferred" | "prefer") => MySqlSslMode::Preferred,
            Some("required" | "require") => MySqlSslMode::Required,
            Some("verify-ca" | "verify_ca") => MySqlSslMode::VerifyCa,
            Some("verify-full" | "verify-identity" | "verify_identity") => {
                MySqlSslMode::VerifyIdentity
            }
            _ => {
                if config.ssl {
                    MySqlSslMode::Required
                } else {
                    MySqlSslMode::Disabled
                }
            }
        }
    }

    fn build_connect_options(config: &ConnectionConfig) -> MySqlConnectOptions {
        let mut opts = MySqlConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.username)
            .ssl_mode(Self::resolve_ssl_mode(config));

        if !config.password.is_empty() {
            opts = opts.password(&config.password);
        }

        if let Some(db) = config.database.as_deref() {
            let db = db.trim();
            if !db.is_empty() {
                opts = opts.database(db);
            }
        }

        opts
    }

    fn quote_ident(name: &str) -> String {
        format!("`{}`", name.replace('`', "``"))
    }

    async fn apply_namespace_on_conn(
        conn: &mut PoolConnection<MySql>,
        namespace: &Option<Namespace>,
        query: &str,
    ) -> EngineResult<()> {
        // Avoid overriding explicit USE statements.
        if query.trim_start().to_ascii_lowercase().starts_with("use ") {
            return Ok(());
        }
        if let Some(ns) = namespace {
            let db = ns.database.trim();
            if !db.is_empty() {
                let use_sql = format!("USE {}", Self::quote_ident(db));
                // Simple query protocol — some MySQL forks reject USE via the prepared path.
                conn.execute(sqlx::raw_sql(sqlx::AssertSqlSafe(use_sql.as_str())))
                    .await
                    .map_err(|e| EngineError::execution_error(e.to_string()))?;
            }
        }
        Ok(())
    }

    /// Hot-path row conversion: uses a precomputed per-column decoder to
    /// avoid the 14-branch trial-and-error cascade per cell.
    fn convert_row_with_decoders(mysql_row: &MySqlRow, decoders: &[MysqlDecoder]) -> QRow {
        let mut values = Vec::with_capacity(decoders.len());
        for (idx, decoder) in decoders.iter().enumerate() {
            values.push(decoder.decode(mysql_row, idx));
        }
        QRow { values }
    }

    /// Inspect column type info once per result to pick a fast decoder per
    /// column. Unknown type names fall back to the cascade.
    fn build_decoders(row: &MySqlRow) -> Vec<MysqlDecoder> {
        row.columns()
            .iter()
            .map(|col| MysqlDecoder::for_type(col.type_info().name()))
            .collect()
    }

    /// Batch helper: get column info + convert all rows with decoders built
    /// once. Used by all non-streaming result paths.
    fn columns_and_rows(mysql_rows: &[MySqlRow]) -> (Vec<ColumnInfo>, Vec<QRow>) {
        if mysql_rows.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let columns = Self::get_column_info(&mysql_rows[0]);
        let decoders = Self::build_decoders(&mysql_rows[0]);
        let rows = mysql_rows
            .iter()
            .map(|r| Self::convert_row_with_decoders(r, &decoders))
            .collect();
        (columns, rows)
    }

    fn get_column_info(row: &MySqlRow) -> Vec<ColumnInfo> {
        row.columns()
            .iter()
            .map(|col| ColumnInfo {
                name: col.name().into(),
                data_type: col.type_info().name().into(),
                nullable: true,
                masked: false,
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
enum MysqlDecoder {
    Bool,
    TinyI,
    TinyU,
    SmallI,
    SmallU,
    IntI,
    IntU,
    BigI,
    BigU,
    Float,
    Double,
    Decimal,
    Text,
    Bytes,
    Json,
    Date,
    Time,
    DateTime,
    Timestamp,
    Year,
    Fallback,
}

impl MysqlDecoder {
    fn for_type(name: &str) -> Self {
        // sqlx's MySQL type_info().name() returns uppercased names like
        // "VARCHAR", "BIGINT UNSIGNED", "TIMESTAMP". Match known names; unknown
        // ones fall through to the Fallback cascade (preserves legacy behavior).
        match name {
            "BOOLEAN" => Self::Bool,
            "TINYINT" => Self::TinyI,
            "TINYINT UNSIGNED" => Self::TinyU,
            "SMALLINT" => Self::SmallI,
            "SMALLINT UNSIGNED" => Self::SmallU,
            "INT" | "MEDIUMINT" => Self::IntI,
            "INT UNSIGNED" | "MEDIUMINT UNSIGNED" => Self::IntU,
            "BIGINT" => Self::BigI,
            "BIGINT UNSIGNED" => Self::BigU,
            "FLOAT" => Self::Float,
            "DOUBLE" => Self::Double,
            "DECIMAL" | "NUMERIC" => Self::Decimal,
            "VARCHAR" | "CHAR" | "TEXT" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" | "ENUM"
            | "SET" => Self::Text,
            "BINARY" | "VARBINARY" | "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => Self::Bytes,
            "DATE" => Self::Date,
            "TIME" => Self::Time,
            "DATETIME" => Self::DateTime,
            "TIMESTAMP" => Self::Timestamp,
            "YEAR" => Self::Year,
            "JSON" => Self::Json,
            _ => Self::Fallback,
        }
    }

    fn decode(self, row: &MySqlRow, idx: usize) -> Value {
        match self {
            Self::Bool => match row.try_get::<Option<bool>, _>(idx) {
                Ok(Some(v)) => Value::Bool(v),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::TinyI => match row.try_get::<Option<i8>, _>(idx) {
                Ok(Some(v)) => Value::Int(v as i64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::TinyU => match row.try_get::<Option<u8>, _>(idx) {
                Ok(Some(v)) => Value::Int(v as i64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::SmallI => match row.try_get::<Option<i16>, _>(idx) {
                Ok(Some(v)) => Value::Int(v as i64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::SmallU | Self::Year => match row.try_get::<Option<u16>, _>(idx) {
                Ok(Some(v)) => Value::Int(v as i64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::IntI => match row.try_get::<Option<i32>, _>(idx) {
                Ok(Some(v)) => Value::Int(v as i64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::IntU => match row.try_get::<Option<u32>, _>(idx) {
                Ok(Some(v)) => Value::Int(v as i64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::BigI => match row.try_get::<Option<i64>, _>(idx) {
                Ok(Some(v)) => Value::Int(v),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::BigU => match row.try_get::<Option<u64>, _>(idx) {
                Ok(Some(v)) => Value::Int(v as i64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Float => match row.try_get::<Option<f32>, _>(idx) {
                Ok(Some(v)) => Value::Float(v as f64),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Double => match row.try_get::<Option<f64>, _>(idx) {
                Ok(Some(v)) => Value::Float(v),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Decimal => match row.try_get::<Option<Decimal>, _>(idx) {
                Ok(Some(v)) => Value::from_decimal_text(v.to_string()),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Text => match row.try_get::<Option<String>, _>(idx) {
                Ok(Some(v)) => Value::Text(v),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Bytes => match row.try_get::<Option<Vec<u8>>, _>(idx) {
                Ok(Some(v)) => Value::Bytes(v),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Json => match row.try_get::<Option<serde_json::Value>, _>(idx) {
                Ok(Some(v)) => Value::Json(v),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Date => match row.try_get::<Option<chrono::NaiveDate>, _>(idx) {
                Ok(Some(v)) => Value::Text(v.format("%Y-%m-%d").to_string()),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Time => match row.try_get::<Option<chrono::NaiveTime>, _>(idx) {
                Ok(Some(v)) => Value::Text(v.format("%H:%M:%S%.f").to_string()),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::DateTime => match row.try_get::<Option<chrono::NaiveDateTime>, _>(idx) {
                Ok(Some(v)) => Value::Text(v.format("%Y-%m-%d %H:%M:%S%.f").to_string()),
                Ok(None) => Value::Null,
                Err(_) => Self::fallback_extract(row, idx),
            },
            Self::Timestamp => {
                // MySQL TIMESTAMP decodes as DateTime<Utc> when the session is UTC and
                // NaiveDateTime otherwise — try the UTC path first.
                if let Ok(opt) = row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(idx) {
                    return opt
                        .map(|dt| Value::Text(dt.to_rfc3339()))
                        .unwrap_or(Value::Null);
                }
                if let Ok(opt) = row.try_get::<Option<chrono::NaiveDateTime>, _>(idx) {
                    return opt
                        .map(|dt| Value::Text(dt.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
                        .unwrap_or(Value::Null);
                }
                Self::fallback_extract(row, idx)
            }
            Self::Fallback => Self::fallback_extract(row, idx),
        }
    }

    /// Legacy cascade for unknown types. Tries every supported Rust type in
    /// order; only reached when the type introspection didn't match a known
    /// MySQL type name.
    fn fallback_extract(row: &MySqlRow, idx: usize) -> Value {
        if let Ok(v) = row.try_get::<Option<u64>, _>(idx) {
            return v.map(|u| Value::Int(u as i64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<i64>, _>(idx) {
            return v.map(Value::Int).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<i32>, _>(idx) {
            return v.map(|i| Value::Int(i as i64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<u32>, _>(idx) {
            return v.map(|u| Value::Int(u as i64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<i16>, _>(idx) {
            return v.map(|i| Value::Int(i as i64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<u16>, _>(idx) {
            return v.map(|u| Value::Int(u as i64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<i8>, _>(idx) {
            return v.map(|i| Value::Int(i as i64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<u8>, _>(idx) {
            return v.map(|u| Value::Int(u as i64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<bool>, _>(idx) {
            return v.map(Value::Bool).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<f64>, _>(idx) {
            return v.map(Value::Float).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<f32>, _>(idx) {
            return v.map(|f| Value::Float(f as f64)).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<Uuid>, _>(idx) {
            return v.map(|u| Value::Text(u.to_string())).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<Decimal>, _>(idx) {
            return v
                .map(|d| Value::from_decimal_text(d.to_string()))
                .unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<String>, _>(idx) {
            return v.map(Value::Text).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(idx) {
            return v
                .map(|dt| Value::Text(dt.to_rfc3339()))
                .unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<chrono::NaiveDateTime>, _>(idx) {
            return v
                .map(|dt| Value::Text(dt.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
                .unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<chrono::NaiveDate>, _>(idx) {
            return v
                .map(|d| Value::Text(d.format("%Y-%m-%d").to_string()))
                .unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<chrono::NaiveTime>, _>(idx) {
            return v
                .map(|t| Value::Text(t.format("%H:%M:%S%.f").to_string()))
                .unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<Vec<u8>>, _>(idx) {
            return v.map(Value::Bytes).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get::<Option<serde_json::Value>, _>(idx) {
            return v.map(Value::Json).unwrap_or(Value::Null);
        }
        Value::Null
    }
}

impl Default for MySqlDriver {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DataEngine for MySqlDriver {
    fn driver_id(&self) -> &'static str {
        self.flavor.driver_id()
    }

    fn driver_name(&self) -> &'static str {
        self.flavor.driver_name()
    }

    async fn test_connection(&self, config: &ConnectionConfig) -> EngineResult<()> {
        let pool = self.create_pool(config, 1, 0, 10, true, true).await?;
        pool.close().await;
        Ok(())
    }

    async fn connect(&self, config: &ConnectionConfig) -> EngineResult<SessionId> {
        let max_connections = config.pool_max_connections.unwrap_or(10);
        let min_connections = config
            .pool_min_connections
            .unwrap_or(2)
            .min(max_connections);
        let acquire_timeout = config.pool_acquire_timeout_secs.unwrap_or(15);

        let pool = self
            .create_pool(
                config,
                max_connections,
                min_connections,
                acquire_timeout as u64,
                true,
                false,
            )
            .await?;

        let session_id = SessionId::new();
        let session = Arc::new(MySqlSession::new(pool));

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
            tx.take();
        }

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
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        tracing::info!("MySQL: Listing namespaces for session {}", session.0);

        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata")
                .fetch_all(pool)
                .await
                .map_err(|e| {
                    tracing::error!("MySQL: Failed to list namespaces: {}", e);
                    EngineError::execution_error(e.to_string())
                })?;

        tracing::info!(
            "MySQL: Found {} raw databases: {:?}",
            rows.len(),
            rows.iter().map(|(n,)| n).collect::<Vec<_>>()
        );

        let system_dbs = ["information_schema", "mysql", "performance_schema", "sys"];
        let namespaces = rows
            .into_iter()
            .map(|(db,)| db)
            .filter(|db| !system_dbs.contains(&db.as_str()))
            .map(Namespace::new)
            .collect();

        Ok(namespaces)
    }

    async fn list_collections(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: CollectionListOptions,
    ) -> EngineResult<CollectionList> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        let count_query = r#"
            SELECT COUNT(*)
            FROM information_schema.TABLES
            WHERE TABLE_SCHEMA = ?
            AND (? IS NULL OR TABLE_NAME LIKE ?)
        "#;

        let count_row: (i64,) = sqlx::query_as(count_query)
            .bind(&namespace.database)
            .bind(&search_pattern)
            .bind(&search_pattern)
            .fetch_one(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let total_count = count_row.0;

        // CAST to CHAR: information_schema columns are BINARY by default, which sqlx refuses to decode as String.
        let mut query_str = r#"
            SELECT CAST(TABLE_NAME AS CHAR) AS table_name, CAST(TABLE_TYPE AS CHAR) AS table_type
            FROM information_schema.TABLES
            WHERE TABLE_SCHEMA = ?
            AND (? IS NULL OR TABLE_NAME LIKE ?)
            ORDER BY TABLE_NAME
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
            .bind(&namespace.database)
            .bind(&search_pattern)
            .bind(&search_pattern)
            .fetch_all(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let collections = rows
            .into_iter()
            .map(|(name, table_type)| {
                let collection_type = match table_type.as_str() {
                    "VIEW" => CollectionType::View,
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

    async fn list_routines(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: RoutineListOptions,
    ) -> EngineResult<RoutineList> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        let type_filter = match &options.routine_type {
            Some(RoutineType::Function) => Some("FUNCTION"),
            Some(RoutineType::Procedure) => Some("PROCEDURE"),
            None => None,
        };

        let count_query = r#"
            SELECT COUNT(*)
            FROM information_schema.ROUTINES
            WHERE ROUTINE_SCHEMA = ?
            AND (? IS NULL OR ROUTINE_NAME LIKE ?)
            AND (? IS NULL OR ROUTINE_TYPE = ?)
        "#;

        let count_row: (i64,) = sqlx::query_as(count_query)
            .bind(&namespace.database)
            .bind(&search_pattern)
            .bind(&search_pattern)
            .bind(&type_filter)
            .bind(&type_filter)
            .fetch_one(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let total_count = count_row.0;

        let mut query_str = r#"
            SELECT
                CAST(ROUTINE_NAME AS CHAR) AS name,
                CAST(ROUTINE_TYPE AS CHAR) AS routine_type,
                CAST(IFNULL(DTD_IDENTIFIER, '') AS CHAR) AS return_type,
                CAST(IFNULL(EXTERNAL_LANGUAGE, ROUTINE_BODY) AS CHAR) AS language
            FROM information_schema.ROUTINES
            WHERE ROUTINE_SCHEMA = ?
            AND (? IS NULL OR ROUTINE_NAME LIKE ?)
            AND (? IS NULL OR ROUTINE_TYPE = ?)
            ORDER BY ROUTINE_NAME
        "#
        .to_string();

        if let Some(limit) = options.page_size {
            query_str.push_str(&format!(" LIMIT {}", limit));
            if let Some(page) = options.page {
                let offset = (page.max(1) - 1) * limit;
                query_str.push_str(&format!(" OFFSET {}", offset));
            }
        }

        let rows: Vec<(String, String, String, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(query_str.as_str()))
                .bind(&namespace.database)
                .bind(&search_pattern)
                .bind(&search_pattern)
                .bind(&type_filter)
                .bind(&type_filter)
                .fetch_all(pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let routines = rows
            .into_iter()
            .map(|(name, rtype, return_type, language)| {
                let routine_type = match rtype.as_str() {
                    "PROCEDURE" => RoutineType::Procedure,
                    _ => RoutineType::Function,
                };
                Routine {
                    namespace: namespace.clone(),
                    name,
                    routine_type,
                    // MySQL's information_schema doesn't expose parameter signatures usefully.
                    arguments: String::new(),
                    return_type: if return_type.is_empty() {
                        None
                    } else {
                        Some(return_type)
                    },
                    language: Some(language),
                }
            })
            .collect();

        Ok(RoutineList {
            routines,
            total_count: total_count as u32,
        })
    }

    fn supports_routines(&self) -> bool {
        matches!(self.flavor, MySqlFlavor::MySql)
    }

    async fn get_routine_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        routine_name: &str,
        routine_type: RoutineType,
        _arguments: Option<&str>,
    ) -> EngineResult<RoutineDefinition> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let keyword = match routine_type {
            RoutineType::Function => "FUNCTION",
            RoutineType::Procedure => "PROCEDURE",
        };

        // Identifiers are quoted via `quote_ident` (which doubles embedded backticks) so a
        // routine named `` `weird` `` cannot break the query (audit B3-H6).
        let sql = format!(
            "SHOW CREATE {} {}.{}",
            keyword,
            Self::quote_ident(&namespace.database),
            Self::quote_ident(routine_name)
        );

        let row = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .fetch_optional(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
            .ok_or_else(|| {
                EngineError::execution_error(format!(
                    "{} '{}' not found in database '{}'",
                    keyword, routine_name, namespace.database
                ))
            })?;

        // SHOW CREATE returns the DDL in a column named "Create Function" or "Create Procedure".
        let create_col = format!(
            "Create {}",
            if keyword == "FUNCTION" {
                "Function"
            } else {
                "Procedure"
            }
        );
        let definition: String = row
            .try_get(create_col.as_str())
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let meta_query = r#"
            SELECT
                CAST(IFNULL(DTD_IDENTIFIER, '') AS CHAR) AS return_type,
                CAST(IFNULL(EXTERNAL_LANGUAGE, ROUTINE_BODY) AS CHAR) AS language
            FROM information_schema.ROUTINES
            WHERE ROUTINE_SCHEMA = ?
            AND ROUTINE_NAME = ?
            AND ROUTINE_TYPE = ?
            LIMIT 1
        "#;

        let meta: Option<(String, String)> = sqlx::query_as(meta_query)
            .bind(&namespace.database)
            .bind(routine_name)
            .bind(keyword)
            .fetch_optional(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let (return_type, language) = meta.unwrap_or_default();

        Ok(RoutineDefinition {
            name: routine_name.to_string(),
            namespace: namespace.clone(),
            routine_type,
            definition,
            language: if language.is_empty() {
                None
            } else {
                Some(language)
            },
            arguments: String::new(),
            return_type: if return_type.is_empty() {
                None
            } else {
                Some(return_type)
            },
        })
    }

    async fn drop_routine(
        &self,
        session: SessionId,
        namespace: &Namespace,
        routine_name: &str,
        routine_type: RoutineType,
        _arguments: Option<&str>,
    ) -> EngineResult<RoutineOperationResult> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let keyword = match routine_type {
            RoutineType::Function => "FUNCTION",
            RoutineType::Procedure => "PROCEDURE",
        };

        let sql = format!(
            "DROP {} {}.{}",
            keyword,
            Self::quote_ident(&namespace.database),
            Self::quote_ident(routine_name)
        );

        let start = Instant::now();
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let elapsed = start.elapsed().as_millis() as f64;

        Ok(RoutineOperationResult {
            success: true,
            executed_command: sql,
            message: None,
            execution_time_ms: elapsed,
        })
    }

    async fn list_triggers(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: TriggerListOptions,
    ) -> EngineResult<TriggerList> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        let count_row: (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(*)
            FROM information_schema.TRIGGERS
            WHERE TRIGGER_SCHEMA = ?
              AND (? IS NULL OR TRIGGER_NAME LIKE ?)
            "#,
        )
        .bind(&namespace.database)
        .bind(&search_pattern)
        .bind(&search_pattern)
        .fetch_one(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let total_count = count_row.0;

        let mut query_str = r#"
            SELECT
                CAST(TRIGGER_NAME AS CHAR) AS trigger_name,
                CAST(EVENT_OBJECT_TABLE AS CHAR) AS table_name,
                CAST(ACTION_TIMING AS CHAR) AS timing,
                CAST(EVENT_MANIPULATION AS CHAR) AS event_type
            FROM information_schema.TRIGGERS
            WHERE TRIGGER_SCHEMA = ?
              AND (? IS NULL OR TRIGGER_NAME LIKE ?)
            ORDER BY TRIGGER_NAME
        "#
        .to_string();

        if let Some(limit) = options.page_size {
            query_str.push_str(&format!(" LIMIT {}", limit));
            if let Some(page) = options.page {
                let offset = (page.max(1) - 1) * limit;
                query_str.push_str(&format!(" OFFSET {}", offset));
            }
        }

        let rows: Vec<(String, String, String, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(query_str.as_str()))
                .bind(&namespace.database)
                .bind(&search_pattern)
                .bind(&search_pattern)
                .fetch_all(pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let triggers = rows
            .into_iter()
            .map(|(name, table_name, timing_str, event_str)| {
                let timing = match timing_str.as_str() {
                    "BEFORE" => TriggerTiming::Before,
                    "AFTER" => TriggerTiming::After,
                    _ => TriggerTiming::After,
                };

                let event = match event_str.as_str() {
                    "INSERT" => TriggerEvent::Insert,
                    "UPDATE" => TriggerEvent::Update,
                    "DELETE" => TriggerEvent::Delete,
                    _ => TriggerEvent::Insert,
                };

                Trigger {
                    namespace: namespace.clone(),
                    name,
                    table_name,
                    timing,
                    events: vec![event],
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
        matches!(self.flavor, MySqlFlavor::MySql)
    }

    async fn get_trigger_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
    ) -> EngineResult<TriggerDefinition> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let meta_query = r#"
            SELECT
                CAST(TRIGGER_NAME AS CHAR) AS trigger_name,
                CAST(EVENT_OBJECT_TABLE AS CHAR) AS table_name,
                CAST(ACTION_TIMING AS CHAR) AS timing,
                CAST(EVENT_MANIPULATION AS CHAR) AS event_type
            FROM information_schema.TRIGGERS
            WHERE TRIGGER_SCHEMA = ?
              AND TRIGGER_NAME = ?
            LIMIT 1
        "#;

        let meta: (String, String, String, String) = sqlx::query_as(meta_query)
            .bind(&namespace.database)
            .bind(trigger_name)
            .fetch_optional(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
            .ok_or_else(|| EngineError::execution_error("Trigger not found"))?;

        let (name, table_name, timing_str, event_str) = meta;

        let timing = match timing_str.as_str() {
            "BEFORE" => TriggerTiming::Before,
            "AFTER" => TriggerTiming::After,
            _ => TriggerTiming::After,
        };

        let event = match event_str.as_str() {
            "INSERT" => TriggerEvent::Insert,
            "UPDATE" => TriggerEvent::Update,
            "DELETE" => TriggerEvent::Delete,
            _ => TriggerEvent::Insert,
        };

        // SHOW CREATE TRIGGER returns: (Trigger, sql_mode, SQL Original Statement, ...).
        let show_sql = format!(
            "SHOW CREATE TRIGGER `{}`.`{}`",
            namespace.database.replace('`', "``"),
            trigger_name.replace('`', "``")
        );

        let row: Option<(String, String, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(show_sql.as_str()))
                .fetch_optional(pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let definition = row.map(|(_, _, stmt)| stmt).unwrap_or_default();

        Ok(TriggerDefinition {
            name,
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
        namespace: &Namespace,
        trigger_name: &str,
        _table_name: &str,
    ) -> EngineResult<TriggerOperationResult> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let sql = format!(
            "DROP TRIGGER `{}`.`{}`",
            namespace.database.replace('`', "``"),
            trigger_name.replace('`', "``")
        );

        let start = Instant::now();
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let elapsed = start.elapsed().as_millis() as f64;

        Ok(TriggerOperationResult {
            success: true,
            executed_command: sql,
            message: None,
            execution_time_ms: elapsed,
        })
    }

    async fn list_events(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: EventListOptions,
    ) -> EngineResult<EventList> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        let count_row: (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(*)
            FROM information_schema.EVENTS
            WHERE EVENT_SCHEMA = ?
              AND (? IS NULL OR EVENT_NAME LIKE ?)
            "#,
        )
        .bind(&namespace.database)
        .bind(&search_pattern)
        .bind(&search_pattern)
        .fetch_one(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let total_count = count_row.0;

        let mut query_str = r#"
            SELECT
                CAST(EVENT_NAME AS CHAR) AS event_name,
                CAST(EVENT_TYPE AS CHAR) AS event_type,
                CAST(IFNULL(INTERVAL_VALUE, '') AS CHAR) AS interval_value,
                CAST(IFNULL(INTERVAL_FIELD, '') AS CHAR) AS interval_field,
                CAST(STATUS AS CHAR) AS status
            FROM information_schema.EVENTS
            WHERE EVENT_SCHEMA = ?
              AND (? IS NULL OR EVENT_NAME LIKE ?)
            ORDER BY EVENT_NAME
        "#
        .to_string();

        if let Some(limit) = options.page_size {
            query_str.push_str(&format!(" LIMIT {}", limit));
            if let Some(page) = options.page {
                let offset = (page.max(1) - 1) * limit;
                query_str.push_str(&format!(" OFFSET {}", offset));
            }
        }

        let rows: Vec<(String, String, String, String, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(query_str.as_str()))
                .bind(&namespace.database)
                .bind(&search_pattern)
                .bind(&search_pattern)
                .fetch_all(pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let events = rows
            .into_iter()
            .map(
                |(name, event_type, interval_value, interval_field, status)| {
                    let event_status = match status.as_str() {
                        "ENABLED" => EventStatus::Enabled,
                        "DISABLED" => EventStatus::Disabled,
                        "SLAVESIDE_DISABLED" => EventStatus::SlavesideDisabled,
                        _ => EventStatus::Disabled,
                    };

                    DatabaseEvent {
                        namespace: namespace.clone(),
                        name,
                        event_type,
                        interval_value: if interval_value.is_empty() {
                            None
                        } else {
                            Some(interval_value)
                        },
                        interval_field: if interval_field.is_empty() {
                            None
                        } else {
                            Some(interval_field)
                        },
                        status: event_status,
                    }
                },
            )
            .collect();

        Ok(EventList {
            events,
            total_count: total_count as u32,
        })
    }

    fn supports_events(&self) -> bool {
        matches!(self.flavor, MySqlFlavor::MySql)
    }

    async fn get_event_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        event_name: &str,
    ) -> EngineResult<EventDefinition> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let status_query = r#"
            SELECT CAST(STATUS AS CHAR)
            FROM information_schema.EVENTS
            WHERE EVENT_SCHEMA = ?
              AND EVENT_NAME = ?
            LIMIT 1
        "#;

        let status_str: Option<String> = sqlx::query_scalar(status_query)
            .bind(&namespace.database)
            .bind(event_name)
            .fetch_optional(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let status_str =
            status_str.ok_or_else(|| EngineError::execution_error("Event not found"))?;

        let status = match status_str.as_str() {
            "ENABLED" => EventStatus::Enabled,
            "SLAVESIDE_DISABLED" => EventStatus::SlavesideDisabled,
            _ => EventStatus::Disabled,
        };

        // SHOW CREATE EVENT returns: (Event, sql_mode, time_zone, Create Event, ...).
        let show_sql = format!(
            "SHOW CREATE EVENT `{}`.`{}`",
            namespace.database.replace('`', "``"),
            event_name.replace('`', "``")
        );

        let row: Option<(String, String, String, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(show_sql.as_str()))
                .fetch_optional(pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let definition = row.map(|(_, _, _, stmt)| stmt).unwrap_or_default();

        Ok(EventDefinition {
            name: event_name.to_string(),
            namespace: namespace.clone(),
            definition,
            status,
        })
    }

    async fn drop_event(
        &self,
        session: SessionId,
        namespace: &Namespace,
        event_name: &str,
    ) -> EngineResult<EventOperationResult> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let sql = format!(
            "DROP EVENT `{}`.`{}`",
            namespace.database.replace('`', "``"),
            event_name.replace('`', "``")
        );

        let start = Instant::now();
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let elapsed = start.elapsed().as_millis() as f64;

        Ok(EventOperationResult {
            success: true,
            executed_command: sql,
            message: None,
            execution_time_ms: elapsed,
        })
    }

    async fn get_creation_options(&self, session: SessionId) -> EngineResult<CreationOptions> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let charset_rows: Vec<(String, String, String)> = sqlx::query_as(
            r#"
            SELECT
                CAST(CHARACTER_SET_NAME AS CHAR),
                CAST(DESCRIPTION AS CHAR),
                CAST(DEFAULT_COLLATE_NAME AS CHAR)
            FROM information_schema.CHARACTER_SETS
            ORDER BY CHARACTER_SET_NAME
            "#,
        )
        .fetch_all(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let collation_rows: Vec<(String, String, String)> = sqlx::query_as(
            r#"
            SELECT
                CAST(COLLATION_NAME AS CHAR),
                CAST(CHARACTER_SET_NAME AS CHAR),
                CAST(IS_DEFAULT AS CHAR)
            FROM information_schema.COLLATIONS
            ORDER BY CHARACTER_SET_NAME, IS_DEFAULT DESC, COLLATION_NAME
            "#,
        )
        .fetch_all(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let mut collations_by_charset: std::collections::HashMap<String, Vec<CollationInfo>> =
            std::collections::HashMap::new();
        for (collation_name, charset_name, is_default) in collation_rows {
            collations_by_charset
                .entry(charset_name)
                .or_default()
                .push(CollationInfo {
                    name: collation_name,
                    is_default: is_default.eq_ignore_ascii_case("yes"),
                });
        }

        let charsets = charset_rows
            .into_iter()
            .map(|(name, description, default_collation)| {
                let collations = collations_by_charset.remove(&name).unwrap_or_default();
                CharsetInfo {
                    name,
                    description,
                    default_collation,
                    collations,
                }
            })
            .collect();

        Ok(CreationOptions { charsets })
    }

    async fn create_database(
        &self,
        session: SessionId,
        name: &str,
        options: Option<Value>,
    ) -> EngineResult<()> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        if name.is_empty() || name.len() > 64 {
            return Err(EngineError::validation(
                "Database name must be between 1 and 64 characters",
            ));
        }

        let (charset, collation) = if let Some(Value::Json(opts)) = &options {
            let charset = opts
                .get("charset")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let collation = opts
                .get("collation")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            (charset, collation)
        } else {
            (None, None)
        };

        // Charset/collation names are concatenated into DDL — restrict to safe identifier chars.
        fn is_valid_identifier(s: &str) -> bool {
            !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }

        if let Some(ref cs) = charset {
            if !is_valid_identifier(cs) {
                return Err(EngineError::validation(
                    "Invalid character set name: only alphanumeric characters and underscores are allowed",
                ));
            }
        }
        if let Some(ref col) = collation {
            if !is_valid_identifier(col) {
                return Err(EngineError::validation(
                    "Invalid collation name: only alphanumeric characters and underscores are allowed",
                ));
            }
        }

        let escaped_name = name.replace('`', "``");
        let mut query = format!("CREATE DATABASE `{}`", escaped_name);
        if let Some(ref cs) = charset {
            query.push_str(&format!(" CHARACTER SET {}", cs));
        }
        if let Some(ref col) = collation {
            query.push_str(&format!(" COLLATE {}", col));
        }

        sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
            .execute(pool)
            .await
            .map_err(|e| {
                tracing::error!("MySQL: Failed to create database: {}", e);
                let msg = e.to_string();
                if msg.contains("Access denied") {
                    EngineError::auth_failed(format!("Permission denied: {}", msg))
                } else if msg.contains("exists") {
                    EngineError::validation(format!("Database '{}' already exists", name))
                } else {
                    EngineError::execution_error(msg)
                }
            })?;

        tracing::info!("MySQL: Successfully created database '{}'", name);
        Ok(())
    }

    async fn drop_database(&self, session: SessionId, name: &str) -> EngineResult<()> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        if name.is_empty() || name.len() > 64 {
            return Err(EngineError::validation(
                "Database name must be between 1 and 64 characters",
            ));
        }

        let escaped_name = name.replace('`', "``");
        let query = format!("DROP DATABASE `{}`", escaped_name);

        sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
            .execute(pool)
            .await
            .map_err(|e| {
                tracing::error!("MySQL: Failed to drop database: {}", e);
                let msg = e.to_string();
                if msg.contains("Access denied") {
                    EngineError::auth_failed(format!("Permission denied: {}", msg))
                } else if msg.contains("doesn't exist") || msg.contains("Unknown database") {
                    EngineError::validation(format!("Database '{}' does not exist", name))
                } else {
                    EngineError::execution_error(msg)
                }
            })?;

        tracing::info!("MySQL: Successfully dropped database '{}'", name);
        Ok(())
    }

    /// Routes to the transaction connection if active, otherwise uses the pool.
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
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        let mysql_session = self.get_session(session).await?;

        let mut conn = mysql_session
            .pool
            .acquire()
            .await
            .map_err(|e| EngineError::connection_failed(e.to_string()))?;

        Self::apply_namespace_on_conn(&mut conn, &namespace, query).await?;

        let returns_rows = safety::returns_rows(self.driver_id(), query)
            .unwrap_or_else(|_| safety::is_select_prefix(query));

        if !returns_rows {
            let result = self
                .execute_in_namespace(session, namespace, query, query_id)
                .await?;
            let _ = sender
                .send(StreamEvent::Done(result.affected_rows.unwrap_or(0)))
                .await;
            return Ok(());
        }

        let connection_id = Self::fetch_connection_id(&mut conn).await?;
        {
            let mut active = mysql_session.active_queries.lock().await;
            active.insert(query_id, connection_id);
        }

        let mut stream = sqlx::query(sqlx::AssertSqlSafe(query)).fetch(&mut *conn);
        let mut decoders: Vec<MysqlDecoder> = Vec::new();
        let mut columns_sent = false;
        let mut row_count = 0;
        let mut stream_error: Option<String> = None;
        let mut batch = Vec::with_capacity(500);

        while let Some(item) = stream.next().await {
            match item {
                Ok(mysql_row) => {
                    if !columns_sent {
                        let columns = Self::get_column_info(&mysql_row);
                        decoders = Self::build_decoders(&mysql_row);
                        if sender.send(StreamEvent::Columns(columns)).await.is_err() {
                            break;
                        }
                        columns_sent = true;
                    }

                    let row = Self::convert_row_with_decoders(&mysql_row, &decoders);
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

        if !batch.is_empty() {
            let _ = sender.send(StreamEvent::RowBatch(batch)).await;
        }

        {
            let mut active = mysql_session.active_queries.lock().await;
            active.remove(&query_id);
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
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        let mysql_session = self.get_session(session).await?;
        let start = Instant::now();

        let returns_rows = safety::returns_rows(self.driver_id(), query)
            .unwrap_or_else(|_| safety::is_select_prefix(query));

        let mut tx_guard = mysql_session.transaction_conn.lock().await;
        let result = if let Some(ref mut conn) = *tx_guard {
            let connection_id = Self::fetch_connection_id(conn).await?;
            {
                let mut active = mysql_session.active_queries.lock().await;
                active.insert(query_id, connection_id);
            }

            Self::apply_namespace_on_conn(conn, &namespace, query).await?;

            let result = if returns_rows {
                let mysql_rows: Vec<MySqlRow> = sqlx::query(sqlx::AssertSqlSafe(query))
                    .fetch_all(&mut **conn)
                    .await
                    .map_err(|e| {
                        let msg = e.to_string();
                        if msg.contains("syntax") {
                            EngineError::syntax_error(msg)
                        } else {
                            EngineError::execution_error(msg)
                        }
                    })?;

                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

                let (columns, rows) = Self::columns_and_rows(&mysql_rows);
                Ok(QueryResult {
                    columns,
                    rows,
                    affected_rows: None,
                    execution_time_ms,
                })
            } else {
                // Simple query protocol — some MySQL/MariaDB versions reject DDL over prepared statements.
                let result = conn
                    .execute(sqlx::raw_sql(sqlx::AssertSqlSafe(query)))
                    .await
                    .map_err(|e| {
                        let msg = e.to_string();
                        if msg.contains("syntax") {
                            EngineError::syntax_error(msg)
                        } else {
                            EngineError::execution_error(msg)
                        }
                    })?;

                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

                Ok(QueryResult::with_affected_rows(
                    result.rows_affected(),
                    execution_time_ms,
                ))
            };

            let mut active = mysql_session.active_queries.lock().await;
            active.remove(&query_id);
            result
        } else {
            let mut conn = mysql_session
                .pool
                .acquire()
                .await
                .map_err(|e| EngineError::connection_failed(e.to_string()))?;
            let connection_id = Self::fetch_connection_id(&mut conn).await?;
            {
                let mut active = mysql_session.active_queries.lock().await;
                active.insert(query_id, connection_id);
            }

            Self::apply_namespace_on_conn(&mut conn, &namespace, query).await?;

            let result = if returns_rows {
                let mysql_rows: Vec<MySqlRow> = sqlx::query(sqlx::AssertSqlSafe(query))
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(|e| {
                        let msg = e.to_string();
                        if msg.contains("syntax") {
                            EngineError::syntax_error(msg)
                        } else {
                            EngineError::execution_error(msg)
                        }
                    })?;

                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

                let (columns, rows) = Self::columns_and_rows(&mysql_rows);
                Ok(QueryResult {
                    columns,
                    rows,
                    affected_rows: None,
                    execution_time_ms,
                })
            } else {
                // Simple query protocol — some MySQL/MariaDB versions reject DDL over prepared statements.
                let result = conn
                    .execute(sqlx::raw_sql(sqlx::AssertSqlSafe(query)))
                    .await
                    .map_err(|e| {
                        let msg = e.to_string();
                        if msg.contains("syntax") {
                            EngineError::syntax_error(msg)
                        } else {
                            EngineError::execution_error(msg)
                        }
                    })?;

                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

                Ok(QueryResult::with_affected_rows(
                    result.rows_affected(),
                    execution_time_ms,
                ))
            };

            let mut active = mysql_session.active_queries.lock().await;
            active.remove(&query_id);
            result
        };

        result
    }

    async fn describe_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
    ) -> EngineResult<TableSchema> {
        let mysql_session = self.get_session(session).await?;
        let pool = &mysql_session.pool;

        let database = &namespace.database;
        // CAST to CHAR — information_schema columns are BINARY by default.
        let column_rows: Vec<(String, String, String, Option<String>, String, String)> =
            sqlx::query_as(
                r#"
            SELECT
                CAST(c.COLUMN_NAME AS CHAR) AS column_name,
                CAST(c.COLUMN_TYPE AS CHAR) AS column_type,
                CAST(c.IS_NULLABLE AS CHAR) AS is_nullable,
                CAST(c.COLUMN_DEFAULT AS CHAR) AS column_default,
                CAST(c.COLUMN_KEY AS CHAR) AS column_key,
                CAST(c.EXTRA AS CHAR) AS extra
            FROM information_schema.COLUMNS c
            WHERE c.TABLE_SCHEMA = ? AND c.TABLE_NAME = ?
            ORDER BY c.ORDINAL_POSITION
            "#,
            )
            .bind(database)
            .bind(table)
            .fetch_all(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let mut pk_columns: Vec<String> = Vec::new();
        let columns: Vec<TableColumn> = column_rows
            .into_iter()
            .map(
                |(name, data_type, is_nullable, default_value, column_key, extra)| {
                    let is_primary_key = column_key == "PRI";
                    if is_primary_key {
                        pk_columns.push(name.clone());
                    }
                    TableColumn {
                        name,
                        data_type,
                        nullable: is_nullable == "YES",
                        default_value,
                        is_primary_key,
                        is_auto_increment: extra.to_lowercase().contains("auto_increment"),
                    }
                },
            )
            .collect();

        // FK rows in KEY_COLUMN_USAGE have REFERENCED_TABLE_NAME populated.
        let fk_rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
            r#"
            SELECT
                CAST(kcu.COLUMN_NAME AS CHAR) AS column_name,
                CAST(kcu.REFERENCED_TABLE_NAME AS CHAR) AS referenced_table,
                CAST(kcu.REFERENCED_COLUMN_NAME AS CHAR) AS referenced_column,
                CAST(kcu.REFERENCED_TABLE_SCHEMA AS CHAR) AS referenced_database,
                CAST(kcu.CONSTRAINT_NAME AS CHAR) AS constraint_name
            FROM information_schema.KEY_COLUMN_USAGE kcu
            WHERE kcu.TABLE_SCHEMA = ?
                AND kcu.TABLE_NAME = ?
                AND kcu.REFERENCED_TABLE_NAME IS NOT NULL
            "#,
        )
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let foreign_keys: Vec<ForeignKey> = fk_rows
            .into_iter()
            .map(
                |(
                    column,
                    referenced_table,
                    referenced_column,
                    referenced_database,
                    constraint_name,
                )| ForeignKey {
                    column,
                    referenced_table,
                    referenced_column,
                    referenced_schema: None,
                    referenced_database: Some(referenced_database),
                    constraint_name: Some(constraint_name),
                    is_virtual: false,
                },
            )
            .collect();

        // information_schema.TABLE_ROWS is BIGINT UNSIGNED — decode as u64.
        let count_row: Option<(u64,)> = sqlx::query_as(
            r#"
            SELECT TABLE_ROWS
            FROM information_schema.TABLES
            WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
            "#,
        )
        .bind(database)
        .bind(table)
        .fetch_optional(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let row_count_estimate = count_row.map(|(c,)| c);

        let index_rows: Vec<(String, String, i32, i32, Option<String>)> = sqlx::query_as(
            r#"
            SELECT
                CAST(INDEX_NAME AS CHAR) AS name,
                CAST(COLUMN_NAME AS CHAR) AS column_name,
                CAST(NON_UNIQUE AS SIGNED) AS non_unique,
                CAST(SEQ_IN_INDEX AS SIGNED) AS seq_in_index,
                CAST(INDEX_TYPE AS CHAR) AS index_type
            FROM information_schema.STATISTICS
            WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
            ORDER BY INDEX_NAME, SEQ_IN_INDEX
            "#,
        )
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        // Group by index name and keep the index_type observed on the first row of each group.
        let mut index_map: std::collections::HashMap<
            String,
            (Vec<String>, bool, bool, Option<String>),
        > = std::collections::HashMap::new();
        for (name, column_name, non_unique, _seq, index_type) in index_rows {
            let is_unique = non_unique == 0;
            let is_primary = name == "PRIMARY";
            let entry = index_map.entry(name).or_insert_with(|| {
                (
                    Vec::new(),
                    is_unique,
                    is_primary,
                    index_type.map(|s| s.to_lowercase()),
                )
            });
            entry.0.push(column_name);
        }

        let indexes: Vec<TableIndex> = index_map
            .into_iter()
            .map(
                |(name, (columns, is_unique, is_primary, index_type))| TableIndex {
                    name,
                    columns,
                    is_unique,
                    is_primary,
                    index_type,
                },
            )
            .collect();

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
        })
    }

    async fn preview_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        let query = format!(
            "SELECT * FROM {}.{} LIMIT {}",
            Self::quote_ident(&namespace.database),
            Self::quote_ident(table),
            limit
        );
        self.execute(session, &query, QueryId::new()).await
    }

    async fn query_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        options: TableQueryOptions,
    ) -> EngineResult<PaginatedQueryResult> {
        let mysql_session = self.get_session(session).await?;
        let start = Instant::now();

        let db_ident = Self::quote_ident(&namespace.database);
        let table_ident = Self::quote_ident(table);
        let table_ref = format!("{}.{}", db_ident, table_ident);

        let page = options.effective_page();
        let page_size = options.effective_page_size();
        let fetch_size = options.fetch_size();
        let offset = options.offset();

        let mut where_clauses: Vec<String> = Vec::new();
        let mut bind_values: Vec<Value> = Vec::new();

        if let Some(filters) = &options.filters {
            for filter in filters {
                let col_ident = Self::quote_ident(&filter.column);

                let clause = match filter.operator {
                    FilterOperator::Eq => {
                        bind_values.push(filter.value.clone());
                        format!("{} = ?", col_ident)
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
                        // CAST to CHAR so substring search works on every column
                        // type (numbers, booleans, dates…), not just text columns.
                        bind_values.push(filter.value.clone());
                        format!("CAST({} AS CHAR) LIKE ?", col_ident)
                    }
                    FilterOperator::IsNull => format!("{} IS NULL", col_ident),
                    FilterOperator::IsNotNull => format!("{} IS NOT NULL", col_ident),
                    FilterOperator::Regex => {
                        // MySQL REGEXP is case-insensitive on CI collations and
                        // case-sensitive on binary collations. Prepending `(?i)`
                        // forces case-insensitive matching when the caller asks.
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
                        // MATCH() AGAINST(... IN NATURAL LANGUAGE MODE) requires a FULLTEXT index
                        // on the column; the caller checks that before issuing this filter.
                        filter.value.as_text().ok_or_else(|| {
                            EngineError::syntax_error(
                                "text operator requires a string value in 'value'",
                            )
                        })?;
                        bind_values.push(filter.value.clone());
                        format!("MATCH({}) AGAINST(? IN NATURAL LANGUAGE MODE)", col_ident)
                    }
                };
                where_clauses.push(clause);
            }
        }

        if let Some(ref search_term) = options.search {
            if !search_term.trim().is_empty() {
                // Look up column types so non-text columns can be CAST to CHAR before the LIKE.
                let columns_sql = "SELECT COLUMN_NAME, CAST(DATA_TYPE AS CHAR) AS DATA_TYPE FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?";
                let columns_rows: Vec<MySqlRow> = {
                    let mut tx_guard = mysql_session.transaction_conn.lock().await;
                    if let Some(ref mut conn) = *tx_guard {
                        sqlx::query(columns_sql)
                            .bind(&namespace.database)
                            .bind(table)
                            .fetch_all(&mut **conn)
                            .await
                    } else {
                        sqlx::query(columns_sql)
                            .bind(&namespace.database)
                            .bind(table)
                            .fetch_all(&mysql_session.pool)
                            .await
                    }
                }
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

                let mut search_clauses: Vec<String> = Vec::new();
                for col_row in &columns_rows {
                    let col_name: String = col_row
                        .try_get("COLUMN_NAME")
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                    let data_type: String = col_row
                        .try_get("DATA_TYPE")
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;

                    let lower = data_type.to_lowercase();
                    let is_unsearchable = matches!(
                        lower.as_str(),
                        "blob"
                            | "tinyblob"
                            | "mediumblob"
                            | "longblob"
                            | "binary"
                            | "varbinary"
                            | "geometry"
                            | "point"
                            | "linestring"
                            | "polygon"
                    );
                    if is_unsearchable {
                        continue;
                    }

                    let col_ident = Self::quote_ident(&col_name);
                    bind_values.push(Value::Text(format!("%{}%", search_term)));

                    let is_text = matches!(
                        lower.as_str(),
                        "varchar"
                            | "char"
                            | "text"
                            | "tinytext"
                            | "mediumtext"
                            | "longtext"
                            | "enum"
                            | "set"
                    );
                    if is_text {
                        search_clauses.push(format!("{} LIKE ?", col_ident));
                    } else {
                        search_clauses.push(format!("CAST({} AS CHAR) LIKE ?", col_ident));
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

        // Keyset when the caller supplies a unique key; the cursor binds stay
        // out of `bind_values` so the count keeps counting the filtered set and
        // not what is left after the boundary.
        let keyset = options
            .keyset_applies()
            .then(|| {
                KeysetPlan::new(
                    options.sort_column.as_deref(),
                    matches!(options.sort_direction, Some(SortDirection::Desc)),
                    options.effective_keyset_columns(),
                )
            })
            .flatten();
        let mut cursor_values: Vec<Value> = Vec::new();
        let mut cursor_sql = String::new();
        if let (Some(plan), Some(encoded)) = (keyset.as_ref(), options.cursor.as_deref()) {
            cursor_sql = plan.predicate(|col| Self::quote_ident(col), |_| "?".to_string());
            // `?` consumes one bound value per occurrence, and the expanded
            // predicate names each earlier key again in every later branch.
            cursor_values = plan.positional_values(&plan.decode(encoded)?.values);
        }

        let total_rows = if options.wants_exact_total() {
            let count_sql = format!("SELECT COUNT(*) AS cnt FROM {}{}", table_ref, where_sql);
            let mut count_query = sqlx::query(sqlx::AssertSqlSafe(count_sql.as_str()));
            for val in &bind_values {
                count_query = Self::bind_param(count_query, val);
            }

            // Pinned to a single connection so its id can be registered under
            // the caller's query id; otherwise `cancel` has nothing to KILL.
            let count_row: MySqlRow = {
                let mut tx_guard = mysql_session.transaction_conn.lock().await;
                if let Some(ref mut conn) = *tx_guard {
                    let connection_id = Self::fetch_connection_id(conn).await?;
                    Self::track_query(&mysql_session, options.query_id, connection_id).await;
                    let outcome = count_query.fetch_one(&mut **conn).await;
                    Self::untrack_query(&mysql_session, options.query_id).await;
                    outcome
                } else {
                    drop(tx_guard);
                    let mut conn = mysql_session
                        .pool
                        .acquire()
                        .await
                        .map_err(|e| EngineError::connection_failed(e.to_string()))?;
                    let connection_id = Self::fetch_connection_id(&mut conn).await?;
                    Self::track_query(&mysql_session, options.query_id, connection_id).await;
                    let outcome = count_query.fetch_one(&mut *conn).await;
                    Self::untrack_query(&mysql_session, options.query_id).await;
                    outcome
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

        let data_sql = if let Some(plan) = keyset.as_ref() {
            let data_where = match (where_sql.is_empty(), cursor_sql.is_empty()) {
                (_, true) => where_sql.clone(),
                (true, false) => format!(" WHERE {}", cursor_sql),
                (false, false) => format!("{} AND {}", where_sql, cursor_sql),
            };
            format!(
                "SELECT * FROM {} {} ORDER BY {} LIMIT {}",
                table_ref,
                data_where,
                plan.order_by(|col| Self::quote_ident(col)),
                fetch_size
            )
        } else {
            format!(
                "SELECT * FROM {}{}{} LIMIT {} OFFSET {}",
                table_ref, where_sql, order_sql, fetch_size, offset
            )
        };

        let mut data_query = sqlx::query(sqlx::AssertSqlSafe(data_sql.as_str()));
        for val in &bind_values {
            data_query = Self::bind_param(data_query, val);
        }
        for val in &cursor_values {
            data_query = Self::bind_param(data_query, val);
        }

        let mysql_rows: Vec<MySqlRow> = {
            let mut tx_guard = mysql_session.transaction_conn.lock().await;
            if let Some(ref mut conn) = *tx_guard {
                data_query.fetch_all(&mut **conn).await
            } else {
                data_query.fetch_all(&mysql_session.pool).await
            }
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        let result = if mysql_rows.is_empty() {
            // No rows means no column metadata in the result set — fetch it from information_schema instead.
            let col_meta_sql = "SELECT COLUMN_NAME, CAST(DATA_TYPE AS CHAR) AS DATA_TYPE, IS_NULLABLE FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION";
            let col_meta_rows: Vec<MySqlRow> = {
                let mut tx_guard = mysql_session.transaction_conn.lock().await;
                if let Some(ref mut conn) = *tx_guard {
                    sqlx::query(col_meta_sql)
                        .bind(&namespace.database)
                        .bind(table)
                        .fetch_all(&mut **conn)
                        .await
                } else {
                    sqlx::query(col_meta_sql)
                        .bind(&namespace.database)
                        .bind(table)
                        .fetch_all(&mysql_session.pool)
                        .await
                }
            }
            .unwrap_or_default();

            let columns: Vec<ColumnInfo> = col_meta_rows
                .iter()
                .filter_map(|r| {
                    let name: String = r.try_get("COLUMN_NAME").ok()?;
                    let data_type: String = r.try_get("DATA_TYPE").ok()?;
                    let is_nullable: String = r.try_get("IS_NULLABLE").ok()?;
                    Some(ColumnInfo {
                        name: name.into(),
                        data_type: data_type.into(),
                        nullable: is_nullable == "YES",
                        masked: false,
                    })
                })
                .collect();

            QueryResult {
                columns,
                rows: Vec::new(),
                affected_rows: None,
                execution_time_ms,
            }
        } else {
            let (columns, rows) = Self::columns_and_rows(&mysql_rows);
            QueryResult {
                columns,
                rows,
                affected_rows: None,
                execution_time_ms,
            }
        };

        let mut paginated =
            PaginatedQueryResult::from_optional_total(result, total_rows, page, page_size);

        if let Some(plan) = keyset.as_ref() {
            // From the last row after truncation: the over-fetched row would
            // otherwise become the boundary and skip a row on every page.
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

        if total_rows.is_none() && options.wants_any_total() && options.estimate_matches_scope() {
            let estimate =
                Self::table_row_estimate(&mysql_session.pool, namespace.database.as_str(), table)
                    .await;
            return Ok(paginated.with_estimate(estimate, None));
        }

        Ok(paginated)
    }

    async fn peek_foreign_key(
        &self,
        session: SessionId,
        namespace: &Namespace,
        foreign_key: &ForeignKey,
        value: &Value,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        let mysql_session = self.get_session(session).await?;
        let limit = limit.max(1).min(50);
        let database = foreign_key
            .referenced_database
            .as_deref()
            .unwrap_or(namespace.database.as_str());

        let table_ref = format!(
            "{}.{}",
            Self::quote_ident(database),
            Self::quote_ident(&foreign_key.referenced_table)
        );
        let column_ref = Self::quote_ident(&foreign_key.referenced_column);
        let sql = format!(
            "SELECT * FROM {} WHERE {} = ? LIMIT {}",
            table_ref, column_ref, limit
        );

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        query = Self::bind_param(query, value);

        let start = Instant::now();
        let mut tx_guard = mysql_session.transaction_conn.lock().await;
        let mysql_rows: Vec<MySqlRow> = if let Some(ref mut conn) = *tx_guard {
            query.fetch_all(&mut **conn).await
        } else {
            query.fetch_all(&mysql_session.pool).await
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        if mysql_rows.is_empty() {
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: None,
                execution_time_ms,
            });
        }

        let (columns, rows) = Self::columns_and_rows(&mysql_rows);

        Ok(QueryResult {
            columns,
            rows,
            affected_rows: None,
            execution_time_ms,
        })
    }

    async fn cancel(&self, session: SessionId, query_id: Option<QueryId>) -> EngineResult<()> {
        let mysql_session = self.get_session(session).await?;

        let connection_ids: Vec<u64> = {
            let active = mysql_session.active_queries.lock().await;
            if let Some(qid) = query_id {
                match active.get(&qid) {
                    Some(id) => vec![*id],
                    None => return Err(EngineError::execution_error("Query not found")),
                }
            } else {
                active.values().copied().collect()
            }
        };

        if connection_ids.is_empty() {
            return Err(EngineError::execution_error("No active queries to cancel"));
        }

        let mut conn = mysql_session
            .pool
            .acquire()
            .await
            .map_err(|e| EngineError::connection_failed(e.to_string()))?;

        for connection_id in connection_ids {
            let sql = format!("KILL QUERY {}", connection_id);
            let _ = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .execute(&mut *conn)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
        }

        Ok(())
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
        CancelSupport::Driver
    }

    async fn begin_transaction(&self, session: SessionId) -> EngineResult<()> {
        let mysql_session = self.get_session(session).await?;
        let mut tx = mysql_session.transaction_conn.lock().await;

        if tx.is_some() {
            return Err(EngineError::transaction_error(
                "A transaction is already active on this session",
            ));
        }

        let mut conn = mysql_session.pool.acquire().await.map_err(|e| {
            EngineError::connection_failed(format!(
                "Failed to acquire connection for transaction: {}",
                e
            ))
        })?;

        conn.execute(sqlx::raw_sql("START TRANSACTION"))
            .await
            .map_err(|e| {
                EngineError::execution_error(format!("Failed to begin transaction: {}", e))
            })?;

        *tx = Some(conn);
        Ok(())
    }

    async fn commit(&self, session: SessionId) -> EngineResult<()> {
        let mysql_session = self.get_session(session).await?;
        let mut tx = mysql_session.transaction_conn.lock().await;

        let mut conn = tx
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to commit"))?;

        conn.execute(sqlx::raw_sql("COMMIT")).await.map_err(|e| {
            EngineError::execution_error(format!("Failed to commit transaction: {}", e))
        })?;

        Ok(())
    }

    async fn rollback(&self, session: SessionId) -> EngineResult<()> {
        let mysql_session = self.get_session(session).await?;
        let mut tx = mysql_session.transaction_conn.lock().await;

        let mut conn = tx
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to rollback"))?;

        conn.execute(sqlx::raw_sql("ROLLBACK")).await.map_err(|e| {
            EngineError::execution_error(format!("Failed to rollback transaction: {}", e))
        })?;

        Ok(())
    }

    fn supports_transactions(&self) -> bool {
        !matches!(self.flavor, MySqlFlavor::StarRocks | MySqlFlavor::Doris)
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
        namespace: &Namespace,
        table: &str,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        let mysql_session = self.get_session(session).await?;

        let table_name = format!(
            "`{}`.`{}`",
            namespace.database.replace("`", "``"),
            table.replace("`", "``")
        );

        let mut keys: Vec<&String> = data.columns.keys().collect();
        keys.sort();

        let sql = if keys.is_empty() {
            // MySQL accepts an empty column list to insert a row of defaults.
            format!("INSERT INTO {} () VALUES ()", table_name)
        } else {
            let cols_str = keys
                .iter()
                .map(|k| format!("`{}`", k.replace("`", "``")))
                .collect::<Vec<_>>()
                .join(", ");
            let params_str = vec!["?"; keys.len()].join(", ");
            format!(
                "INSERT INTO {} ({}) VALUES ({})",
                table_name, cols_str, params_str
            )
        };

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        for k in &keys {
            let val = data.columns.get(*k).unwrap();
            query = Self::bind_param(query, val);
        }

        let start = Instant::now();
        let mut tx_guard = mysql_session.transaction_conn.lock().await;
        let result = if let Some(ref mut conn) = *tx_guard {
            query.execute(&mut **conn).await
        } else {
            query.execute(&mysql_session.pool).await
        };

        let result = result.map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(QueryResult::with_affected_rows(
            result.rows_affected(),
            start.elapsed().as_micros() as f64 / 1000.0,
        ))
    }

    async fn update_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        let mysql_session = self.get_session(session).await?;

        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for update operations".to_string(),
            ));
        }

        if data.columns.is_empty() {
            return Ok(QueryResult::with_affected_rows(0, 0.0));
        }

        let table_name = format!(
            "`{}`.`{}`",
            namespace.database.replace("`", "``"),
            table.replace("`", "``")
        );

        let mut data_keys: Vec<&String> = data.columns.keys().collect();
        data_keys.sort();

        let mut pk_keys: Vec<&String> = primary_key.columns.keys().collect();
        pk_keys.sort();

        let set_clauses: Vec<String> = data_keys
            .iter()
            .map(|k| format!("`{}`=?", k.replace("`", "``")))
            .collect();

        let where_clauses: Vec<String> = pk_keys
            .iter()
            .map(|k| format!("`{}`=?", k.replace("`", "``")))
            .collect();

        let sql = format!(
            "UPDATE {} SET {} WHERE {}",
            table_name,
            set_clauses.join(", "),
            where_clauses.join(" AND ")
        );

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));

        for k in &data_keys {
            let val = data.columns.get(*k).unwrap();
            query = Self::bind_param(query, val);
        }

        for k in &pk_keys {
            let val = primary_key.columns.get(*k).unwrap();
            query = Self::bind_param(query, val);
        }

        let start = Instant::now();
        let mut tx_guard = mysql_session.transaction_conn.lock().await;
        let result = if let Some(ref mut conn) = *tx_guard {
            query.execute(&mut **conn).await
        } else {
            query.execute(&mysql_session.pool).await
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
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
    ) -> EngineResult<QueryResult> {
        let mysql_session = self.get_session(session).await?;

        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for delete operations".to_string(),
            ));
        }

        let table_name = format!(
            "`{}`.`{}`",
            namespace.database.replace("`", "``"),
            table.replace("`", "``")
        );

        let mut pk_keys: Vec<&String> = primary_key.columns.keys().collect();
        pk_keys.sort();

        let where_clauses: Vec<String> = pk_keys
            .iter()
            .map(|k| format!("`{}`=?", k.replace("`", "``")))
            .collect();

        let sql = format!(
            "DELETE FROM {} WHERE {}",
            table_name,
            where_clauses.join(" AND ")
        );

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        for k in &pk_keys {
            let val = primary_key.columns.get(*k).unwrap();
            query = Self::bind_param(query, val);
        }

        let start = Instant::now();
        let mut tx_guard = mysql_session.transaction_conn.lock().await;
        let result = if let Some(ref mut conn) = *tx_guard {
            query.execute(&mut **conn).await
        } else {
            query.execute(&mysql_session.pool).await
        };

        let result = result.map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(QueryResult::with_affected_rows(
            result.rows_affected(),
            start.elapsed().as_micros() as f64 / 1000.0,
        ))
    }

    fn supports_mutations(&self) -> bool {
        !matches!(self.flavor, MySqlFlavor::StarRocks | MySqlFlavor::Doris)
    }

    fn supports_maintenance(&self) -> bool {
        matches!(self.flavor, MySqlFlavor::MySql)
    }

    async fn list_maintenance_operations(
        &self,
        _session: SessionId,
        _namespace: &Namespace,
        _table: &str,
    ) -> EngineResult<Vec<MaintenanceOperationInfo>> {
        Ok(vec![
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Optimize,
                is_heavy: true,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Analyze,
                is_heavy: false,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Check,
                is_heavy: false,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Repair,
                is_heavy: true,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::ChangeEngine,
                is_heavy: true,
                has_options: true,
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
        let mysql_session = self.get_session(session).await?;
        let qualified_table = format!(
            "{}.{}",
            Self::quote_ident(&namespace.database),
            Self::quote_ident(table)
        );

        let sql = match request.operation {
            MaintenanceOperationType::Optimize => format!("OPTIMIZE TABLE {qualified_table}"),
            MaintenanceOperationType::Analyze => format!("ANALYZE TABLE {qualified_table}"),
            MaintenanceOperationType::Check => format!("CHECK TABLE {qualified_table}"),
            MaintenanceOperationType::Repair => format!("REPAIR TABLE {qualified_table}"),
            MaintenanceOperationType::ChangeEngine => {
                let engine = request.options.target_engine.as_deref().ok_or_else(|| {
                    EngineError::execution_error(
                        "target_engine option is required for ChangeEngine",
                    )
                })?;
                // Engine names are concatenated into DDL — restrict to safe identifier chars.
                if !engine.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    return Err(EngineError::execution_error("Invalid engine name"));
                }
                format!("ALTER TABLE {qualified_table} ENGINE={engine}")
            }
            _ => {
                return Err(EngineError::not_supported(
                    "Operation not supported for MySQL",
                ));
            }
        };

        let start = Instant::now();

        // MySQL maintenance commands return result sets with (Table, Op, Msg_type, Msg_text).
        let rows: Vec<MySqlRow> = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .fetch_all(&mysql_session.pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        let messages: Vec<MaintenanceMessage> = rows
            .iter()
            .map(|row| {
                let msg_type: String = row.try_get("Msg_type").unwrap_or_default();
                let msg_text: String = row.try_get("Msg_text").unwrap_or_default();
                let level = match msg_type.to_lowercase().as_str() {
                    "error" => MaintenanceMessageLevel::Error,
                    "warning" => MaintenanceMessageLevel::Warning,
                    "status" => MaintenanceMessageLevel::Status,
                    _ => MaintenanceMessageLevel::Info,
                };
                MaintenanceMessage {
                    level,
                    text: msg_text,
                }
            })
            .collect();

        let success = !messages
            .iter()
            .any(|m| m.level == MaintenanceMessageLevel::Error);

        Ok(MaintenanceResult {
            executed_command: sql,
            messages,
            execution_time_ms,
            success,
        })
    }

    fn supports_truncate_all(&self) -> bool {
        !matches!(self.flavor, MySqlFlavor::StarRocks | MySqlFlavor::Doris)
    }

    async fn truncate_all(
        &self,
        session: SessionId,
        namespace: &Namespace,
    ) -> EngineResult<TruncateAllResult> {
        let mysql_session = self.get_session(session).await?;

        let tables: Vec<String> = sqlx::query_scalar::<_, String>(
            "SELECT CAST(TABLE_NAME AS CHAR) FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' \
             ORDER BY TABLE_NAME",
        )
        .bind(&namespace.database)
        .fetch_all(&mysql_session.pool)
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

        // FOREIGN_KEY_CHECKS is session-scoped, so every statement must run on
        // the same connection for the relaxation to span all the truncates.
        let mut conn = mysql_session
            .pool
            .acquire()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        conn.execute(sqlx::raw_sql("SET FOREIGN_KEY_CHECKS=0"))
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let start = Instant::now();
        let mut executed = Vec::with_capacity(tables.len());
        for table in &tables {
            let stmt = format!(
                "TRUNCATE TABLE {}.{}",
                Self::quote_ident(&namespace.database),
                Self::quote_ident(table)
            );
            if let Err(e) = conn
                .execute(sqlx::raw_sql(sqlx::AssertSqlSafe(stmt.as_str())))
                .await
            {
                let _ = conn
                    .execute(sqlx::raw_sql("SET FOREIGN_KEY_CHECKS=1"))
                    .await;
                return Err(EngineError::execution_error(e.to_string()));
            }
            executed.push(stmt);
        }

        conn.execute(sqlx::raw_sql("SET FOREIGN_KEY_CHECKS=1"))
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

    #[test]
    fn wire_compatible_flavors_have_distinct_identities_and_safe_capabilities() {
        let mysql = MySqlDriver::new();
        let flavors = [
            (MySqlDriver::tidb(), "tidb", "TiDB"),
            (MySqlDriver::starrocks(), "starrocks", "StarRocks"),
            (MySqlDriver::doris(), "doris", "Apache Doris"),
            (MySqlDriver::singlestore(), "singlestore", "SingleStore"),
        ];

        for (driver, id, name) in flavors {
            assert_eq!(driver.driver_id(), id);
            assert_eq!(driver.driver_name(), name);
            assert_eq!(driver.cancel_support(), mysql.cancel_support());
            assert_eq!(
                driver.pagination_capability(),
                mysql.pagination_capability()
            );
            assert!(!driver.supports_routines());
            assert!(!driver.supports_triggers());
            assert!(!driver.supports_events());
            assert!(!driver.supports_maintenance());
        }

        assert!(MySqlDriver::tidb().supports_transactions());
        assert!(MySqlDriver::singlestore().supports_mutations());
        assert!(!MySqlDriver::starrocks().supports_transactions());
        assert!(!MySqlDriver::doris().supports_mutations());
    }
}
