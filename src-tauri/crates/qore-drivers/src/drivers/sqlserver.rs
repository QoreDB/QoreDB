// SPDX-License-Identifier: Apache-2.0

//! SQL Server Driver
//!
//! Implements the DataEngine trait for Microsoft SQL Server using Tiberius.
//! Uses bb8 for async connection pooling.
//!
//! ## SQL Server Specifics
//!
//! - Client-server database using TDS (Tabular Data Stream) protocol
//! - Default port: 1433
//! - Supports schemas within a database (like PostgreSQL)
//! - Uses `[bracket]` identifier quoting
//! - Uses `OFFSET...FETCH` for pagination (SQL Server 2012+)
//! - Cancellation by closing the connection, which needs no permission
//!
//! ## Connection Model
//!
//! Uses a `bb8::Pool` for async connection pooling,
//! following the same conceptual pattern as PostgreSQL's `PgPool`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use bb8::{ManageConnection, Pool, PooledConnection};
use chrono::{SubsecRound, Timelike};
use tiberius::{AuthMethod, ColumnData, Config, EncryptionLevel};
use tokio::sync::{Mutex, MutexGuard, Notify, OwnedMutexGuard, RwLock};

use crate::bytes::{self, BinaryColumns};
use crate::pinned::{PinnedConnections, is_open};
use qore_core::cursor::KeysetPlan;
use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::{DataEngine, StreamEvent, StreamSender};
use qore_core::types::{
    CancelSupport, Collection, CollectionList, CollectionListOptions, CollectionType, ColumnInfo,
    ConnectionConfig, FilterOperator, ForeignKey, MaintenanceMessage, MaintenanceMessageLevel,
    MaintenanceOperationInfo, MaintenanceOperationType, MaintenanceRequest, MaintenanceResult,
    MssqlAuthMode, Namespace, PaginatedQueryResult, PaginationCapability, QueryId, QueryResult,
    Routine, RoutineDefinition, RoutineList, RoutineListOptions, RoutineOperationResult,
    RoutineType, Row as QRow, RowData, SearchMode, SessionId, SnapshotSupport, SortDirection,
    TableQueryOptions, TableSchema, Trigger, TriggerDefinition, TriggerEvent, TriggerList,
    TriggerListOptions, TriggerOperationResult, TriggerTiming, Value,
};
use qore_sql::safety;

mod client;
mod describe;

use client::{MssqlClient, MssqlConnections};

type MssqlPool = Pool<MssqlConnections>;

pub struct SqlServerSession {
    pool: MssqlPool,
    /// Dedicated connection for transactions (same pattern as PostgreSQL).
    transaction_conn: Mutex<Option<MssqlClient>>,
    pinned: PinnedConnections<MssqlClient>,
    active_queries: ActiveQueries,
    /// Current database name (from connection config).
    database: String,
    /// Connection config kept for creating raw connections (e.g. transactions).
    config: ConnectionConfig,
    binary_columns: BinaryColumns,
}

/// The statements that `cancel` can stop.
#[derive(Default)]
struct ActiveQueries(std::sync::Mutex<HashMap<QueryId, Arc<Notify>>>);

struct ActiveQuery<'a> {
    queries: &'a ActiveQueries,
    id: QueryId,
    stop: Arc<Notify>,
}

impl ActiveQueries {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<QueryId, Arc<Notify>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self, id: QueryId) -> ActiveQuery<'_> {
        let stop = Arc::new(Notify::new());
        self.entries().insert(id, Arc::clone(&stop));
        ActiveQuery {
            queries: self,
            id,
            stop,
        }
    }

    /// Whether there was one to stop.
    fn stop(&self, id: Option<QueryId>) -> bool {
        let entries = self.entries();
        let stopped = entries
            .iter()
            .filter(|(running, _)| id.is_none_or(|id| id == **running))
            .map(|(_, stop)| stop.notify_one());
        stopped.count() > 0
    }
}

impl ActiveQuery<'_> {
    /// A statement that stops here leaves its connection unusable: closing it is
    /// what stops the server too. `KILL` would need a permission.
    async fn run<T>(&self, statement: impl Future<Output = EngineResult<T>>) -> EngineResult<T> {
        tokio::select! {
            biased;
            _ = self.stop.notified() => Err(EngineError::execution_error("The query was cancelled")),
            result = statement => result,
        }
    }
}

impl Drop for ActiveQuery<'_> {
    fn drop(&mut self) {
        self.queries.entries().remove(&self.id);
    }
}

impl SqlServerSession {
    async fn statement_connection(
        &self,
        query_id: QueryId,
    ) -> EngineResult<StatementConnection<'_>> {
        if let Some(pinned) = self.pinned.get(query_id).await? {
            return Ok(StatementConnection::Pinned(pinned));
        }
        let transaction = self.transaction_conn.lock().await;
        if transaction.is_some() {
            return Ok(StatementConnection::Transaction(transaction));
        }
        drop(transaction);
        let conn = self.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        Ok(StatementConnection::Pooled(conn))
    }
}

/// The connection a statement runs on.
enum StatementConnection<'a> {
    /// The one of the session's transaction, held for as long as it runs.
    Transaction(MutexGuard<'a, Option<MssqlClient>>),
    Pinned(OwnedMutexGuard<MssqlClient>),
    Pooled(PooledConnection<'a, MssqlConnections>),
}

impl Deref for StatementConnection<'_> {
    type Target = MssqlClient;

    fn deref(&self) -> &MssqlClient {
        match self {
            Self::Transaction(conn) => conn
                .as_ref()
                .expect("only built when a transaction is open"),
            Self::Pinned(conn) => conn,
            Self::Pooled(conn) => conn,
        }
    }
}

impl DerefMut for StatementConnection<'_> {
    fn deref_mut(&mut self) -> &mut MssqlClient {
        match self {
            Self::Transaction(conn) => conn
                .as_mut()
                .expect("only built when a transaction is open"),
            Self::Pinned(conn) => conn,
            Self::Pooled(conn) => conn,
        }
    }
}

impl Drop for StatementConnection<'_> {
    fn drop(&mut self) {
        let conn: &mut MssqlClient = match self {
            Self::Transaction(conn) => match conn.as_mut() {
                Some(conn) => conn,
                None => return,
            },
            Self::Pinned(conn) => conn,
            Self::Pooled(conn) => conn,
        };
        // The statement was dropped on the way: the server has to stop it too.
        if conn.is_unusable() {
            conn.close();
        }
    }
}

impl StatementConnection<'_> {
    /// To call after the statement, failed or not. A deadlock, a trigger or the
    /// text of a batch can end the transaction of the session, and a batch can
    /// leave its own open on a connection that others will use.
    async fn settle<T>(mut self, query: &str, result: EngineResult<T>) -> EngineResult<T> {
        let may_leave_one = || {
            let query = query.to_ascii_lowercase();
            query.contains("tran") || query.contains("exec")
        };
        match &mut self {
            Self::Transaction(conn) => {
                if let Some(client) = conn.as_mut() {
                    // Without an answer, the transaction stays to be finished: what
                    // follows must not be committed on its own.
                    let was_closed = client.is_unusable();
                    let has_ended = !was_closed && transaction_count(client).await == Some(0);
                    if has_ended {
                        **conn = None;
                    }
                    if was_closed || has_ended {
                        return result.map_err(|error| match error {
                            EngineError::ExecutionError { message } => {
                                EngineError::execution_error(format!(
                                    "{message} (the transaction is no longer open)"
                                ))
                            }
                            error => error,
                        });
                    }
                }
            }
            Self::Pooled(conn) if may_leave_one() => {
                if transaction_count(conn).await.is_some_and(|open| open > 0) {
                    let rolled_back = conn.simple_query("ROLLBACK").await;
                    if let Ok(stream) = rolled_back {
                        let _ = stream.into_results().await;
                    }
                    result?;
                    return Err(EngineError::transaction_error(
                        "The batch ends without COMMIT: its transaction was rolled back",
                    ));
                }
            }
            Self::Pooled(_) | Self::Pinned(_) => {}
        }
        result
    }
}

async fn transaction_count(conn: &mut MssqlClient) -> Option<i32> {
    let stream = conn.simple_query("SELECT @@TRANCOUNT").await.ok()?;
    let rows = stream.into_first_result().await.ok()?;
    rows.first()?.get(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SqlServerFlavor {
    SqlServer,
    AzureSql,
    Synapse,
}

impl SqlServerFlavor {
    fn driver_id(self) -> &'static str {
        match self {
            Self::SqlServer => "sqlserver",
            Self::AzureSql => "azuresql",
            Self::Synapse => "synapse",
        }
    }

    fn driver_name(self) -> &'static str {
        match self {
            Self::SqlServer => "SQL Server",
            Self::AzureSql => "Azure SQL",
            Self::Synapse => "Azure Synapse",
        }
    }

    fn requires_tls(self) -> bool {
        !matches!(self, Self::SqlServer)
    }
}

pub struct SqlServerDriver {
    flavor: SqlServerFlavor,
    sessions: Arc<RwLock<HashMap<SessionId, Arc<SqlServerSession>>>>,
}

impl SqlServerDriver {
    pub fn new() -> Self {
        Self::with_flavor(SqlServerFlavor::SqlServer)
    }

    pub fn azure_sql() -> Self {
        Self::with_flavor(SqlServerFlavor::AzureSql)
    }

    pub fn synapse() -> Self {
        Self::with_flavor(SqlServerFlavor::Synapse)
    }

    fn with_flavor(flavor: SqlServerFlavor) -> Self {
        Self {
            flavor,
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Azure endpoints are reached over the public internet, so forcing
    /// `ssl` alone is not enough: `build_config` only verifies the server
    /// certificate when `ssl_mode` asks for it, and otherwise calls
    /// `trust_cert()`. Leaving the mode unset would give encryption without
    /// authentication — a MITM would still be accepted. Azure always presents
    /// a publicly-signed certificate, so `verify-full` against the system
    /// trust store is the right default. An explicit mode set by the user wins.
    fn connection_config(&self, config: &ConnectionConfig) -> ConnectionConfig {
        if !self.flavor.requires_tls() {
            return config.clone();
        }
        if config.ssl && config.ssl_mode.is_some() {
            return config.clone();
        }
        let mut secured = config.clone();
        secured.ssl = true;
        if secured.ssl_mode.is_none() {
            secured.ssl_mode = Some("verify-full".to_string());
        }
        secured
    }

    async fn get_session(&self, session: SessionId) -> EngineResult<Arc<SqlServerSession>> {
        let sessions = self.sessions.read().await;
        sessions
            .get(&session)
            .cloned()
            .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))
    }

    async fn binary_columns(
        session: &SqlServerSession,
        schema: &str,
        table: &str,
    ) -> Arc<HashSet<String>> {
        if let Some(known) = session.binary_columns.get(schema, table) {
            return known;
        }
        let object = format!("{}.{}", Self::quote_ident(schema), Self::quote_ident(table));
        let sql = format!(
            "SELECT name FROM sys.columns WHERE object_id = OBJECT_ID(N'{}') \
             AND TYPE_NAME(system_type_id) IN ('binary', 'varbinary', 'image', 'timestamp')",
            object.replace('\'', "''")
        );
        let names = async {
            let mut conn = session.statement_connection(QueryId::new()).await.ok()?;
            let rows = conn.simple_query(&sql).await.ok()?;
            let rows = rows.into_first_result().await.ok()?;
            Some(
                rows.iter()
                    .filter_map(|row| row.get::<&str, _>(0).map(str::to_string))
                    .collect(),
            )
        };
        match names.await {
            Some(names) => session.binary_columns.set(schema, table, names),
            None => Arc::default(),
        }
    }

    async fn restore_bytes<'a>(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        row: &'a RowData,
    ) -> EngineResult<Cow<'a, RowData>> {
        if !bytes::has_text(row) {
            return Ok(Cow::Borrowed(row));
        }
        let session = self.get_session(session).await?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        bytes::restore(row, &*Self::binary_columns(&session, schema, table).await)
    }

    async fn write_row(&self, session: SessionId, sql: &str) -> EngineResult<QueryResult> {
        let session = self.get_session(session).await?;
        let mut conn = session.statement_connection(QueryId::new()).await?;
        let batch = with_iso_dates(counting_rows(sql));
        let result = send_write(&mut conn, &batch, true, Instant::now()).await;
        conn.settle(sql, result).await
    }

    /// SQL Server uses square brackets for identifier quoting.
    fn quote_ident(name: &str) -> String {
        format!("[{}]", name.replace(']', "]]"))
    }

    fn build_config(config: &ConnectionConfig) -> EngineResult<Config> {
        let mut tib_config = Config::new();
        tib_config.host(&config.host);
        tib_config.port(config.port);

        let auth_mode = config.mssql_auth.unwrap_or_default();
        let auth = match auth_mode {
            MssqlAuthMode::SqlPassword => {
                AuthMethod::sql_server(&config.username, &config.password)
            }
            MssqlAuthMode::WindowsNtlm => {
                if config.username.trim().is_empty() {
                    return Err(EngineError::connection_failed(
                        "Windows NTLM authentication requires DOMAIN\\user or user@DOMAIN",
                    ));
                }
                #[cfg(windows)]
                {
                    AuthMethod::windows(&config.username, &config.password)
                }
                #[cfg(not(windows))]
                {
                    return Err(EngineError::connection_failed(
                        "Windows Authentication is only available when QoreDB runs on Windows. \
                         Use SQL authentication, or run QoreDB on a Windows client.",
                    ));
                }
            }
            MssqlAuthMode::WindowsIntegrated => AuthMethod::Integrated,
        };
        tib_config.authentication(auth);

        if let Some(ref db) = config.database {
            if !db.is_empty() {
                tib_config.database(db);
            }
        }
        tib_config.encryption(if config.ssl {
            EncryptionLevel::Required
        } else {
            EncryptionLevel::NotSupported
        });

        // Verification is opt-in through ssl_mode: LAN instances usually present
        // a self-signed certificate, so the default stays permissive.
        match config.ssl_mode.as_deref() {
            Some("verify-ca" | "verify-full" | "verify-identity") => {
                match config
                    .ssl_ca_cert
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                {
                    Some(path) => tib_config.trust_cert_ca(path),
                    // Nothing configured means the system trust store.
                    None => {}
                }
            }
            _ => tib_config.trust_cert(),
        }

        Ok(tib_config)
    }

    /// A connection out of the pool.
    async fn connect_raw(config: &ConnectionConfig) -> EngineResult<MssqlClient> {
        let tib_config = Self::build_config(config)?;
        let connection = MssqlConnections::new(tib_config);
        connection.connect().await.map_err(|error| {
            EngineError::connection_failed(match error {
                bb8_tiberius::Error::Io(error) => format!(
                    "Failed to connect to {}:{} - {error}",
                    config.host, config.port
                ),
                error => error.to_string(),
            })
        })
    }

    async fn create_pool(config: &ConnectionConfig) -> EngineResult<MssqlPool> {
        let tib_config = Self::build_config(config)?;
        let mgr = MssqlConnections::new(tib_config);

        let max_size = config.pool_max_connections.unwrap_or(10);
        let timeout_secs = config.pool_acquire_timeout_secs.unwrap_or(15) as u64;

        let timeout = std::time::Duration::from_secs(timeout_secs);
        let pool = Pool::builder()
            .max_size(max_size)
            .connection_timeout(timeout)
            .build(mgr)
            .await
            .map_err(|e| {
                EngineError::connection_failed(format!("Failed to create connection pool: {e}"))
            })?;
        // The pool connects at the first statement, and would hide the reason of
        // a failure behind a timeout.
        let first = tokio::time::timeout(timeout, Self::connect_raw(config));
        let first = first.await.map_err(|_| {
            EngineError::connection_failed(format!(
                "Failed to connect to {}:{} - no answer after {timeout_secs} s",
                config.host, config.port
            ))
        })??;
        let _ = pool.add(first);
        Ok(pool)
    }
}

impl Default for SqlServerDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// At most seven digits: the server refuses to read more.
fn fraction_text(time: &impl Timelike) -> String {
    match time.nanosecond() % 1_000_000_000 {
        0 => String::new(),
        nanos if nanos % 1_000_000 == 0 => format!(".{:03}", nanos / 1_000_000),
        nanos if nanos % 1_000 == 0 => format!(".{:06}", nanos / 1_000),
        nanos => format!(".{:07}", nanos / 100),
    }
}

fn decimal_text(value: i128, scale: u8) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let digits = value.unsigned_abs().to_string();
    let scale = usize::from(scale);
    if scale == 0 {
        return format!("{sign}{digits}");
    }
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    format!("{sign}{whole}.{fraction}")
}

fn convert_column_data(data: &ColumnData<'_>) -> Value {
    match data {
        ColumnData::Bit(Some(b)) => Value::Bool(*b),
        ColumnData::U8(Some(v)) => Value::Int(*v as i64),
        ColumnData::I16(Some(v)) => Value::Int(*v as i64),
        ColumnData::I32(Some(v)) => Value::Int(*v as i64),
        ColumnData::I64(Some(v)) => Value::Int(*v),
        ColumnData::F32(Some(v)) => Value::Float(*v as f64),
        ColumnData::F64(Some(v)) => Value::Float(*v),
        ColumnData::Numeric(Some(n)) => {
            Value::from_decimal_text(decimal_text(n.value(), n.scale()))
        }
        ColumnData::String(Some(s)) => Value::Text(s.to_string()),
        ColumnData::Guid(Some(g)) => Value::Text(format!("{}", g)),
        ColumnData::Binary(Some(b)) => Value::Bytes(b.to_vec()),
        ColumnData::Xml(Some(xml)) => Value::Text(xml.to_string()),
        // Date/time variants are decoded in convert_row via chrono; this is the fallback path.
        ColumnData::DateTime(Some(_))
        | ColumnData::SmallDateTime(Some(_))
        | ColumnData::DateTime2(Some(_))
        | ColumnData::DateTimeOffset(Some(_))
        | ColumnData::Date(Some(_))
        | ColumnData::Time(Some(_)) => Value::Null,
        _ => Value::Null,
    }
}

/// Convert a tiberius Row to a QoreDB Row.
/// Uses chrono conversion for date/time types via `row.try_get`.
fn convert_row(row: &tiberius::Row) -> QRow {
    let values: Vec<Value> = row
        .cells()
        .enumerate()
        .map(|(i, (_col, data))| {
            match data {
                // Date/time types must go through chrono getters; tiberius doesn't expose them as primitives.
                ColumnData::DateTime(Some(_))
                | ColumnData::SmallDateTime(Some(_))
                | ColumnData::DateTime2(Some(_)) => row
                    .try_get::<chrono::NaiveDateTime, _>(i)
                    .ok()
                    .flatten()
                    .map(|dt| {
                        // Kept in thirds of a hundredth, which the server shows
                        // and reads back rounded.
                        let digits = match data {
                            ColumnData::DateTime(_) => 3,
                            _ => 7,
                        };
                        let dt = dt.round_subsecs(digits);
                        let fraction = fraction_text(&dt);
                        Value::Text(format!("{}{fraction}", dt.format("%Y-%m-%d %H:%M:%S")))
                    })
                    .unwrap_or(Value::Null),
                ColumnData::DateTimeOffset(Some(_)) => row
                    .try_get::<chrono::DateTime<chrono::FixedOffset>, _>(i)
                    .ok()
                    .flatten()
                    .map(|dt| {
                        let fraction = fraction_text(&dt);
                        let shown = dt.format("%Y-%m-%dT%H:%M:%S");
                        Value::Text(format!("{shown}{fraction}{}", dt.format("%:z")))
                    })
                    .unwrap_or(Value::Null),
                ColumnData::Date(Some(_)) => row
                    .try_get::<chrono::NaiveDate, _>(i)
                    .ok()
                    .flatten()
                    .map(|d| Value::Text(d.format("%Y-%m-%d").to_string()))
                    .unwrap_or(Value::Null),
                ColumnData::Time(Some(_)) => row
                    .try_get::<chrono::NaiveTime, _>(i)
                    .ok()
                    .flatten()
                    .map(|t| Value::Text(format!("{}{}", t.format("%H:%M:%S"), fraction_text(&t))))
                    .unwrap_or(Value::Null),
                _ => convert_column_data(data),
            }
        })
        .collect();
    QRow { values }
}

fn get_column_info(columns: &[tiberius::Column]) -> Vec<ColumnInfo> {
    columns
        .iter()
        .map(|col| ColumnInfo {
            name: col.name().into(),
            data_type: format!("{:?}", col.column_type()).into(),
            nullable: true,
            masked: false,
        })
        .collect()
}

/// Classify a SQL Server error into syntax or execution error.
fn classify_error(msg: String) -> EngineError {
    let lower = msg.to_lowercase();
    if lower.contains("syntax") || lower.contains("incorrect syntax") || lower.contains("parse") {
        EngineError::syntax_error(msg)
    } else {
        EngineError::execution_error(msg)
    }
}

#[async_trait]
impl DataEngine for SqlServerDriver {
    fn driver_id(&self) -> &'static str {
        self.flavor.driver_id()
    }

    fn driver_name(&self) -> &'static str {
        self.flavor.driver_name()
    }

    async fn test_connection(&self, config: &ConnectionConfig) -> EngineResult<()> {
        let config = self.connection_config(config);
        let mut client = Self::connect_raw(&config).await?;

        let stream = client
            .simple_query("SELECT 1")
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        stream
            .into_results()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(())
    }

    async fn connect(&self, config: &ConnectionConfig) -> EngineResult<SessionId> {
        let config = self.connection_config(config);
        let pool = Self::create_pool(&config).await?;
        let database = config.database.clone().unwrap_or_default();

        let session_id = SessionId::new();
        let session = Arc::new(SqlServerSession {
            pool,
            transaction_conn: Mutex::new(None),
            pinned: PinnedConnections::default(),
            active_queries: ActiveQueries::default(),
            database,
            binary_columns: BinaryColumns::default(),
            config,
        });

        let mut sessions = self.sessions.write().await;
        sessions.insert(session_id, session);

        Ok(session_id)
    }

    async fn disconnect(&self, session: SessionId) -> EngineResult<()> {
        let mut sessions = self.sessions.write().await;
        sessions
            .remove(&session)
            .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))?;
        Ok(())
    }

    async fn ping(&self, session: SessionId) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session
            .pool
            .get()
            .await
            .map_err(|e| EngineError::connection_failed(format!("Ping failed: {e}")))?;
        let stream = conn
            .simple_query("SELECT 1")
            .await
            .map_err(|e| EngineError::connection_failed(format!("Ping failed: {e}")))?;
        stream
            .into_results()
            .await
            .map_err(|e| EngineError::connection_failed(format!("Ping failed: {e}")))?;
        Ok(())
    }

    async fn list_namespaces(&self, session: SessionId) -> EngineResult<Vec<Namespace>> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;

        let stream = conn
            .simple_query(
                "SELECT name FROM sys.schemas \
                 WHERE name NOT IN ('guest', 'sys', 'INFORMATION_SCHEMA', \
                 'db_owner', 'db_accessadmin', 'db_securityadmin', 'db_ddladmin', \
                 'db_backupoperator', 'db_datareader', 'db_datawriter', \
                 'db_denydatareader', 'db_denydatawriter') \
                 ORDER BY name",
            )
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let rows = stream
            .into_first_result()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let db_name = if mssql_session.database.is_empty() {
            "master".to_string()
        } else {
            mssql_session.database.clone()
        };

        let namespaces = rows
            .iter()
            .filter_map(|row| {
                let name: Option<&str> = row.get(0);
                name.map(|n| Namespace::with_schema(db_name.clone(), n.to_string()))
            })
            .collect();

        Ok(namespaces)
    }

    async fn list_collections(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: CollectionListOptions,
    ) -> EngineResult<CollectionList> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        // Pass schema/table identifiers as tiberius `@PN` parameters rather than interpolating —
        // quote-doubling alone leaves control characters/NUL bytes able to confuse parsers (audit B3-C2).
        let count_sql = if search_pattern.is_some() {
            "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES \
             WHERE TABLE_SCHEMA = @P1 AND TABLE_NAME LIKE @P2"
        } else {
            "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = @P1"
        };

        let count_result = if let Some(ref pattern) = search_pattern {
            let stream = conn
                .query(count_sql, &[&schema, pattern])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        } else {
            let stream = conn
                .query(count_sql, &[&schema])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        };

        let total_count: i32 = count_result.first().and_then(|row| row.get(0)).unwrap_or(0);

        // Data query with pagination — same parametrisation rule.
        let mut data_sql = String::from(
            "SELECT TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES \
             WHERE TABLE_SCHEMA = @P1",
        );
        if search_pattern.is_some() {
            data_sql.push_str(" AND TABLE_NAME LIKE @P2");
        }
        data_sql.push_str(" ORDER BY TABLE_NAME");

        if let Some(limit) = options.page_size {
            let offset = options.page.map(|p| (p.max(1) - 1) * limit).unwrap_or(0);
            data_sql.push_str(&format!(
                " OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                offset, limit
            ));
        }

        let data_rows = if let Some(ref pattern) = search_pattern {
            let stream = conn
                .query(&data_sql, &[&schema, pattern])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        } else {
            let stream = conn
                .query(&data_sql, &[&schema])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        };

        let collections = data_rows
            .iter()
            .filter_map(|row| {
                let name: Option<&str> = row.get(0);
                let table_type: Option<&str> = row.get(1);
                name.map(|n| {
                    let collection_type = match table_type {
                        Some(t) if t.contains("VIEW") => CollectionType::View,
                        _ => CollectionType::Table,
                    };
                    Collection {
                        namespace: namespace.clone(),
                        name: n.to_string(),
                        collection_type,
                    }
                })
            })
            .collect();

        Ok(CollectionList {
            collections,
            total_count: total_count as u32,
        })
    }

    async fn describe_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
    ) -> EngineResult<TableSchema> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");

        describe::describe_table(&mut conn, schema, table).await
    }

    async fn preview_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let select = {
            let session = self.get_session(session).await?;
            let mut conn = session.statement_connection(QueryId::new()).await?;
            ReadableColumns::of(&mut conn, schema, table).await.select
        };
        let query = format!(
            "SELECT TOP {limit} {select} FROM {}.{}",
            Self::quote_ident(schema),
            Self::quote_ident(table)
        );
        self.execute(session, &query, QueryId::new()).await
    }

    async fn list_routines(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: RoutineListOptions,
    ) -> EngineResult<RoutineList> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

        let type_filter = match &options.routine_type {
            Some(RoutineType::Function) => Some("FUNCTION"),
            Some(RoutineType::Procedure) => Some("PROCEDURE"),
            None => None,
        };

        let mut count_sql = String::from(
            "SELECT COUNT(*) FROM INFORMATION_SCHEMA.ROUTINES WHERE ROUTINE_SCHEMA = @P1",
        );
        if search_pattern.is_some() {
            count_sql.push_str(" AND ROUTINE_NAME LIKE @P2");
        }
        if let Some(tf) = type_filter {
            count_sql.push_str(&format!(" AND ROUTINE_TYPE = '{}'", tf));
        }

        let count_result = if let Some(ref pattern) = search_pattern {
            let stream = conn
                .query(&count_sql, &[&schema, pattern])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        } else {
            let stream = conn
                .query(&count_sql, &[&schema])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        };

        let total_count: i32 = count_result.first().and_then(|r| r.get(0)).unwrap_or(0);

        let mut data_sql = String::from(
            "SELECT ROUTINE_NAME, ROUTINE_TYPE, DATA_TYPE, ROUTINE_BODY \
             FROM INFORMATION_SCHEMA.ROUTINES WHERE ROUTINE_SCHEMA = @P1",
        );
        if search_pattern.is_some() {
            data_sql.push_str(" AND ROUTINE_NAME LIKE @P2");
        }
        if let Some(tf) = type_filter {
            data_sql.push_str(&format!(" AND ROUTINE_TYPE = '{}'", tf));
        }
        data_sql.push_str(" ORDER BY ROUTINE_NAME");

        if let Some(limit) = options.page_size {
            let offset = options.page.map(|p| (p.max(1) - 1) * limit).unwrap_or(0);
            data_sql.push_str(&format!(
                " OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                offset, limit
            ));
        }

        let data_rows = if let Some(ref pattern) = search_pattern {
            let stream = conn
                .query(&data_sql, &[&schema, pattern])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        } else {
            let stream = conn
                .query(&data_sql, &[&schema])
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
            stream
                .into_first_result()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
        };

        let routines = data_rows
            .iter()
            .filter_map(|row| {
                let name: &str = row.get(0)?;
                let rtype: &str = row.get(1)?;
                let return_type: Option<&str> = row.get(2);
                let language: Option<&str> = row.get(3);
                Some(Routine {
                    namespace: namespace.clone(),
                    name: name.to_string(),
                    routine_type: if rtype.contains("PROCEDURE") {
                        RoutineType::Procedure
                    } else {
                        RoutineType::Function
                    },
                    arguments: String::new(),
                    return_type: return_type.map(|s| s.to_string()),
                    language: language.map(|s| s.to_string()),
                })
            })
            .collect();

        Ok(RoutineList {
            routines,
            total_count: total_count as u32,
        })
    }

    fn supports_routines(&self) -> bool {
        true
    }

    async fn get_routine_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        routine_name: &str,
        routine_type: RoutineType,
        _arguments: Option<&str>,
    ) -> EngineResult<RoutineDefinition> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");

        let sql = "SELECT OBJECT_DEFINITION(OBJECT_ID(QUOTENAME(@P1) + '.' + QUOTENAME(@P2))) AS definition, \
             r.DATA_TYPE, r.ROUTINE_BODY \
             FROM INFORMATION_SCHEMA.ROUTINES r \
             WHERE r.ROUTINE_SCHEMA = @P1 AND r.ROUTINE_NAME = @P2";

        let stream = conn
            .query(sql, &[&schema, &routine_name])
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let rows = stream
            .into_first_result()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let row = rows.first().ok_or_else(|| {
            EngineError::execution_error(format!(
                "Routine '{}' not found in schema '{}'",
                routine_name, schema
            ))
        })?;

        let definition: Option<&str> = row.get(0);
        let return_type: Option<&str> = row.get(1);
        let language: Option<&str> = row.get(2);

        let definition = definition.map(|d| d.to_string()).unwrap_or_else(|| {
            format!(
                "-- Could not retrieve definition for [{}].[{}] (check VIEW DEFINITION permission)",
                schema, routine_name
            )
        });

        Ok(RoutineDefinition {
            name: routine_name.to_string(),
            namespace: namespace.clone(),
            routine_type,
            definition,
            language: language.map(|s| s.to_string()),
            arguments: String::new(),
            return_type: return_type.map(|s| s.to_string()),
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
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");

        let keyword = match routine_type {
            RoutineType::Function => "FUNCTION",
            RoutineType::Procedure => "PROCEDURE",
        };

        let sql = format!(
            "DROP {} [{}].[{}]",
            keyword,
            schema.replace(']', "]]"),
            routine_name.replace(']', "]]"),
        );

        let start = Instant::now();
        conn.simple_query(&sql)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
            .into_results()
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
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");

        let sql = "SELECT t.name AS trigger_name, \
                    OBJECT_NAME(t.parent_id) AS table_name, \
                    te.type_desc AS event_type, \
                    CASE WHEN t.is_instead_of_trigger = 1 THEN 'INSTEAD_OF' ELSE 'AFTER' END AS timing \
             FROM sys.triggers t \
             JOIN sys.trigger_events te ON t.object_id = te.object_id \
             JOIN sys.objects o ON t.parent_id = o.object_id \
             JOIN sys.schemas s ON o.schema_id = s.schema_id \
             WHERE s.name = @P1 \
             ORDER BY t.name";

        let stream = conn
            .query(sql, &[&schema])
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let rows = stream
            .into_first_result()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let mut triggers: Vec<Trigger> = Vec::new();
        for row in &rows {
            let name: &str = row.get::<&str, _>(0).unwrap_or("");
            let table_name: &str = row.get::<&str, _>(1).unwrap_or("");
            let event_type: &str = row.get::<&str, _>(2).unwrap_or("");
            let timing_str: &str = row.get::<&str, _>(3).unwrap_or("AFTER");

            if let Some(ref search) = options.search {
                if !name.to_lowercase().contains(&search.to_lowercase()) {
                    continue;
                }
            }

            let timing = if timing_str == "INSTEAD_OF" {
                TriggerTiming::InsteadOf
            } else {
                TriggerTiming::After
            };

            let mut events = Vec::new();
            if event_type.contains("INSERT") {
                events.push(TriggerEvent::Insert);
            }
            if event_type.contains("UPDATE") {
                events.push(TriggerEvent::Update);
            }
            if event_type.contains("DELETE") {
                events.push(TriggerEvent::Delete);
            }
            if events.is_empty() {
                events.push(TriggerEvent::Insert);
            }

            triggers.push(Trigger {
                namespace: namespace.clone(),
                name: name.to_string(),
                table_name: table_name.to_string(),
                timing,
                events,
                enabled: true,
                function_name: None,
            });
        }

        let total_count = triggers.len() as u32;

        if let Some(limit) = options.page_size {
            let offset = options.page.map(|p| (p.max(1) - 1) * limit).unwrap_or(0) as usize;
            let limit = limit as usize;
            triggers = triggers.into_iter().skip(offset).take(limit).collect();
        }

        Ok(TriggerList {
            triggers,
            total_count,
        })
    }

    fn supports_triggers(&self) -> bool {
        !matches!(self.flavor, SqlServerFlavor::Synapse)
    }

    async fn get_trigger_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
    ) -> EngineResult<TriggerDefinition> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");

        let meta_sql = "SELECT t.name AS trigger_name, \
                    OBJECT_NAME(t.parent_id) AS table_name, \
                    te.type_desc AS event_type, \
                    CASE WHEN t.is_instead_of_trigger = 1 THEN 'INSTEAD_OF' ELSE 'AFTER' END AS timing, \
                    t.is_disabled \
             FROM sys.triggers t \
             JOIN sys.trigger_events te ON t.object_id = te.object_id \
             JOIN sys.objects o ON t.parent_id = o.object_id \
             JOIN sys.schemas s ON o.schema_id = s.schema_id \
             WHERE s.name = @P1 AND t.name = @P2 \
             ORDER BY te.type_desc";

        let stream = conn
            .query(meta_sql, &[&schema, &trigger_name])
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let rows = stream
            .into_first_result()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        if rows.is_empty() {
            return Err(EngineError::execution_error("Trigger not found"));
        }

        let first_row = &rows[0];
        let table_name: &str = first_row.get::<&str, _>(1).unwrap_or("");
        let timing_str: &str = first_row.get::<&str, _>(3).unwrap_or("AFTER");
        let is_disabled: bool = first_row.get::<bool, _>(4).unwrap_or(false);

        let timing = if timing_str == "INSTEAD_OF" {
            TriggerTiming::InsteadOf
        } else {
            TriggerTiming::After
        };

        let mut events = Vec::new();
        for row in &rows {
            let event_type: &str = row.get::<&str, _>(2).unwrap_or("");
            if event_type.contains("INSERT") {
                events.push(TriggerEvent::Insert);
            }
            if event_type.contains("UPDATE") {
                events.push(TriggerEvent::Update);
            }
            if event_type.contains("DELETE") {
                events.push(TriggerEvent::Delete);
            }
        }
        if events.is_empty() {
            events.push(TriggerEvent::Insert);
        }

        let def_sql = "SELECT OBJECT_DEFINITION(OBJECT_ID(QUOTENAME(@P1) + '.' + QUOTENAME(@P2)))";
        let def_stream = conn
            .query(def_sql, &[&schema, &trigger_name])
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let def_rows = def_stream
            .into_first_result()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let definition: String = def_rows
            .first()
            .and_then(|r| r.get::<&str, _>(0))
            .unwrap_or("")
            .to_string();

        Ok(TriggerDefinition {
            name: trigger_name.to_string(),
            namespace: namespace.clone(),
            table_name: table_name.to_string(),
            timing,
            events,
            definition,
            enabled: !is_disabled,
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
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");

        let sql = format!(
            "DROP TRIGGER [{}].[{}]",
            schema.replace(']', "]]"),
            trigger_name.replace(']', "]]")
        );

        let start = Instant::now();
        conn.simple_query(&sql)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
            .into_results()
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

    async fn toggle_trigger(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
        table_name: &str,
        enable: bool,
    ) -> EngineResult<TriggerOperationResult> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");

        let action = if enable { "ENABLE" } else { "DISABLE" };
        let sql = format!(
            "{} TRIGGER [{}].[{}] ON [{}].[{}]",
            action,
            schema.replace(']', "]]"),
            trigger_name.replace(']', "]]"),
            schema.replace(']', "]]"),
            table_name.replace(']', "]]")
        );

        let start = Instant::now();
        conn.simple_query(&sql)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
            .into_results()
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
        let mssql_session = self.get_session(session).await?;
        let returns_rows = safety::returns_rows(self.driver_id(), query)
            .unwrap_or_else(|_| safety::is_select_prefix(query));

        let mut conn = mssql_session.statement_connection(query_id).await?;
        let start = Instant::now();
        let active = mssql_session.active_queries.start(query_id);
        let result = if returns_rows {
            active.run(execute_select(&mut conn, query, start)).await
        } else {
            if !writes_rows(query) {
                mssql_session.binary_columns.forget();
            }
            active.run(execute_dml(&mut conn, query, start)).await
        };
        drop(active);
        conn.settle(query, result).await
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
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;

        let returns_rows = safety::returns_rows(self.driver_id(), query)
            .unwrap_or_else(|_| safety::is_select_prefix(query));

        if !returns_rows {
            let result = self
                .execute_in_namespace(session, namespace, query, query_id)
                .await?;
            if !result.columns.is_empty() {
                let _ = sender.send(StreamEvent::Columns(result.columns)).await;
                let _ = sender.send(StreamEvent::RowBatch(result.rows)).await;
            }
            let _ = sender
                .send(StreamEvent::Done(result.affected_rows.unwrap_or(0)))
                .await;
            return Ok(());
        }

        let mut conn = mssql_session.statement_connection(query_id).await?;
        let active = mssql_session.active_queries.start(query_id);
        let result = active
            .run(stream_select_results(&mut conn, query, &sender))
            .await;
        drop(active);
        conn.settle(query, result).await
    }

    async fn query_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        options: TableQueryOptions,
    ) -> EngineResult<PaginatedQueryResult> {
        let mssql_session = self.get_session(session).await?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let mut options = options;
        if bytes::may_filter(&options.filters) {
            let binary = Self::binary_columns(&mssql_session, schema, table).await;
            bytes::restore_filters(&mut options.filters, &binary);
        }
        let active = options
            .query_id
            .map(|id| mssql_session.active_queries.start(id));
        let connection = || async {
            let conn = mssql_session.statement_connection(QueryId::new());
            match &active {
                Some(active) => active.run(conn).await,
                None => conn.await,
            }
        };
        let mut conn = connection().await?;
        let in_transaction = matches!(conn, StatementConnection::Transaction(_));
        let readable = ReadableColumns::of(&mut conn, schema, table).await;

        let table_ref = format!("{}.{}", Self::quote_ident(schema), Self::quote_ident(table));

        let page = options.effective_page();
        let page_size = options.effective_page_size();
        let fetch_size = options.fetch_size();
        let offset = options.offset();

        let start = Instant::now();

        let mut where_clauses: Vec<String> = Vec::new();

        if let Some(filters) = &options.filters {
            for filter in filters {
                let col = Self::quote_ident(&filter.column);
                let clause = match filter.operator {
                    FilterOperator::Eq => {
                        format!("{} = {}", col, format_filter_value(&filter.value))
                    }
                    FilterOperator::Neq => {
                        format!("{} != {}", col, format_filter_value(&filter.value))
                    }
                    FilterOperator::Gt => {
                        format!("{} > {}", col, format_filter_value(&filter.value))
                    }
                    FilterOperator::Gte => {
                        format!("{} >= {}", col, format_filter_value(&filter.value))
                    }
                    FilterOperator::Lt => {
                        format!("{} < {}", col, format_filter_value(&filter.value))
                    }
                    FilterOperator::Lte => {
                        format!("{} <= {}", col, format_filter_value(&filter.value))
                    }
                    FilterOperator::Like => {
                        // CAST to NVARCHAR so substring search works on every column
                        // type (numbers, booleans, dates…), not just text columns.
                        format!(
                            "CAST({} AS NVARCHAR(MAX)) LIKE {}",
                            col,
                            format_filter_value(&filter.value)
                        )
                    }
                    FilterOperator::IsNull => format!("{} IS NULL", col),
                    FilterOperator::IsNotNull => format!("{} IS NOT NULL", col),
                    FilterOperator::Regex => {
                        // SQL Server has no native POSIX regex without CLR — fall back to PATINDEX
                        // with the raw pattern so wildcards still work. Flags are server-side ignored.
                        let pattern = filter.value.as_text().ok_or_else(|| {
                            EngineError::syntax_error(
                                "regex operator requires a string value in 'value'",
                            )
                        })?;
                        format!(
                            "PATINDEX({}'%{}%', CAST({} AS NVARCHAR(MAX))) > 0",
                            unicode_prefix(pattern),
                            pattern.replace('\'', "''"),
                            col
                        )
                    }
                    FilterOperator::Text => {
                        // CONTAINS() requires a full-text catalog + index on the column; absence
                        // surfaces as a server error. UI must verify `index_type = fulltext` first.
                        let term = filter.value.as_text().ok_or_else(|| {
                            EngineError::syntax_error(
                                "text operator requires a string value in 'value'",
                            )
                        })?;
                        format!(
                            "CONTAINS({}, {}'\"{}\"')",
                            col,
                            unicode_prefix(term),
                            term.replace('\'', "''").replace('"', "\"\"")
                        )
                    }
                };
                where_clauses.push(clause);
            }
        }

        if let Some(search_term) = options.effective_search() {
            if let Some(scope) = options.effective_search_columns() {
                // Caller-supplied scope: no INFORMATION_SCHEMA round-trip.
                let pattern = options.search_pattern(search_term).replace('\'', "''");
                let prefix = unicode_prefix(&pattern);
                let anchored = options.effective_search_mode() == SearchMode::StartsWith;
                let search_clauses: Vec<String> = scope
                    .iter()
                    .map(|col| {
                        let col_ident = Self::quote_ident(col);
                        if anchored {
                            format!("{col_ident} LIKE {prefix}'{pattern}'")
                        } else {
                            format!("CAST({col_ident} AS NVARCHAR(MAX)) LIKE {prefix}'{pattern}'")
                        }
                    })
                    .collect();
                if !search_clauses.is_empty() {
                    where_clauses.push(format!("({})", search_clauses.join(" OR ")));
                }
            } else {
                let search_sql = "SELECT COLUMN_NAME, DATA_TYPE FROM INFORMATION_SCHEMA.COLUMNS \
                     WHERE TABLE_SCHEMA = @P1 AND TABLE_NAME = @P2";
                if let Ok(stream) = conn.query(search_sql, &[&schema, &table]).await {
                    if let Ok(col_rows) = stream.into_first_result().await {
                        let mut search_clauses: Vec<String> = Vec::new();
                        let escaped = search_term.replace('\'', "''");
                        let prefix = unicode_prefix(&escaped);
                        for row in &col_rows {
                            let col_name: &str = row.get::<&str, _>(0).unwrap_or("");
                            let dtype: &str = row.get::<&str, _>(1).unwrap_or("");
                            let upper = dtype.to_uppercase();
                            if upper.contains("BINARY") || upper.contains("IMAGE") {
                                continue;
                            }
                            let col_ident = Self::quote_ident(col_name);
                            if upper.contains("VARCHAR")
                                || upper.contains("CHAR")
                                || upper.contains("TEXT")
                                || upper.contains("NVARCHAR")
                                || upper.contains("NCHAR")
                                || upper.contains("NTEXT")
                            {
                                search_clauses
                                    .push(format!("{col_ident} LIKE {prefix}'%{escaped}%'"));
                            } else {
                                search_clauses.push(format!(
                                    "CAST({col_ident} AS NVARCHAR(MAX)) LIKE {prefix}'%{escaped}%'"
                                ));
                            }
                        }
                        if !search_clauses.is_empty() {
                            where_clauses.push(format!("({})", search_clauses.join(" OR ")));
                        }
                    }
                }
            }
        }

        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_clauses.join(" AND "))
        };

        let order_sql = if let Some(ref sort_col) = options.sort_column {
            let direction = match options.sort_direction.unwrap_or_default() {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            format!(
                " ORDER BY [q].{} {}",
                Self::quote_ident(sort_col),
                direction
            )
        } else {
            " ORDER BY (SELECT NULL)".to_string()
        };

        let total_rows = if options.wants_exact_total() {
            let count_sql = format!("SELECT COUNT_BIG(*) FROM {}{}", table_ref, where_sql);
            let aside = if in_transaction {
                drop(conn);
                let rows = read_aside(&mssql_session, &count_sql, active.as_ref()).await;
                conn = connection().await?;
                rows?
            } else {
                None
            };
            let rows = match aside {
                Some(rows) => rows,
                None => match read_rows(&mut conn, &count_sql, active.as_ref()).await {
                    Ok(rows) => rows,
                    Err(error) => return conn.settle(&count_sql, Err(error)).await,
                },
            };
            let total_rows = rows
                .first()
                .and_then(|row| row.get::<i64, _>(0))
                .unwrap_or(0);
            Some(total_rows.max(0) as u64)
        } else {
            None
        };

        // This driver inlines literals rather than binding, so the keyset
        // boundary is rendered through the same escaping as every filter value.
        let keyset = KeysetPlan::new(
            options.sort_column.as_deref(),
            matches!(options.sort_direction, Some(SortDirection::Desc)),
            options.effective_keyset_columns(),
        );
        let cursor_values = match (keyset.as_ref(), options.cursor.as_deref()) {
            (Some(plan), Some(encoded)) => plan.decode(encoded)?.values,
            _ => Vec::new(),
        };

        // Qualified, or a converted column would be sorted as the text it gives.
        let order_ident = |column: &str| format!("[q].{}", Self::quote_ident(column));
        let select = &readable.select;
        let data_sql = if let Some(plan) = keyset.as_ref() {
            let cursor_sql = if cursor_values.is_empty() {
                String::new()
            } else {
                plan.predicate(
                    &cursor_values,
                    |col| Self::quote_ident(col),
                    |index| format_filter_value(&cursor_values[index]),
                )
            };
            let data_where = match (where_sql.is_empty(), cursor_sql.is_empty()) {
                (_, true) => where_sql.clone(),
                (true, false) => format!(" WHERE {}", cursor_sql),
                (false, false) => format!("{} AND {}", where_sql, cursor_sql),
            };
            let order = plan.order_by(order_ident);
            match options.rows_to_skip() {
                0 => format!(
                    "SELECT TOP {fetch_size} {select} FROM {table_ref} AS [q] {data_where} \
                     ORDER BY {order}"
                ),
                skipped => format!(
                    "SELECT {select} FROM {table_ref} AS [q] {data_where} ORDER BY {order} \
                     OFFSET {skipped} ROWS FETCH NEXT {fetch_size} ROWS ONLY"
                ),
            }
        } else {
            format!(
                "SELECT {select} FROM {table_ref} AS [q]{where_sql}{order_sql} \
                 OFFSET {offset} ROWS FETCH NEXT {fetch_size} ROWS ONLY"
            )
        };

        let has_values = !where_sql.is_empty() || !cursor_values.is_empty();
        if in_transaction && has_values {
            // A value that does not fit its column would end the transaction.
            read_aside(&mssql_session, &data_sql, active.as_ref()).await?;
        }
        let data_rows = read_rows(&mut conn, &data_sql, active.as_ref()).await;
        let estimate = match &data_rows {
            Ok(_)
                if total_rows.is_none()
                    && options.wants_any_total()
                    && options.estimate_matches_scope() =>
            {
                Some(partition_row_estimate(&mut conn, schema, table).await)
            }
            _ => None,
        };
        let data_rows = conn.settle(&data_sql, data_rows).await?;

        let columns = if let Some(first) = data_rows.first() {
            get_column_info(first.columns())
        } else {
            Vec::new()
        };

        let rows: Vec<QRow> = data_rows.iter().map(convert_row).collect();
        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        let result = QueryResult {
            columns,
            rows,
            affected_rows: None,
            execution_time_ms,
        };

        let mut paginated =
            PaginatedQueryResult::from_optional_total(result, total_rows, page, page_size);

        if let Some(plan) = keyset.as_ref().filter(|_| options.keyset_applies()) {
            let next_cursor = paginated
                .has_more
                .then(|| {
                    let last = paginated.result.rows.last()?;
                    if readable.has_variant(options.sort_column.as_deref())
                        || (options.effective_keyset_columns().into_iter().flatten())
                            .any(|key| readable.has_variant(Some(key)))
                    {
                        return None;
                    }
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

        if let Some(estimate) = estimate {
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
        let schema = (foreign_key.referenced_schema.as_deref())
            .or(namespace.schema.as_deref())
            .unwrap_or("dbo");
        let limit = limit.max(1).min(50);
        let mssql_session = self.get_session(session).await?;
        let table = &foreign_key.referenced_table;
        let binary = Self::binary_columns(&mssql_session, schema, table).await;
        let value = bytes::restore_key(value, &foreign_key.referenced_column, &binary);
        let value_sql = format_filter_value(&value);
        let mut conn = mssql_session.statement_connection(QueryId::new()).await?;
        let select = ReadableColumns::of(&mut conn, schema, table).await.select;
        let query = with_iso_dates(format!(
            "SELECT TOP {limit} {select} FROM {}.{} WHERE {} = {value_sql}",
            Self::quote_ident(schema),
            Self::quote_ident(table),
            Self::quote_ident(&foreign_key.referenced_column),
        ));
        let result = execute_select(&mut conn, &query, Instant::now()).await;
        conn.settle(&query, result).await
    }

    async fn create_database(
        &self,
        session: SessionId,
        name: &str,
        _options: Option<Value>,
    ) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;

        let sql = format!("CREATE SCHEMA {}", Self::quote_ident(name));
        conn.simple_query(&sql)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
            .into_results()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(())
    }

    async fn drop_database(&self, session: SessionId, name: &str) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;
        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;

        let sql = format!("DROP SCHEMA {}", Self::quote_ident(name));
        conn.simple_query(&sql)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
            .into_results()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        Ok(())
    }

    async fn begin_transaction(&self, session: SessionId) -> EngineResult<()> {
        self.begin_transaction_with(session, "BEGIN TRANSACTION")
            .await
    }

    async fn begin_transaction_with(
        &self,
        session: SessionId,
        statement: &str,
    ) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;
        let mut tx = mssql_session.transaction_conn.lock().await;

        if tx.is_some() {
            return Err(EngineError::transaction_error(
                "A transaction is already active on this session",
            ));
        }

        // bb8 pool may route subsequent queries to a different connection — open a dedicated
        // raw connection so the entire transaction stays pinned to the same session.
        let mut conn = Self::connect_raw(&mssql_session.config)
            .await
            .map_err(|e| {
                EngineError::connection_failed(format!(
                    "Failed to acquire dedicated connection for transaction: {e}"
                ))
            })?;

        conn.simple_query(statement)
            .await
            .map_err(|e| EngineError::execution_error(format!("Failed to begin transaction: {e}")))?
            .into_results()
            .await
            .map_err(|e| {
                EngineError::execution_error(format!("Failed to begin transaction: {e}"))
            })?;

        *tx = Some(conn);

        Ok(())
    }

    async fn pin_connection(
        &self,
        session: SessionId,
        _namespace: Option<&Namespace>,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        let mssql_session = self.get_session(session).await?;
        if mssql_session.transaction_conn.lock().await.is_some() {
            return Ok(false);
        }
        let conn = Self::connect_raw(&mssql_session.config)
            .await
            .map_err(|e| {
                EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
            })?;
        mssql_session.pinned.insert(query_id, conn);
        Ok(true)
    }

    async fn release_connection(
        &self,
        session: SessionId,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        let mssql_session = self.get_session(session).await?;
        let Some(mut conn) = mssql_session.pinned.remove(query_id).await else {
            return Ok(false);
        };
        let rolled_back = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let rows = conn
                .simple_query("SELECT @@TRANCOUNT; IF @@TRANCOUNT > 0 ROLLBACK")
                .await
                .ok()?
                .into_first_result()
                .await
                .ok()?;
            rows.first().and_then(|row| row.get::<i32, _>(0))
        })
        .await;
        // Closing the connection, which happens here, ends its transaction too.
        Ok(matches!(rolled_back, Ok(Some(count)) if count > 0))
    }

    async fn has_open_transaction(&self, session: SessionId) -> Option<bool> {
        let mssql_session = self.get_session(session).await.ok()?;
        Some(is_open(&mssql_session.transaction_conn).await)
    }

    async fn commit(&self, session: SessionId) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;
        let mut tx = mssql_session.transaction_conn.lock().await;

        let mut conn = tx
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to commit"))?;

        conn.simple_query("COMMIT")
            .await
            .map_err(|e| EngineError::execution_error(format!("Failed to commit: {e}")))?
            .into_results()
            .await
            .map_err(|e| EngineError::execution_error(format!("Failed to commit: {e}")))?;

        Ok(())
    }

    async fn rollback(&self, session: SessionId) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;
        let mut tx = mssql_session.transaction_conn.lock().await;

        let mut conn = tx
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to rollback"))?;

        let result = match conn.simple_query("ROLLBACK").await {
            Ok(stream) => stream.into_results().await.map(drop),
            Err(error) => Err(error),
        };
        // `cancel` kills the connection. The server rolls back when it closes,
        // which happens here.
        if let Err(error) = result {
            tracing::debug!(%error, "The transaction connection was already lost");
        }
        Ok(())
    }

    fn supports_transactions(&self) -> bool {
        !matches!(self.flavor, SqlServerFlavor::Synapse)
    }

    async fn insert_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        let data = &*self.restore_bytes(session, namespace, table, data).await?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let table_ref = format!("{}.{}", Self::quote_ident(schema), Self::quote_ident(table));

        let mut keys: Vec<&String> = data.columns.keys().collect();
        keys.sort();

        let sql = if keys.is_empty() {
            format!("INSERT INTO {} DEFAULT VALUES", table_ref)
        } else {
            let cols_str = keys
                .iter()
                .map(|k| Self::quote_ident(k))
                .collect::<Vec<_>>()
                .join(", ");
            let vals_str = keys
                .iter()
                .map(|k| format_filter_value(data.columns.get(*k).unwrap()))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "INSERT INTO {} ({}) VALUES ({})",
                table_ref, cols_str, vals_str
            )
        };

        self.write_row(session, &sql).await
    }

    async fn update_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for update operations".to_string(),
            ));
        }
        if data.columns.is_empty() {
            return Ok(QueryResult::with_affected_rows(0, 0.0));
        }

        let primary_key = &*self
            .restore_bytes(session, namespace, table, primary_key)
            .await?;
        let data = &*self.restore_bytes(session, namespace, table, data).await?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let table_ref = format!("{}.{}", Self::quote_ident(schema), Self::quote_ident(table));

        let set_clauses: Vec<String> = data
            .columns
            .iter()
            .map(|(col, val)| format!("{} = {}", Self::quote_ident(col), format_filter_value(val)))
            .collect();

        let where_clauses: Vec<String> = primary_key
            .columns
            .iter()
            .map(|(col, val)| format!("{} = {}", Self::quote_ident(col), format_filter_value(val)))
            .collect();

        let sql = format!(
            "UPDATE {} SET {} WHERE {}",
            table_ref,
            set_clauses.join(", "),
            where_clauses.join(" AND ")
        );

        self.write_row(session, &sql).await
    }

    async fn delete_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
    ) -> EngineResult<QueryResult> {
        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for delete operations".to_string(),
            ));
        }

        let primary_key = &*self
            .restore_bytes(session, namespace, table, primary_key)
            .await?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let table_ref = format!("{}.{}", Self::quote_ident(schema), Self::quote_ident(table));

        let where_clauses: Vec<String> = primary_key
            .columns
            .iter()
            .map(|(col, val)| format!("{} = {}", Self::quote_ident(col), format_filter_value(val)))
            .collect();

        let sql = format!(
            "DELETE FROM {} WHERE {}",
            table_ref,
            where_clauses.join(" AND ")
        );

        self.write_row(session, &sql).await
    }

    fn supports_mutations(&self) -> bool {
        !matches!(self.flavor, SqlServerFlavor::Synapse)
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_explain(&self) -> bool {
        true
    }

    async fn cancel(&self, session: SessionId, query_id: Option<QueryId>) -> EngineResult<()> {
        let mssql_session = self.get_session(session).await?;

        // Between two statements of a script, the next one will not start.
        let is_script = mssql_session.pinned.cancel(query_id);
        if mssql_session.active_queries.stop(query_id) || is_script {
            return Ok(());
        }
        Err(EngineError::execution_error(match query_id {
            Some(_) => "Query not found or already completed",
            None => "No active queries to cancel",
        }))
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

    fn supports_maintenance(&self) -> bool {
        !matches!(self.flavor, SqlServerFlavor::Synapse)
    }

    async fn list_maintenance_operations(
        &self,
        _session: SessionId,
        _namespace: &Namespace,
        _table: &str,
    ) -> EngineResult<Vec<MaintenanceOperationInfo>> {
        Ok(vec![
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::RebuildIndexes,
                is_heavy: true,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::UpdateStatistics,
                is_heavy: false,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Check,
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
        let mssql_session = self.get_session(session).await?;
        let schema = namespace.schema.as_deref().unwrap_or("dbo");
        let qualified_table = format!("{}.{}", Self::quote_ident(schema), Self::quote_ident(table));

        let sql = match request.operation {
            MaintenanceOperationType::RebuildIndexes => {
                format!("ALTER INDEX ALL ON {qualified_table} REBUILD")
            }
            MaintenanceOperationType::UpdateStatistics => {
                format!("UPDATE STATISTICS {qualified_table}")
            }
            MaintenanceOperationType::Check => {
                format!(
                    "DBCC CHECKTABLE('{}.{}')",
                    schema.replace('\'', "''"),
                    table.replace('\'', "''")
                )
            }
            _ => {
                return Err(EngineError::not_supported(
                    "Operation not supported for SQL Server",
                ));
            }
        };

        let start = Instant::now();

        let mut conn = mssql_session.pool.get().await.map_err(|e| {
            EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
        })?;

        let stream = conn
            .simple_query(&sql)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let _results = stream
            .into_results()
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

async fn stream_select_results(
    conn: &mut MssqlClient,
    query: &str,
    sender: &StreamSender,
) -> EngineResult<()> {
    let stream = conn
        .simple_query(terminated(query))
        .await
        .map_err(|e| classify_error(e.to_string()))?;

    let result_set = stream
        .into_first_result()
        .await
        .map_err(|e| classify_error(e.to_string()))?;

    if let Some(first_row) = result_set.first() {
        let columns = get_column_info(first_row.columns());
        if sender.send(StreamEvent::Columns(columns)).await.is_err() {
            return Ok(());
        }
    }

    let row_count = result_set.len() as u64;
    let mut batch = Vec::with_capacity(500);

    for row in &result_set {
        let qrow = convert_row(row);
        batch.push(qrow);
        if batch.len() >= 500 {
            if sender
                .send(StreamEvent::RowBatch(std::mem::replace(
                    &mut batch,
                    Vec::with_capacity(500),
                )))
                .await
                .is_err()
            {
                return Ok(());
            }
        }
    }
    if !batch.is_empty() {
        let _ = sender.send(StreamEvent::RowBatch(batch)).await;
    }

    let _ = sender.send(StreamEvent::Done(row_count)).await;
    Ok(())
}

/// `MERGE` is refused without the semicolon that a split script has lost.
fn terminated(sql: &str) -> String {
    format!("{sql}\n;")
}

async fn execute_select(
    conn: &mut MssqlClient,
    sql: &str,
    start: Instant,
) -> EngineResult<QueryResult> {
    let stream = conn
        .simple_query(terminated(sql))
        .await
        .map_err(|e| classify_error(e.to_string()))?;

    let result_set = stream
        .into_first_result()
        .await
        .map_err(|e| classify_error(e.to_string()))?;

    let columns = if let Some(first) = result_set.first() {
        get_column_info(first.columns())
    } else {
        Vec::new()
    };

    let rows: Vec<QRow> = result_set.iter().map(convert_row).collect();
    let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

    Ok(QueryResult {
        columns,
        rows,
        affected_rows: None,
        execution_time_ms,
    })
}

/// Whether `sql` starts with a statement that writes rows, whatever comments and
/// common table expressions come before it.
fn writes_rows(sql: &str) -> bool {
    let mut rest = sql.trim_start_matches(|c: char| c.is_whitespace() || c == ';');
    loop {
        let after = if rest.starts_with("--") {
            rest.split_once('\n').map(|(_, after)| after)
        } else if rest.starts_with("/*") {
            rest.split_once("*/").map(|(_, after)| after)
        } else {
            break;
        };
        rest = after
            .unwrap_or_default()
            .trim_start_matches(|c: char| c.is_whitespace() || c == ';');
    }
    let end = rest.find(|c: char| !c.is_ascii_alphabetic());
    let word = &rest[..end.unwrap_or(rest.len())];
    ["INSERT", "UPDATE", "DELETE", "MERGE", "WITH"]
        .iter()
        .any(|head| word.eq_ignore_ascii_case(head))
}

/// Runs a statement that is not a query. Tiberius drops the counts that the
/// server sends with each statement, so a write asks for its own.
async fn execute_dml(
    conn: &mut MssqlClient,
    sql: &str,
    start: Instant,
) -> EngineResult<QueryResult> {
    if writes_rows(sql) {
        send_write(conn, &counting_rows(sql), true, start).await
    } else {
        send_write(conn, sql, false, start).await
    }
}

fn counting_rows(sql: &str) -> String {
    format!("{sql}\n;SELECT ROWCOUNT_BIG()")
}

async fn send_write(
    conn: &mut MssqlClient,
    batch: &str,
    is_counted: bool,
    start: Instant,
) -> EngineResult<QueryResult> {
    let stream = conn
        .simple_query(batch)
        .await
        .map_err(|e| classify_error(e.to_string()))?;

    let mut results = stream
        .into_results()
        .await
        .map_err(|e| classify_error(e.to_string()))?;

    let count: Option<i64> = is_counted
        .then(|| results.pop())
        .flatten()
        .and_then(|rows| rows.first()?.try_get(0).ok()?);
    let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
    let affected = count.map_or(0, |count| count.max(0) as u64);

    // `OUTPUT` and procedures answer with rows.
    let shown = results.into_iter().find(|rows| !rows.is_empty());
    Ok(QueryResult {
        columns: shown
            .iter()
            .flat_map(|rows| get_column_info(rows[0].columns()))
            .collect(),
        rows: shown.iter().flatten().map(convert_row).collect(),
        ..QueryResult::with_affected_rows(affected, execution_time_ms)
    })
}

async fn read_rows(
    conn: &mut MssqlClient,
    sql: &str,
    active: Option<&ActiveQuery<'_>>,
) -> EngineResult<Vec<tiberius::Row>> {
    let sql = with_iso_dates(sql.to_string());
    let rows = async {
        let stream = conn
            .simple_query(&sql)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        stream
            .into_first_result()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))
    };
    match active {
        Some(active) => active.run(rows).await,
        None => rows.await,
    }
}

/// Reads outside the transaction of the session, which neither an error nor a
/// cancellation can then end. It sees what the transaction has written, but for
/// the tables it holds whole, such as a new one: `None`.
async fn read_aside(
    session: &SqlServerSession,
    sql: &str,
    active: Option<&ActiveQuery<'_>>,
) -> EngineResult<Option<Vec<tiberius::Row>>> {
    let conn = session.pool.get().await.map_err(|e| {
        EngineError::connection_failed(format!("Failed to acquire connection: {e}"))
    })?;
    let mut conn = StatementConnection::Pooled(conn);
    // The settings end with the batch. The one inside is compiled, which waits for
    // locks too, once they apply.
    let nested = |sql: &str| format!("EXEC sys.sp_executesql N'{}'", sql.replace('\'', "''"));
    let sql = nested(&format!(
        "SET LOCK_TIMEOUT 2000; SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED; {}",
        nested(&with_iso_dates(sql.to_string()))
    ));
    match read_rows(&mut conn, &sql, active).await {
        Err(error) if error.to_string().contains("code: 1222,") => Ok(None),
        rows => rows.map(Some),
    }
}

/// `datetime` reads `2024-03-05` in the order that the language of the login
/// gives to its dates. The setting ends with the batch of `sp_executesql`.
fn with_iso_dates(sql: String) -> String {
    let is_date = |text: &str| {
        let text = text.as_bytes();
        text.len() >= 10
            && text[..10].iter().enumerate().all(|(index, byte)| {
                if matches!(index, 4 | 7) {
                    *byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            })
    };
    if !sql
        .match_indices("N'")
        .any(|(at, _)| is_date(&sql[at + 2..]))
    {
        return sql;
    }
    format!(
        "EXEC sys.sp_executesql N'SET DATEFORMAT ymd; {}'",
        sql.replace('\'', "''")
    )
}

/// Only where it changes something: a `varchar` index does not serve a Unicode
/// comparison.
fn unicode_prefix(text: &str) -> &'static str {
    if text.is_ascii() { "" } else { "N" }
}

/// What to select from a table so that each of its columns can be read.
struct ReadableColumns {
    select: String,
    variants: Vec<String>,
}

impl ReadableColumns {
    async fn of(conn: &mut MssqlClient, schema: &str, table: &str) -> Self {
        let columns = Self::to_convert(conn, schema, table).await;
        let columns = columns.unwrap_or_default();
        if columns.is_empty() {
            return Self {
                select: "*".to_string(),
                variants: Vec::new(),
            };
        }
        let select = columns.iter().map(|(name, data_type)| {
            let column = SqlServerDriver::quote_ident(name);
            match data_type.as_str() {
                "sql_variant" => format!(
                    "CASE \
                     WHEN CAST(SQL_VARIANT_PROPERTY({column}, 'BaseType') AS SYSNAME) \
                     IN ('binary', 'varbinary') \
                     THEN CONVERT(NVARCHAR(MAX), CONVERT(VARBINARY(8000), {column}), 1) \
                     WHEN CAST(SQL_VARIANT_PROPERTY({column}, 'BaseType') AS SYSNAME) \
                     IN ('date', 'time', 'datetime', 'datetime2', 'datetimeoffset', 'smalldatetime') \
                     THEN CONVERT(NVARCHAR(MAX), {column}, 121) \
                     ELSE CAST({column} AS NVARCHAR(MAX)) END AS {column}"
                ),
                // Read as a double by the client.
                "money" => format!("CAST({column} AS DECIMAL(19, 4)) AS {column}"),
                "assembly" => format!("{column}.ToString() AS {column}"),
                _ => column,
            }
        });
        Self {
            select: select.collect::<Vec<_>>().join(", "),
            variants: columns
                .iter()
                .filter(|(_, data_type)| data_type == "sql_variant")
                .map(|(name, _)| name.clone())
                .collect(),
        }
    }

    /// Every column of the table with its type, or none when `*` does.
    async fn to_convert(
        conn: &mut MssqlClient,
        schema: &str,
        table: &str,
    ) -> Option<Vec<(String, String)>> {
        let object = format!(
            "{}.{}",
            SqlServerDriver::quote_ident(schema),
            SqlServerDriver::quote_ident(table)
        );
        let sql = "SELECT c.name, CASE WHEN t.is_assembly_type = 1 THEN 'assembly' \
                   ELSE TYPE_NAME(c.system_type_id) END \
                   FROM sys.columns c JOIN sys.types t ON t.user_type_id = c.user_type_id \
                   WHERE c.object_id = OBJECT_ID(@P1) \
                   AND ISNULL(COLUMNPROPERTY(c.object_id, c.name, 'IsHidden'), 0) = 0 \
                   ORDER BY c.column_id";
        let rows = conn.query(sql, &[&object]).await.ok()?;
        let rows = rows.into_first_result().await.ok()?;
        let columns: Vec<(String, String)> = rows
            .iter()
            .filter_map(|row| {
                let name = row.try_get::<&str, _>(0).ok()??;
                let data_type = row.try_get::<&str, _>(1).ok()?.unwrap_or_default();
                Some((name.to_string(), data_type.to_string()))
            })
            .collect();
        columns
            .iter()
            .any(|(_, data_type)| {
                matches!(data_type.as_str(), "assembly" | "sql_variant" | "money")
            })
            .then_some(columns)
    }

    fn has_variant(&self, column: Option<&str>) -> bool {
        self.variants
            .iter()
            .any(|name| Some(name.as_str()) == column)
    }
}

/// Row count maintained by the storage engine per partition. Cheap, but it
/// lags behind writes, so it is only ever reported as an estimate.
async fn partition_row_estimate(conn: &mut MssqlClient, schema: &str, table: &str) -> Option<u64> {
    let sql = format!(
        "SELECT SUM(p.row_count) FROM sys.dm_db_partition_stats p \
         JOIN sys.objects o ON o.object_id = p.object_id \
         JOIN sys.schemas s ON s.schema_id = o.schema_id \
         WHERE s.name = N'{}' AND o.name = N'{}' AND p.index_id IN (0, 1)",
        schema.replace('\'', "''"),
        table.replace('\'', "''")
    );
    let rows = conn
        .simple_query(&sql)
        .await
        .ok()?
        .into_first_result()
        .await
        .ok()?;
    let value: Option<i64> = rows.first().and_then(|row| row.get(0));
    value.filter(|count| *count >= 0).map(|count| count as u64)
}

/// Format a Value as a SQL literal for inline queries.
fn format_filter_value(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            // A literal has 38 digits at most without an exponent.
            let plain = f.to_string();
            if plain.len() > 38 {
                format!("{f:e}")
            } else {
                plain
            }
        }
        Value::Text(s) => format!("N'{}'", s.replace('\'', "''")),
        Value::Bytes(b) => {
            let hex: String = b.iter().map(|byte| format!("{:02X}", byte)).collect();
            format!("0x{}", hex)
        }
        Value::Json(j) => format!("N'{}'", j.to_string().replace('\'', "''")),
        Value::Array(arr) => {
            let json = serde_json::to_string(arr).unwrap_or_else(|_| "[]".to_string());
            format!("N'{}'", json.replace('\'', "''"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_times_keep_every_digit() {
        assert_eq!(decimal_text(-5, 3), "-0.005");
        assert_eq!(decimal_text(0, 2), "0.00");
        assert_eq!(decimal_text(120, 0), "120");
        assert_eq!(
            decimal_text(i128::from(i64::MAX) * 100, 4),
            "92233720368547758.0700"
        );
        let fraction = |nanos| {
            let time = chrono::NaiveTime::from_hms_nano_opt(1, 2, 3, nanos).unwrap();
            fraction_text(&time)
        };
        assert_eq!(fraction(0), "");
        assert_eq!(fraction(500_000_000), ".500");
        assert_eq!(fraction(1_000), ".000001");
        assert_eq!(fraction(100), ".0000001");
    }

    #[test]
    fn dates_are_read_year_first() {
        let plain = "SELECT * FROM [t] WHERE [name] = N'it''s 2024-03-05'";
        assert_eq!(with_iso_dates(plain.into()), plain);
        assert_eq!(
            with_iso_dates("UPDATE [t] SET [d] = N'2024-03-05'".into()),
            "EXEC sys.sp_executesql \
             N'SET DATEFORMAT ymd; UPDATE [t] SET [d] = N''2024-03-05'''"
        );
    }

    #[test]
    fn test_quote_ident() {
        assert_eq!(SqlServerDriver::quote_ident("table"), "[table]");
        assert_eq!(SqlServerDriver::quote_ident("my]table"), "[my]]table]");
        assert_eq!(SqlServerDriver::quote_ident("dbo"), "[dbo]");
    }

    #[test]
    fn azure_flavors_force_tls_and_use_safe_capabilities() {
        let sql_server = SqlServerDriver::new();
        let azure = SqlServerDriver::azure_sql();
        let synapse = SqlServerDriver::synapse();
        let config = base_config();

        assert_eq!(azure.driver_id(), "azuresql");
        assert_eq!(azure.driver_name(), "Azure SQL");
        assert_eq!(synapse.driver_id(), "synapse");
        assert_eq!(synapse.driver_name(), "Azure Synapse");
        assert!(azure.connection_config(&config).ssl);
        assert!(synapse.connection_config(&config).ssl);
        assert!(!sql_server.connection_config(&config).ssl);
        assert_eq!(
            azure.connection_config(&config).ssl_mode.as_deref(),
            Some("verify-full"),
            "forcing TLS without verification would accept any certificate"
        );
        assert_eq!(
            synapse.connection_config(&config).ssl_mode.as_deref(),
            Some("verify-full")
        );
        assert!(sql_server.connection_config(&config).ssl_mode.is_none());

        let explicit = ConnectionConfig {
            ssl: true,
            ssl_mode: Some("accept_new".to_string()),
            ..config.clone()
        };
        assert_eq!(
            azure.connection_config(&explicit).ssl_mode.as_deref(),
            Some("accept_new"),
            "an explicit mode is the user's call and must survive"
        );
        assert_eq!(azure.capabilities(), sql_server.capabilities());
        assert!(!synapse.supports_transactions());
        assert!(!synapse.supports_mutations());
        assert!(!synapse.supports_triggers());
        assert!(!synapse.supports_maintenance());
    }

    #[test]
    fn test_format_filter_value() {
        assert_eq!(format_filter_value(&Value::Null), "NULL");
        assert_eq!(format_filter_value(&Value::Bool(true)), "1");
        assert_eq!(format_filter_value(&Value::Bool(false)), "0");
        assert_eq!(format_filter_value(&Value::Int(42)), "42");
        assert_eq!(format_filter_value(&Value::Float(3.14)), "3.14");
        assert_eq!(
            format_filter_value(&Value::Text("hello".to_string())),
            "N'hello'"
        );
        assert_eq!(
            format_filter_value(&Value::Text("it's".to_string())),
            "N'it''s'"
        );
        assert_eq!(format_filter_value(&Value::Float(0.5)), "0.5");
        assert_eq!(format_filter_value(&Value::Float(3.3e300)), "3.3e300");
    }

    fn base_config() -> ConnectionConfig {
        ConnectionConfig {
            options: Default::default(),
            driver: "sqlserver".to_string(),
            host: "localhost".to_string(),
            port: 1433,
            username: "sa".to_string(),
            password: "MyPassword123!".to_string(),
            database: Some("testdb".to_string()),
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
        }
    }

    #[test]
    fn test_build_config() {
        let config = base_config();
        let tib_config = SqlServerDriver::build_config(&config);
        assert!(tib_config.is_ok());
    }

    #[test]
    fn build_config_accepts_legacy_none_auth_mode() {
        let mut config = base_config();
        config.mssql_auth = None;
        assert!(SqlServerDriver::build_config(&config).is_ok());
    }

    #[test]
    fn build_config_accepts_explicit_sql_password() {
        let mut config = base_config();
        config.mssql_auth = Some(MssqlAuthMode::SqlPassword);
        assert!(SqlServerDriver::build_config(&config).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn build_config_accepts_windows_ntlm_with_domain_user() {
        let mut config = base_config();
        config.username = "CORP\\jdoe".to_string();
        config.mssql_auth = Some(MssqlAuthMode::WindowsNtlm);
        assert!(SqlServerDriver::build_config(&config).is_ok());
    }

    #[test]
    fn build_config_rejects_windows_ntlm_with_empty_username() {
        let mut config = base_config();
        config.username = "   ".to_string();
        config.mssql_auth = Some(MssqlAuthMode::WindowsNtlm);
        let err = SqlServerDriver::build_config(&config).expect_err("must reject empty user");
        assert!(err.to_string().contains("DOMAIN"));
    }

    #[cfg(not(windows))]
    #[test]
    fn build_config_rejects_windows_ntlm_on_non_windows_hosts() {
        let mut config = base_config();
        config.username = "CORP\\jdoe".to_string();
        config.mssql_auth = Some(MssqlAuthMode::WindowsNtlm);
        let err = SqlServerDriver::build_config(&config)
            .expect_err("must reject NTLM on non-Windows hosts");
        assert!(err.to_string().contains("Windows"));
    }

    #[test]
    fn build_config_accepts_windows_integrated_without_credentials() {
        // Integrated auth uses the current OS session — username/password are ignored.
        // Windows: SSPI. Unix: Kerberos ticket (kinit). Either way, build_config
        // should not require credentials and must produce a valid tiberius Config.
        let mut config = base_config();
        config.username = String::new();
        config.password = String::new();
        config.mssql_auth = Some(MssqlAuthMode::WindowsIntegrated);
        assert!(SqlServerDriver::build_config(&config).is_ok());
    }
}
