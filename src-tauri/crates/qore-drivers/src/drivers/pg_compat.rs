// SPDX-License-Identifier: Apache-2.0

//! Shared PostgreSQL-compatible driver logic
//!
//! This module provides reusable building blocks for any database that speaks
//! the PostgreSQL wire protocol (PostgreSQL, CockroachDB, etc.).
//! It is intentionally NOT a full DataEngine implementation — each concrete
//! driver still implements the trait and calls into these helpers, choosing
//! which queries and behaviours to override.

use std::collections::HashMap;
use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use futures::StreamExt;
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgRow, PgTypeInfo, Postgres};
use sqlx::{ConnectOptions, Connection, Executor, PgConnection, Row, SqlSafeStr, Statement};
use tokio::sync::{Mutex, RwLock};

use crate::drivers::pg_binary::{self, DecodeContext};
use crate::drivers::postgres_utils::{
    column_types, columns_and_rows, convert_row, get_column_info, load_decode_context,
    pg_error_message,
};
use crate::pinned::{GuardedConnection, PinnedConnections, StatementConnection, is_open};
use qore_core::cursor::{KeysetPlan, NullOrder};
use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::{StreamEvent, StreamSender};
use qore_core::types::{
    CancelSupport, Collection, CollectionList, CollectionListOptions, CollectionType, ColumnInfo,
    ConnectionConfig, FilterOperator, ForeignKey, MaintenanceMessage, MaintenanceMessageLevel,
    MaintenanceOperationInfo, MaintenanceOperationType, MaintenanceRequest, MaintenanceResult,
    Namespace, PaginatedQueryResult, QueryId, QueryResult, Routine, RoutineDefinition, RoutineList,
    RoutineListOptions, RoutineOperationResult, RoutineType, RowData, RowInsertResult, SearchMode,
    SessionId, SortDirection, TableColumn, TableIndex, TableQueryOptions, TableSchema, Trigger,
    TriggerDefinition, TriggerEvent, TriggerList, TriggerListOptions, TriggerOperationResult,
    TriggerTiming, TruncateAllResult, Value,
};
use qore_sql::safety::{self, TransactionControl};

pub(super) mod capture_read;
mod describe;
pub(super) mod hypertables;
mod params;

pub use describe::describe_table_core;

use params::{ColumnTypes, Params};

// Session

/// A session backed by a PgPool (works for any PG-compatible database).
pub struct PgCompatSession {
    pub pool: PgPool,
    pub transaction_conn: Mutex<Option<PoolConnection<Postgres>>>,
    pub active_queries: Mutex<HashMap<QueryId, i32>>,
    pinned: PinnedConnections<PoolConnection<Postgres>>,
    read_only: AtomicBool,
    transaction_failed: AtomicBool,
}

impl PgCompatSession {
    pub fn new(pool: PgPool, read_only: bool) -> Self {
        Self {
            pool,
            transaction_conn: Mutex::new(None),
            active_queries: Mutex::new(HashMap::new()),
            pinned: PinnedConnections::default(),
            read_only: AtomicBool::new(read_only),
            transaction_failed: AtomicBool::new(false),
        }
    }

    fn ensure_transaction_usable(&self) -> EngineResult<()> {
        if self.transaction_failed.load(Ordering::Acquire) {
            return Err(EngineError::transaction_error(
                "Transaction connection was lost; finish the transaction before issuing further commands",
            ));
        }
        Ok(())
    }

    async fn lock_transaction(
        &self,
    ) -> EngineResult<tokio::sync::MutexGuard<'_, Option<PoolConnection<Postgres>>>> {
        let transaction = self.transaction_conn.lock().await;
        // A caller may have looked up the session before recovery failed while
        // waiting for this lock. Recheck before falling back to the pool.
        self.ensure_transaction_usable()?;
        Ok(transaction)
    }

    fn is_read_only(&self) -> bool {
        self.read_only.load(Ordering::Acquire)
    }

    async fn acquire(&self) -> EngineResult<PoolConnection<Postgres>> {
        self.pool
            .acquire()
            .await
            .map_err(|e| EngineError::connection_failed(pg_error_message(&e)))
    }

    /// Never waits for the statement to cancel to give its connection back.
    pub(super) async fn spare_connection(
        &self,
    ) -> EngineResult<Box<dyn DerefMut<Target = PgConnection> + Send>> {
        if let Some(idle) = self.pool.try_acquire() {
            return Ok(Box::new(idle));
        }
        let own = self.pool.connect_options().connect().await;
        own.map(|conn| Box::new(Box::new(conn)) as Box<_>)
            .map_err(|e| EngineError::connection_failed(pg_error_message(&e)))
    }

    async fn statement_connection(
        &self,
        query_id: QueryId,
    ) -> EngineResult<StatementConnection<'_, PoolConnection<Postgres>>> {
        if let Some(pinned) = self.pinned.get(query_id).await? {
            return Ok(StatementConnection::Pinned(pinned));
        }
        let transaction = self.lock_transaction().await?;
        if transaction.is_some() {
            return Ok(StatementConnection::Transaction(transaction));
        }
        drop(transaction);
        Ok(StatementConnection::Pooled(self.acquire().await?))
    }

    /// The connection of the open transaction, or one of the pool's.
    async fn connection(&self) -> EngineResult<SessionConnection<'_>> {
        let transaction = self.lock_transaction().await?;
        let pooled = match *transaction {
            Some(_) => None,
            None => Some(self.acquire().await?),
        };
        Ok(SessionConnection {
            transaction,
            pooled,
        })
    }
}

/// Holds the transaction lock in both cases, so that no transaction opens
/// between the statements that share this connection.
struct SessionConnection<'a> {
    transaction: tokio::sync::MutexGuard<'a, Option<PoolConnection<Postgres>>>,
    pooled: Option<PoolConnection<Postgres>>,
}

impl std::ops::Deref for SessionConnection<'_> {
    type Target = PgConnection;

    fn deref(&self) -> &PgConnection {
        self.transaction
            .as_ref()
            .or(self.pooled.as_ref())
            .expect("a session connection is one or the other")
    }
}

impl std::ops::DerefMut for SessionConnection<'_> {
    fn deref_mut(&mut self) -> &mut PgConnection {
        self.transaction
            .as_mut()
            .or(self.pooled.as_mut())
            .expect("a session connection is one or the other")
    }
}

/// Convenience alias — drivers keep a map of these.
pub type SessionMap = Arc<RwLock<HashMap<SessionId, Arc<PgCompatSession>>>>;

pub fn new_session_map() -> SessionMap {
    Arc::new(RwLock::new(HashMap::new()))
}

// Pool and connection helpers

pub async fn create_pg_pool(
    conn_str: &str,
    max_connections: u32,
    min_connections: u32,
    acquire_timeout_secs: u64,
    classify_auth_error: bool,
    run_test_query: bool,
) -> EngineResult<PgPool> {
    let options = connect_options(conn_str, std::env::var_os("PGHOSTADDR").is_some()).await?;
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .min_connections(min_connections)
        .acquire_timeout(std::time::Duration::from_secs(acquire_timeout_secs))
        .connect_with(options)
        .await
        .map_err(|e| {
            let msg = pg_error_message(&e);
            if classify_auth_error && msg.contains("password authentication failed") {
                EngineError::auth_failed(msg)
            } else {
                EngineError::connection_failed(msg)
            }
        })?;

    if run_test_query {
        sqlx::query("SELECT 1")
            .execute(&pool)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
    }

    Ok(pool)
}

/// `PGHOSTADDR` in the environment would win over the host of the connection, and
/// the client has no way to ignore it but to be given an address.
async fn connect_options(conn_str: &str, has_hostaddr: bool) -> EngineResult<PgConnectOptions> {
    let failed = |e: &dyn std::fmt::Display| EngineError::connection_failed(e.to_string());
    let options: PgConnectOptions = conn_str.parse().map_err(|e: sqlx::Error| failed(&e))?;
    if !has_hostaddr || conn_str.contains("hostaddr=") {
        return Ok(options);
    }
    let host = options.get_host().trim_matches(['[', ']']).to_string();
    let address = tokio::net::lookup_host((host.as_str(), options.get_port()))
        .await
        .map_err(|e| failed(&e))?
        .next()
        .ok_or_else(|| failed(&format!("No address found for {host}")))?;
    Ok(options.hostaddr(address.ip()))
}

pub async fn get_session(
    sessions: &SessionMap,
    session: SessionId,
) -> EngineResult<Arc<PgCompatSession>> {
    let pg = get_session_unchecked(sessions, session).await?;
    pg.ensure_transaction_usable()?;
    Ok(pg)
}

async fn get_session_unchecked(
    sessions: &SessionMap,
    session: SessionId,
) -> EngineResult<Arc<PgCompatSession>> {
    let map = sessions.read().await;
    map.get(&session)
        .cloned()
        .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))
}

pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// Maintenance
//
// Shared VACUUM / ANALYZE / REINDEX / CLUSTER support for full PostgreSQL
// servers. CockroachDB only supports ANALYZE and keeps its own override.

/// The maintenance operations supported by a full PostgreSQL server.
pub fn maintenance_operations() -> Vec<MaintenanceOperationInfo> {
    vec![
        MaintenanceOperationInfo {
            operation: MaintenanceOperationType::Vacuum,
            is_heavy: false,
            has_options: true,
        },
        MaintenanceOperationInfo {
            operation: MaintenanceOperationType::Analyze,
            is_heavy: false,
            has_options: false,
        },
        MaintenanceOperationInfo {
            operation: MaintenanceOperationType::Reindex,
            is_heavy: true,
            has_options: false,
        },
        MaintenanceOperationInfo {
            operation: MaintenanceOperationType::Cluster,
            is_heavy: true,
            has_options: true,
        },
    ]
}

/// Runs a VACUUM / ANALYZE / REINDEX / CLUSTER operation on a table for any
/// full PostgreSQL server (PostgreSQL, Neon, Supabase, TimescaleDB).
pub async fn run_maintenance(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    request: &MaintenanceRequest,
) -> EngineResult<MaintenanceResult> {
    let pg = get_session(sessions, session).await?;
    let schema = namespace.schema.as_deref().unwrap_or("public");
    let qualified_table = format!("{}.{}", quote_ident(schema), quote_ident(table));

    let sql = match request.operation {
        MaintenanceOperationType::Vacuum => {
            let full = if request.options.full.unwrap_or(false) {
                "FULL "
            } else {
                ""
            };
            let analyze = if request.options.with_analyze.unwrap_or(false) {
                "ANALYZE "
            } else {
                ""
            };
            let verbose = if request.options.verbose.unwrap_or(false) {
                "VERBOSE "
            } else {
                ""
            };
            format!("VACUUM {full}{analyze}{verbose}{qualified_table}")
        }
        MaintenanceOperationType::Analyze => {
            format!("ANALYZE {qualified_table}")
        }
        MaintenanceOperationType::Reindex => {
            format!("REINDEX TABLE {qualified_table}")
        }
        MaintenanceOperationType::Cluster => {
            if let Some(ref idx) = request.options.index_name {
                format!("CLUSTER {qualified_table} USING {}", quote_ident(idx))
            } else {
                format!("CLUSTER {qualified_table}")
            }
        }
        _ => {
            return Err(EngineError::not_supported(
                "Operation not supported for PostgreSQL",
            ));
        }
    };

    let start = Instant::now();
    // VACUUM cannot run inside a transaction, so always run on the pool directly.
    sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&pg.pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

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

/// Truncates all base tables in a namespace. When `namespace.schema` is set,
/// only that schema is truncated; otherwise every user schema in the database
/// is truncated. A single `TRUNCATE ... RESTART IDENTITY CASCADE` lets the
/// engine resolve foreign-key dependencies.
pub async fn truncate_all(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    driver_label: &str,
) -> EngineResult<TruncateAllResult> {
    let pg = get_session(sessions, session).await?;

    let tables: Vec<(String, String)> = if let Some(schema) = namespace.schema.as_deref() {
        sqlx::query_as::<_, (String, String)>(
            "SELECT table_schema, table_name FROM information_schema.tables \
             WHERE table_schema = $1 AND table_type = 'BASE TABLE' \
             ORDER BY table_name",
        )
        .bind(schema)
        .fetch_all(&pg.pool)
        .await
    } else {
        sqlx::query_as::<_, (String, String)>(
            "SELECT table_schema, table_name FROM information_schema.tables \
             WHERE table_type = 'BASE TABLE' \
             AND table_schema NOT IN ('pg_catalog', 'information_schema') \
             AND table_schema NOT LIKE 'pg_toast%' \
             ORDER BY table_schema, table_name",
        )
        .fetch_all(&pg.pool)
        .await
    }
    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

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

    let qualified: Vec<String> = tables
        .iter()
        .map(|(schema, table)| format!("{}.{}", quote_ident(schema), quote_ident(table)))
        .collect();
    let truncated_tables: Vec<String> = tables
        .iter()
        .map(|(schema, table)| format!("{schema}.{table}"))
        .collect();
    let sql = format!(
        "TRUNCATE TABLE {} RESTART IDENTITY CASCADE",
        qualified.join(", ")
    );

    let start = Instant::now();
    sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&pg.pool)
        .await
        .map_err(|e| {
            tracing::error!("{}: Failed to truncate all tables: {}", driver_label, e);
            EngineError::execution_error(pg_error_message(&e))
        })?;
    let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

    let count = truncated_tables.len();
    Ok(TruncateAllResult {
        executed_command: sql,
        truncated_tables,
        messages: vec![MaintenanceMessage {
            level: MaintenanceMessageLevel::Info,
            text: format!("Truncated {count} table(s)"),
        }],
        execution_time_ms,
        success: true,
    })
}

pub async fn apply_namespace_on_conn(
    conn: &mut PgConnection,
    driver_id: &str,
    namespace: &Option<Namespace>,
    query: &str,
    in_transaction: bool,
) -> EngineResult<()> {
    let lower = query.trim_start().to_ascii_lowercase();
    if lower.starts_with("use ") || (lower.starts_with("set ") && lower.contains("search_path")) {
        return Ok(());
    }

    if let Some(statement) = namespace_statement(driver_id, namespace.as_ref(), in_transaction) {
        sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(conn)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
    }

    Ok(())
}

fn namespace_statement(
    driver_id: &str,
    namespace: Option<&Namespace>,
    in_transaction: bool,
) -> Option<String> {
    let namespace = namespace?;
    if driver_id.eq_ignore_ascii_case("motherduck") {
        let database = quote_ident(&namespace.database);
        let target = namespace
            .schema
            .as_deref()
            .map(|schema| format!("{database}.{}", quote_ident(schema)))
            .unwrap_or(database);
        return Some(format!("USE {target}"));
    }

    let schema = namespace
        .schema
        .as_deref()
        .map(str::trim)
        .filter(|schema| !schema.is_empty())?;
    let schema_sql = quote_ident(schema);
    let search_path = if schema.eq_ignore_ascii_case("public") {
        schema_sql
    } else {
        format!("{schema_sql}, public")
    };
    let scope = if in_transaction { " LOCAL" } else { "" };
    Some(format!("SET{scope} search_path TO {search_path}"))
}

async fn track_query(pg: &PgCompatSession, query_id: Option<QueryId>, backend_pid: i32) {
    if let Some(qid) = query_id {
        pg.active_queries.lock().await.insert(qid, backend_pid);
    }
}

async fn untrack_query(pg: &PgCompatSession, query_id: Option<QueryId>) {
    if let Some(qid) = query_id {
        pg.active_queries.lock().await.remove(&qid);
    }
}

async fn backend_pid(conn: &mut PgConnection) -> Result<i32, sqlx::Error> {
    // CockroachDB returns the same 32 bits as a `bigint`.
    sqlx::query_scalar("SELECT pg_backend_pid()::int4")
        .fetch_one(conn)
        .await
}

pub async fn fetch_backend_pid(conn: &mut PgConnection) -> EngineResult<i32> {
    backend_pid(conn)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))
}

/// `SET TRANSACTION` must come before any query of its transaction.
fn sets_transaction(query: &str) -> bool {
    let mut words = safety::strip_leading_sql_noise(query).split_whitespace();
    let mut is_next = |expected: &str| {
        words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case(expected))
    };
    is_next("SET") && is_next("TRANSACTION")
}

// Connection lifecycle

pub async fn test_connection(conn_str: &str) -> EngineResult<()> {
    let pool = create_pg_pool(conn_str, 1, 0, 10, true, true).await?;
    pool.close().await;
    Ok(())
}

pub async fn connect(
    sessions: &SessionMap,
    config: &ConnectionConfig,
    conn_str: &str,
) -> EngineResult<SessionId> {
    let max = config.pool_max_connections.unwrap_or(10);
    let min = config.pool_min_connections.unwrap_or(2).min(max);
    let timeout = config.pool_acquire_timeout_secs.unwrap_or(15) as u64;

    let pool = create_pg_pool(conn_str, max, min, timeout, true, false).await?;
    // DuckDB has no read-only transactions; MotherDuck refuses writes itself.
    let is_read_only = config.read_only && !config.driver.eq_ignore_ascii_case("motherduck");

    let session_id = SessionId::new();
    let session = Arc::new(PgCompatSession::new(pool, is_read_only));

    let mut map = sessions.write().await;
    map.insert(session_id, session);

    Ok(session_id)
}

pub async fn disconnect(sessions: &SessionMap, session: SessionId) -> EngineResult<()> {
    let session = {
        let mut map = sessions.write().await;
        map.remove(&session)
            .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))?
    };

    {
        // Best-effort ROLLBACK on the transaction-owned connection before we
        // drop it. PostgreSQL otherwise keeps the open transaction (and its
        // locks) until the server `idle_in_transaction_session_timeout`
        // expires, which is typically minutes (cf. audit B3-H2).
        let mut tx = session.transaction_conn.lock().await;
        if let Some(mut conn) = tx.take() {
            roll_back(&mut conn).await;
        }
    }

    session.pinned.cancel(None);
    session.pinned.clear();
    session.pool.close().await;
    Ok(())
}

pub async fn ping(sessions: &SessionMap, session: SessionId) -> EngineResult<()> {
    let pg = get_session(sessions, session).await?;
    sqlx::query("SELECT 1")
        .execute(&pg.pool)
        .await
        .map_err(|e| {
            EngineError::connection_failed(format!("Ping failed: {}", pg_error_message(&e)))
        })?;
    Ok(())
}

// Execute

pub async fn execute_in_namespace(
    sessions: &SessionMap,
    driver_id: &str,
    session: SessionId,
    namespace: Option<Namespace>,
    query: &str,
    query_id: QueryId,
) -> EngineResult<QueryResult> {
    let pg = get_session(sessions, session).await?;
    let start = Instant::now();

    let returns_rows =
        safety::returns_rows(driver_id, query).unwrap_or_else(|_| safety::is_select_prefix(query));

    let mut conn = pg.statement_connection(query_id).await?;
    let result = async {
        let mut conn =
            guard_statement(&pg, driver_id, &mut conn, &namespace, query, query_id).await?;
        let result = run_statement(&mut conn, query, returns_rows, start).await?;
        finish_statement(conn).await?;
        Ok(result)
    }
    .await;
    untrack_query(&pg, Some(query_id)).await;
    result
}

/// Registers the statement, so that it can be cancelled, and prepares its
/// connection. The caller must call `untrack_query`, failure included: the
/// backend soon serves another query, which a late cancellation would hit.
async fn guard_statement<'a>(
    pg: &PgCompatSession,
    driver_id: &str,
    conn: &'a mut StatementConnection<'_, PoolConnection<Postgres>>,
    namespace: &Option<Namespace>,
    query: &str,
    query_id: QueryId,
) -> EngineResult<GuardedConnection<'a, Postgres>> {
    const IN_FAILED_TRANSACTION: &str = "25P02";
    if !sets_transaction(query) {
        match backend_pid(conn).await {
            Ok(pid) => track_query(pg, Some(query_id), pid).await,
            // The server now only takes what ends the transaction, or goes back
            // to a savepoint: nothing can be asked before it.
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some(IN_FAILED_TRANSACTION) => {
                return Ok(GuardedConnection::Plain(&mut ***conn));
            }
            Err(e) => return Err(EngineError::execution_error(pg_error_message(&e))),
        }
    }

    let is_pooled = matches!(conn, StatementConnection::Pooled(_));
    let is_pinned = matches!(conn, StatementConnection::Pinned(_));
    let mut conn = if is_pooled && pg.is_read_only() {
        let transaction = (&mut ***conn)
            .begin_with("BEGIN READ ONLY")
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
        GuardedConnection::ReadOnly(transaction)
    } else {
        GuardedConnection::Plain(&mut ***conn)
    };
    if is_pinned && pg.is_read_only() {
        refuse_writes(&mut conn, driver_id, query).await?;
    }
    // A script has its namespace from the start, and may have changed it since.
    if !is_pinned {
        let in_transaction = !is_pooled || matches!(conn, GuardedConnection::ReadOnly(_));
        apply_namespace_on_conn(&mut conn, driver_id, namespace, query, in_transaction).await?;
    }
    Ok(conn)
}

/// The statements of a script share their transactions, and what they set: each
/// cannot have a read-only transaction of its own.
async fn refuse_writes(conn: &mut PgConnection, driver_id: &str, query: &str) -> EngineResult<()> {
    if matches!(
        safety::transaction_control(driver_id, query),
        Some(TransactionControl::Commit | TransactionControl::Rollback)
    ) {
        return Ok(());
    }
    sqlx::query("SET default_transaction_read_only = on")
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))
}

async fn finish_statement(conn: GuardedConnection<'_, Postgres>) -> EngineResult<()> {
    conn.finish()
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))
}

async fn run_statement(
    conn: &mut PgConnection,
    query: &str,
    returns_rows: bool,
    start: Instant,
) -> EngineResult<QueryResult> {
    if returns_rows {
        return exec_rows_on_conn(conn, query, start).await;
    }
    let result = sqlx::query(sqlx::AssertSqlSafe(query))
        .execute(conn)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
    Ok(QueryResult::with_affected_rows(
        result.rows_affected(),
        start.elapsed().as_micros() as f64 / 1000.0,
    ))
}

/// Execute a SELECT on the given connection
async fn exec_rows_on_conn(
    conn: &mut PgConnection,
    query: &str,
    start: Instant,
) -> EngineResult<QueryResult> {
    let pg_rows: Vec<PgRow> = sqlx::query(sqlx::AssertSqlSafe(query))
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| {
            let msg = pg_error_message(&e);
            if msg.contains("syntax") {
                EngineError::syntax_error(msg)
            } else {
                EngineError::execution_error(msg)
            }
        })?;

    rows_to_result(pg_rows, conn, start).await
}

async fn rows_to_result(
    pg_rows: Vec<PgRow>,
    conn: &mut PgConnection,
    start: Instant,
) -> EngineResult<QueryResult> {
    let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
    if pg_rows.is_empty() {
        return Ok(QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            affected_rows: None,
            execution_time_ms,
        });
    }
    let ctx = load_decode_context(conn, pg_rows[0].columns()).await;
    let (columns, rows) = columns_and_rows(&pg_rows, &ctx);
    Ok(QueryResult {
        columns,
        rows,
        affected_rows: None,
        execution_time_ms,
    })
}

// Streaming

pub async fn execute_stream_in_namespace(
    sessions: &SessionMap,
    driver_id: &str,
    session: SessionId,
    namespace: Option<Namespace>,
    query: &str,
    query_id: QueryId,
    sender: StreamSender,
) -> EngineResult<()> {
    let pg = get_session(sessions, session).await?;

    let returns_rows =
        safety::returns_rows(driver_id, query).unwrap_or_else(|_| safety::is_select_prefix(query));

    if !returns_rows {
        let result =
            execute_in_namespace(sessions, driver_id, session, namespace, query, query_id).await?;
        let _ = sender
            .send(StreamEvent::Done(result.affected_rows.unwrap_or(0)))
            .await;
        return Ok(());
    }

    let mut conn = pg.statement_connection(query_id).await?;
    let result = async {
        let mut conn =
            guard_statement(&pg, driver_id, &mut conn, &namespace, query, query_id).await?;
        let row_count = stream_rows(&mut conn, query, &sender).await?;
        finish_statement(conn).await?;
        Ok::<_, EngineError>(row_count)
    }
    .await;
    untrack_query(&pg, Some(query_id)).await;

    let _ = sender.send(StreamEvent::Done(result?)).await;
    Ok(())
}

async fn stream_rows(
    conn: &mut PgConnection,
    query: &str,
    sender: &StreamSender,
) -> EngineResult<u64> {
    // While the rows stream, the connection is busy, and it may be the only one.
    let ctx = match (&mut *conn)
        .prepare(sqlx::AssertSqlSafe(query).into_sql_str())
        .await
    {
        Ok(statement) => load_decode_context(&mut *conn, statement.columns()).await,
        // Running it again would tell of the transaction that this failure aborts.
        Err(e) => {
            let error = pg_error_message(&e);
            let _ = sender.send(StreamEvent::Error(error.clone())).await;
            return Err(EngineError::execution_error(error));
        }
    };

    let mut stream = sqlx::query(sqlx::AssertSqlSafe(query)).fetch(&mut *conn);
    let mut columns_sent = false;
    let mut row_count = 0;
    let mut stream_error = None;
    let mut types: Vec<PgTypeInfo> = Vec::new();
    let mut batch = Vec::with_capacity(500);

    while let Some(item) = stream.next().await {
        match item {
            Ok(pg_row) => {
                if !columns_sent {
                    let columns = get_column_info(&pg_row);
                    types = column_types(pg_row.columns());
                    if sender
                        .send(StreamEvent::Columns(columns.clone()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    columns_sent = true;
                }

                let row = convert_row(&pg_row, &types, &ctx);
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
                let error_msg = pg_error_message(&e);
                let _ = sender.send(StreamEvent::Error(error_msg.clone())).await;
                stream_error = Some(error_msg);
                break;
            }
        }
    }

    if !batch.is_empty() {
        let _ = sender.send(StreamEvent::RowBatch(batch)).await;
    }

    match stream_error {
        Some(error) => Err(EngineError::execution_error(error)),
        None => Ok(row_count),
    }
}

// Cancel

/// Empty for a script that is between two statements, which then stops there.
pub(super) async fn active_backend_pids(
    pg: &PgCompatSession,
    query_id: Option<QueryId>,
) -> EngineResult<Vec<i32>> {
    let is_script = pg.pinned.cancel(query_id);
    let active = pg.active_queries.lock().await;
    let backend_pids: Vec<i32> = match query_id {
        Some(query_id) => match active.get(&query_id) {
            Some(pid) => vec![*pid],
            None if is_script => Vec::new(),
            None => return Err(EngineError::execution_error("Query not found")),
        },
        None => active.values().copied().collect(),
    };
    if backend_pids.is_empty() && !is_script {
        return Err(EngineError::execution_error("No active queries to cancel"));
    }
    Ok(backend_pids)
}

pub async fn cancel(
    sessions: &SessionMap,
    session: SessionId,
    query_id: Option<QueryId>,
) -> EngineResult<()> {
    let pg = get_session(sessions, session).await?;
    let backend_pids = active_backend_pids(&pg, query_id).await?;
    if backend_pids.is_empty() {
        return Ok(());
    }

    let mut conn = pg.spare_connection().await?;

    // `pg_cancel_backend` returns `false` when the PID is unknown or already
    // gone. The original code threw the return value away, so the frontend
    // saw a successful cancel for queries that never received the signal —
    // and there was no fallback (`pg_terminate_backend`) if cancellation
    // simply didn't take (cf. audit B3-H1). We surface the per-PID outcome
    // and escalate to `pg_terminate_backend` after a brief grace window
    // when `pg_cancel_backend` says the PID was rejected.
    let mut failures: Vec<i32> = Vec::new();
    for pid in &backend_pids {
        let cancelled: bool = sqlx::query_scalar("SELECT pg_cancel_backend($1)")
            .bind(*pid)
            .fetch_one(&mut **conn)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
        if !cancelled {
            tracing::warn!(
                pid = pid,
                "pg_cancel_backend returned false; escalating to pg_terminate_backend"
            );
            let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
                .bind(*pid)
                .fetch_one(&mut **conn)
                .await
                .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
            if !terminated {
                failures.push(*pid);
            }
        }
    }

    if !failures.is_empty() {
        return Err(EngineError::execution_error(format!(
            "Failed to cancel {} backend pid(s): {:?}",
            failures.len(),
            failures
        )));
    }

    Ok(())
}

pub fn cancel_support() -> CancelSupport {
    CancelSupport::Driver
}

// Transactions

pub async fn begin_transaction(sessions: &SessionMap, session: SessionId) -> EngineResult<()> {
    begin_transaction_with(sessions, session, "BEGIN").await
}

pub async fn begin_transaction_with(
    sessions: &SessionMap,
    session: SessionId,
    statement: &str,
) -> EngineResult<()> {
    let pg = get_session(sessions, session).await?;
    let mut tx = pg.lock_transaction().await?;

    if tx.is_some() {
        return Err(EngineError::transaction_error(
            "A transaction is already active on this session",
        ));
    }

    let mut conn = pg.pool.acquire().await.map_err(|e| {
        EngineError::connection_failed(format!(
            "Failed to acquire connection for transaction: {}",
            e
        ))
    })?;

    let begun = async {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&mut *conn)
            .await?;
        if pg.is_read_only() {
            sqlx::query("SET TRANSACTION READ ONLY")
                .execute(&mut *conn)
                .await?;
        }
        Ok::<_, sqlx::Error>(())
    }
    .await;
    if let Err(error) = begun {
        conn.close_on_drop();
        return Err(EngineError::execution_error(format!(
            "Failed to begin transaction: {}",
            pg_error_message(&error)
        )));
    }

    *tx = Some(conn);
    Ok(())
}

pub async fn pin_connection(
    sessions: &SessionMap,
    driver_id: &str,
    session: SessionId,
    namespace: Option<&Namespace>,
    query_id: QueryId,
) -> EngineResult<bool> {
    let pg = get_session(sessions, session).await?;
    if pg.lock_transaction().await?.is_some() {
        return Ok(false);
    }
    let mut conn = pg.acquire().await?;
    // What the script leaves behind must not reach the other queries.
    conn.close_on_drop();
    apply_namespace_on_conn(&mut conn, driver_id, &namespace.cloned(), "", false).await?;
    pg.pinned.insert(query_id, conn);
    Ok(true)
}

pub async fn release_connection(
    sessions: &SessionMap,
    session: SessionId,
    query_id: QueryId,
) -> EngineResult<bool> {
    let pg = get_session_unchecked(sessions, session).await?;
    if let Some(mut conn) = pg.pinned.remove(query_id).await {
        roll_back(&mut conn).await;
    }
    Ok(false)
}

pub async fn has_open_transaction(sessions: &SessionMap, session: SessionId) -> Option<bool> {
    let pg = get_session_unchecked(sessions, session).await.ok()?;
    // A lost transaction still has to be finished.
    Some(pg.transaction_failed.load(Ordering::Acquire) || is_open(&pg.transaction_conn).await)
}

pub async fn set_read_only(sessions: &SessionMap, session: SessionId, read_only: bool) {
    if let Ok(pg) = get_session_unchecked(sessions, session).await {
        pg.read_only.store(read_only, Ordering::Release);
    }
}

/// Closes the connection when it does not answer, which also ends its
/// transaction. The first attempt may only collect the error of a statement
/// that was cancelled.
async fn roll_back(conn: &mut PoolConnection<Postgres>) {
    for _ in 0..2 {
        let rolled_back = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            sqlx::query("ROLLBACK").execute(&mut **conn),
        )
        .await;
        if matches!(rolled_back, Ok(Ok(_))) {
            return;
        }
    }
    tracing::warn!("ROLLBACK got no answer; closing the connection");
    conn.close_on_drop();
}

pub async fn commit(sessions: &SessionMap, session: SessionId) -> EngineResult<()> {
    let pg = get_session_unchecked(sessions, session).await?;
    let mut tx = pg.transaction_conn.lock().await;

    if pg.transaction_failed.swap(false, Ordering::AcqRel) {
        return Err(EngineError::transaction_error(
            "Transaction connection was lost; its outcome cannot be confirmed",
        ));
    }

    let mut conn = tx
        .take()
        .ok_or_else(|| EngineError::transaction_error("No active transaction to commit"))?;

    // PostgreSQL accepts COMMIT in an aborted transaction but executes ROLLBACK.
    // SQLx exposes no command tag here, so probe before claiming a commit.
    if let Err(error) = sqlx::query("SELECT 1").execute(&mut *conn).await {
        roll_back(&mut conn).await;
        return Err(EngineError::transaction_error(format!(
            "Transaction cannot be committed: {error}"
        )));
    }
    if let Err(error) = sqlx::query("COMMIT").execute(&mut *conn).await {
        conn.close_on_drop();
        return Err(EngineError::execution_error(format!(
            "Failed to commit transaction: {}",
            pg_error_message(&error)
        )));
    }

    Ok(())
}

pub async fn rollback(sessions: &SessionMap, session: SessionId) -> EngineResult<()> {
    let pg = get_session_unchecked(sessions, session).await?;
    let mut tx = pg.transaction_conn.lock().await;

    if pg.transaction_failed.swap(false, Ordering::AcqRel) {
        return Err(EngineError::transaction_error(
            "Transaction connection was lost; its outcome cannot be confirmed",
        ));
    }

    let mut conn = tx
        .take()
        .ok_or_else(|| EngineError::transaction_error("No active transaction to rollback"))?;

    roll_back(&mut conn).await;
    Ok(())
}

// Mutations

pub async fn insert_row(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    data: &RowData,
) -> EngineResult<QueryResult> {
    insert_row_with_qualification(sessions, session, namespace, table, data, false, &[])
        .await
        .map(|outcome| outcome.result)
}

pub async fn insert_row_duckdb(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    data: &RowData,
) -> EngineResult<QueryResult> {
    insert_row_with_qualification(sessions, session, namespace, table, data, true, &[])
        .await
        .map(|outcome| outcome.result)
}

pub async fn insert_row_returning(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    data: &RowData,
    returning_columns: &[String],
) -> EngineResult<RowInsertResult> {
    insert_row_with_qualification(
        sessions,
        session,
        namespace,
        table,
        data,
        false,
        returning_columns,
    )
    .await
}

async fn insert_row_with_qualification(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    data: &RowData,
    include_database: bool,
    returning_columns: &[String],
) -> EngineResult<RowInsertResult> {
    let pg = get_session(sessions, session).await?;

    let table_name = qualified_table_name(namespace, table, include_database);

    let start = Instant::now();
    let mut conn = pg.connection().await?;
    // RETURNING adds SELECT privileges/policies to INSERT. Keep optional capture
    // from rejecting writes allowed to an insert-only or row-restricted role.
    // The following image read needs every column, not just the returned key.
    let can_return = if returning_columns.is_empty() {
        false
    } else {
        let check = sqlx::query_scalar::<_, bool>(
            "SELECT NOT row_security_active($1::text::regclass) AND \
             NOT EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = $1::text::regclass \
             AND attnum > 0 AND NOT attisdropped \
             AND NOT has_column_privilege($1::text, attname, 'SELECT'))",
        )
        .bind(&table_name);
        check
            .fetch_one(&mut *conn)
            .await
            .map_err(|error| EngineError::execution_error(pg_error_message(&error)))?
    };
    let mut keys: Vec<&String> = data.columns.keys().collect();
    keys.sort();

    let mut params = Params::default();
    if !include_database && !keys.is_empty() {
        params.set_types(load_types(&mut conn, namespace, table).await?);
    }
    let mut sql = if keys.is_empty() {
        format!("INSERT INTO {} DEFAULT VALUES", table_name)
    } else {
        let cols_str = keys
            .iter()
            .map(|k| quote_ident(k))
            .collect::<Vec<_>>()
            .join(", ");
        let params_str = keys
            .iter()
            .map(|k| params.push(k, &data.columns[*k]))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "INSERT INTO {} ({}) VALUES ({})",
            table_name, cols_str, params_str
        )
    };

    if can_return {
        sql.push_str(" RETURNING ");
        sql.push_str(
            &returning_columns
                .iter()
                .map(|column| quote_ident(column))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    let query = params.bind(sqlx::query(sqlx::AssertSqlSafe(sql.as_str())));

    if can_return {
        let rows = query
            .fetch_all(&mut *conn)
            .await
            .map_err(|error| EngineError::execution_error(pg_error_message(&error)))?;
        let count = rows.len();
        // The INSERT has succeeded. A decoding failure must not report a failed
        // write that a caller could retry; omit optional evidence instead.
        let returned = rows_to_result(rows, &mut conn, start).await.ok();
        let returned_values = if let Some(returned) = returned.filter(|_| count == 1) {
            Some(RowData {
                columns: returned
                    .columns
                    .into_iter()
                    .zip(returned.rows.into_iter().next().unwrap().values)
                    .map(|(column, value)| (column.name.to_string(), value))
                    .collect(),
            })
        } else {
            None
        };
        return Ok(RowInsertResult {
            result: QueryResult::with_affected_rows(
                count as u64,
                start.elapsed().as_secs_f64() * 1000.0,
            ),
            returned_values,
        });
    }
    let result = query.execute(&mut *conn).await;

    let result = result.map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
    Ok(QueryResult::with_affected_rows(
        result.rows_affected(),
        start.elapsed().as_micros() as f64 / 1000.0,
    )
    .into())
}

pub async fn update_row(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    primary_key: &RowData,
    data: &RowData,
) -> EngineResult<QueryResult> {
    update_row_with_qualification(
        sessions,
        session,
        namespace,
        table,
        primary_key,
        data,
        false,
    )
    .await
}

pub async fn update_row_duckdb(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    primary_key: &RowData,
    data: &RowData,
) -> EngineResult<QueryResult> {
    update_row_with_qualification(sessions, session, namespace, table, primary_key, data, true)
        .await
}

async fn update_row_with_qualification(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    primary_key: &RowData,
    data: &RowData,
    include_database: bool,
) -> EngineResult<QueryResult> {
    let pg = get_session(sessions, session).await?;

    if primary_key.columns.is_empty() {
        return Err(EngineError::execution_error(
            "Primary key required for update operations".to_string(),
        ));
    }
    if data.columns.is_empty() {
        return Ok(QueryResult::with_affected_rows(0, 0.0));
    }

    let table_name = qualified_table_name(namespace, table, include_database);

    let mut data_keys: Vec<&String> = data.columns.keys().collect();
    data_keys.sort();
    let mut pk_keys: Vec<&String> = primary_key.columns.keys().collect();
    pk_keys.sort();

    let start = Instant::now();
    let mut conn = pg.connection().await?;
    let mut params = Params::default();
    if !include_database {
        params.set_types(load_types(&mut conn, namespace, table).await?);
    }
    let set_clauses: Vec<String> = data_keys
        .iter()
        .map(|k| format!("{}={}", quote_ident(k), params.push(k, &data.columns[*k])))
        .collect();
    let where_clauses = key_predicates(&mut params, &pk_keys, primary_key);

    let sql = format!(
        "UPDATE {} SET {} WHERE {}",
        table_name,
        set_clauses.join(", "),
        where_clauses.join(" AND ")
    );

    let query = params.bind(sqlx::query(sqlx::AssertSqlSafe(sql.as_str())));
    let result = query.execute(&mut *conn).await;

    let result = result.map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
    Ok(QueryResult::with_affected_rows(
        result.rows_affected(),
        start.elapsed().as_micros() as f64 / 1000.0,
    ))
}

pub async fn delete_row(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    primary_key: &RowData,
) -> EngineResult<QueryResult> {
    delete_row_with_qualification(sessions, session, namespace, table, primary_key, false).await
}

pub async fn delete_row_duckdb(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    primary_key: &RowData,
) -> EngineResult<QueryResult> {
    delete_row_with_qualification(sessions, session, namespace, table, primary_key, true).await
}

async fn delete_row_with_qualification(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    primary_key: &RowData,
    include_database: bool,
) -> EngineResult<QueryResult> {
    let pg = get_session(sessions, session).await?;

    if primary_key.columns.is_empty() {
        return Err(EngineError::execution_error(
            "Primary key required for delete operations".to_string(),
        ));
    }

    let table_name = qualified_table_name(namespace, table, include_database);

    let mut pk_keys: Vec<&String> = primary_key.columns.keys().collect();
    pk_keys.sort();

    let start = Instant::now();
    let mut conn = pg.connection().await?;
    let mut params = Params::default();
    if !include_database {
        params.set_types(load_types(&mut conn, namespace, table).await?);
    }
    let where_clauses = key_predicates(&mut params, &pk_keys, primary_key);

    let sql = format!(
        "DELETE FROM {} WHERE {}",
        table_name,
        where_clauses.join(" AND ")
    );

    let query = params.bind(sqlx::query(sqlx::AssertSqlSafe(sql.as_str())));
    let result = query.execute(&mut *conn).await;

    let result = result.map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
    Ok(QueryResult::with_affected_rows(
        result.rows_affected(),
        start.elapsed().as_micros() as f64 / 1000.0,
    ))
}

// Peek FK

pub async fn peek_foreign_key(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    foreign_key: &ForeignKey,
    value: &Value,
    limit: u32,
) -> EngineResult<QueryResult> {
    peek_foreign_key_with_qualification(
        sessions,
        session,
        namespace,
        foreign_key,
        value,
        limit,
        false,
    )
    .await
}

pub async fn peek_foreign_key_duckdb(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    foreign_key: &ForeignKey,
    value: &Value,
    limit: u32,
) -> EngineResult<QueryResult> {
    peek_foreign_key_with_qualification(
        sessions,
        session,
        namespace,
        foreign_key,
        value,
        limit,
        true,
    )
    .await
}

async fn peek_foreign_key_with_qualification(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    foreign_key: &ForeignKey,
    value: &Value,
    limit: u32,
    include_database: bool,
) -> EngineResult<QueryResult> {
    let pg = get_session(sessions, session).await?;
    let limit = limit.max(1).min(50);
    let schema = foreign_key
        .referenced_schema
        .as_deref()
        .or(namespace.schema.as_deref())
        .unwrap_or(if include_database { "main" } else { "public" });

    let table_ref = if include_database {
        let database = foreign_key
            .referenced_database
            .as_deref()
            .unwrap_or(&namespace.database);
        format!(
            "{}.{}.{}",
            quote_ident(database),
            quote_ident(schema),
            quote_ident(&foreign_key.referenced_table)
        )
    } else {
        format!(
            "{}.{}",
            quote_ident(schema),
            quote_ident(&foreign_key.referenced_table)
        )
    };
    let start = Instant::now();
    let mut conn = pg.connection().await?;
    let mut params = Params::default();
    if !include_database {
        let referenced = Namespace::with_schema(namespace.database.clone(), schema);
        let table = &foreign_key.referenced_table;
        params.set_types(load_types(&mut conn, &referenced, table).await?);
    }
    let sql = format!(
        "SELECT * FROM {} WHERE {} = {} LIMIT {}",
        table_ref,
        quote_ident(&foreign_key.referenced_column),
        params.push(&foreign_key.referenced_column, value),
        limit
    );
    let query = params.bind(sqlx::query(sqlx::AssertSqlSafe(sql.as_str())));

    let pg_rows: Vec<PgRow> = query
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    rows_to_result(pg_rows, &mut conn, start).await
}

// Query Table (paginated)

pub async fn query_table(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    options: TableQueryOptions,
) -> EngineResult<PaginatedQueryResult> {
    query_table_with_nulls(
        sessions,
        session,
        namespace,
        table,
        options,
        NullOrder::Largest,
    )
    .await
}

/// PostgreSQL-wire table browsing using DuckDB SQL semantics. MotherDuck's
/// transport is PostgreSQL-compatible, but regex and text-search expressions
/// must still use DuckDB functions rather than PostgreSQL FTS operators.
pub async fn query_table_duckdb(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    options: TableQueryOptions,
) -> EngineResult<PaginatedQueryResult> {
    query_table_with_dialect(
        sessions,
        session,
        namespace,
        table,
        options,
        true,
        NullOrder::Last,
    )
    .await
}

/// CockroachDB does not sort NULL where PostgreSQL does.
pub async fn query_table_with_nulls(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    options: TableQueryOptions,
    nulls: NullOrder,
) -> EngineResult<PaginatedQueryResult> {
    query_table_with_dialect(sessions, session, namespace, table, options, false, nulls).await
}

async fn query_table_with_dialect(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    options: TableQueryOptions,
    duckdb_dialect: bool,
    nulls: NullOrder,
) -> EngineResult<PaginatedQueryResult> {
    let pg = get_session(sessions, session).await?;
    let start = Instant::now();

    let schema_name =
        namespace
            .schema
            .as_deref()
            .unwrap_or(if duckdb_dialect { "main" } else { "public" });
    let table_ref = qualified_table_name(namespace, table, duckdb_dialect);

    let page = options.effective_page();
    let page_size = options.effective_page_size();
    let fetch_size = options.fetch_size();
    let offset = options.offset();

    let mut where_clauses: Vec<String> = Vec::new();
    let mut params = Params::default();

    // Keyset needs a total order. The caller supplies the unique key — it holds
    // the schema already — so the driver reads no catalog, not even on the
    // first page. Without a unique key there is no total order and `OFFSET`
    // stays the honest answer.
    let keyset = KeysetPlan::new(
        options.sort_column.as_deref(),
        matches!(options.sort_direction, Some(SortDirection::Desc)),
        options.effective_keyset_columns(),
    )
    .map(|plan| plan.with_nulls(nulls));
    let cursor = match (keyset.as_ref(), options.cursor.as_deref()) {
        (Some(plan), Some(encoded)) => Some(plan.decode(encoded)?),
        _ => None,
    };

    // Integers compare with every numeric column as they are, which spares the
    // lookup to the ordinary walk over an integer key.
    let needs_types = options.filters.iter().flatten().any(|filter| {
        matches!(
            filter.operator,
            FilterOperator::Eq
                | FilterOperator::Neq
                | FilterOperator::Gt
                | FilterOperator::Gte
                | FilterOperator::Lt
                | FilterOperator::Lte
        )
    }) || cursor
        .iter()
        .flat_map(|cursor| &cursor.values)
        .any(|value| !matches!(value, Value::Int(_)));
    if needs_types && !duckdb_dialect {
        let mut conn = pg.connection().await?;
        params.set_types(load_types(&mut conn, namespace, table).await?);
    }

    if let Some(filters) = &options.filters {
        for filter in filters {
            let col_ident = quote_ident(&filter.column);
            let clause = match filter.operator {
                FilterOperator::Eq => {
                    let value = params.push(&filter.column, &filter.value);
                    format!("{col_ident} = {value}")
                }
                FilterOperator::Neq => {
                    let value = params.push(&filter.column, &filter.value);
                    format!("{col_ident} != {value}")
                }
                FilterOperator::Gt => {
                    let value = params.push(&filter.column, &filter.value);
                    format!("{col_ident} > {value}")
                }
                FilterOperator::Gte => {
                    let value = params.push(&filter.column, &filter.value);
                    format!("{col_ident} >= {value}")
                }
                FilterOperator::Lt => {
                    let value = params.push(&filter.column, &filter.value);
                    format!("{col_ident} < {value}")
                }
                FilterOperator::Lte => {
                    let value = params.push(&filter.column, &filter.value);
                    format!("{col_ident} <= {value}")
                }
                FilterOperator::Like => {
                    // Cast to text so substring search works on every column type
                    // (numbers, booleans, dates…), not just text columns. Mirrors
                    // the global-search behavior below.
                    let pattern = params.push_text(pg_binary::member_text(&filter.value));
                    format!("{col_ident}::text ILIKE {pattern}")
                }
                FilterOperator::IsNull => format!("{} IS NULL", col_ident),
                FilterOperator::IsNotNull => format!("{} IS NOT NULL", col_ident),
                FilterOperator::Regex => {
                    let pattern = filter.value.as_text().ok_or_else(|| {
                        EngineError::syntax_error(
                            "regex operator requires a string value in 'value'",
                        )
                    })?;
                    let pattern = params.push_text(pattern.to_string());
                    let flags = filter.options.sanitized_regex_flags();
                    if duckdb_dialect {
                        if flags.is_empty() {
                            format!("regexp_matches({col_ident}::VARCHAR, {pattern})")
                        } else {
                            format!("regexp_matches({col_ident}::VARCHAR, {pattern}, '{flags}')")
                        }
                    } else {
                        let op = if flags.contains('i') { "~*" } else { "~" };
                        format!("{col_ident} {op} {pattern}")
                    }
                }
                FilterOperator::Text => {
                    let term = filter.value.as_text().ok_or_else(|| {
                        EngineError::syntax_error(
                            "text operator requires a string value in 'value'",
                        )
                    })?;
                    if duckdb_dialect {
                        let pattern = params.push_text(format!("%{term}%"));
                        format!("{col_ident}::VARCHAR ILIKE {pattern}")
                    } else {
                        let term = params.push_text(term.to_string());
                        let lang = filter.options.sanitized_text_language("english");
                        // `lang` is guaranteed to be `[a-z_]{1,32}`, safe to
                        // interpolate into the SQL function call.
                        format!(
                            "to_tsvector('{lang}', {col_ident}::text) @@ plainto_tsquery('{lang}', {term})"
                        )
                    }
                }
            };
            where_clauses.push(clause);
        }
    }

    if let Some(search_term) = options.effective_search() {
        // A caller-supplied scope removes the catalog round-trip this branch
        // would otherwise pay on every page and every debounced keystroke. The
        // cast is unconditional: the pattern is unanchored, so no index applies
        // to a text column either, and the driver has no column types here.
        if let Some(scope) = options.effective_search_columns() {
            let anchored = options.effective_search_mode() == SearchMode::StartsWith;
            let mut search_clauses: Vec<String> = Vec::new();
            for col_name in scope {
                let pattern = params.push_text(options.search_pattern(search_term));
                // Anchored mode drops both the cast and the case folding: either
                // one makes the expression stop matching an index on the column.
                search_clauses.push(if anchored {
                    format!("{} LIKE {pattern}", quote_ident(col_name))
                } else {
                    format!("{}::text ILIKE {pattern}", quote_ident(col_name))
                });
            }
            if !search_clauses.is_empty() {
                where_clauses.push(format!("({})", search_clauses.join(" OR ")));
            }
        } else {
            let columns_sql = "SELECT column_name, data_type FROM information_schema.columns WHERE table_catalog = $1 AND table_schema = $2 AND table_name = $3";
            let columns_rows: Vec<PgRow> = {
                let mut tx_guard = pg.lock_transaction().await?;
                if let Some(ref mut conn) = *tx_guard {
                    sqlx::query(columns_sql)
                        .bind(&namespace.database)
                        .bind(schema_name)
                        .bind(table)
                        .fetch_all(&mut **conn)
                        .await
                } else {
                    sqlx::query(columns_sql)
                        .bind(&namespace.database)
                        .bind(schema_name)
                        .bind(table)
                        .fetch_all(&pg.pool)
                        .await
                }
            }
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

            let mut search_clauses: Vec<String> = Vec::new();
            for col_row in &columns_rows {
                let col_name: String = col_row
                    .try_get("column_name")
                    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
                let data_type: String = col_row
                    .try_get("data_type")
                    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

                let normalized_type = data_type.to_ascii_uppercase();
                let is_unsearchable = if duckdb_dialect {
                    normalized_type.contains("BLOB")
                } else {
                    matches!(data_type.as_str(), "bytea" | "tsvector" | "tsquery")
                };
                if is_unsearchable {
                    continue;
                }

                let col_ident = quote_ident(&col_name);
                let pattern = params.push_text(format!("%{}%", search_term));

                let is_text = matches!(
                    data_type.as_str(),
                    "text"
                        | "character varying"
                        | "character"
                        | "varchar"
                        | "char"
                        | "name"
                        | "citext"
                );
                if is_text {
                    search_clauses.push(format!("{col_ident} ILIKE {pattern}"));
                } else {
                    search_clauses.push(format!("{col_ident}::text ILIKE {pattern}"));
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

    // The count must stay a count of the filtered set, not of what is left after
    // the boundary: it binds the values collected up to here only.
    let filter_count = params.len();
    let mut cursor_sql = String::new();
    if let (Some(plan), Some(cursor)) = (keyset.as_ref(), cursor.as_ref()) {
        cursor_sql = plan.predicate(
            &cursor.values,
            |col| quote_ident(col),
            |index| params.push(&cursor.keys[index].column, &cursor.values[index]),
        );
    }

    let order_sql = if let Some(sort_col) = &options.sort_column {
        let sort_ident = quote_ident(sort_col);
        let direction = match options.sort_direction.unwrap_or_default() {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        };
        format!(" ORDER BY {} {}", sort_ident, direction)
    } else {
        String::new()
    };

    // MotherDuck speaks the PostgreSQL wire but stores columnar data, where an
    // exact count is cheap enough to answer an estimate request outright.
    let exact_count = options.wants_exact_total() || (duckdb_dialect && options.wants_any_total());

    let total_rows = if exact_count {
        let count_sql = format!(
            "SELECT COUNT(*)::bigint AS cnt FROM {}{}",
            table_ref, where_sql
        );
        let count_query = params.bind_first(
            filter_count,
            sqlx::query(sqlx::AssertSqlSafe(count_sql.as_str())),
        );

        // Pinned to a single connection, whose backend PID is registered under
        // the caller's query id: without it `cancel` has nothing to target and
        // an accidental count on a huge table runs to completion.
        let count_row: PgRow = {
            let mut tx_guard = pg.lock_transaction().await?;
            if let Some(ref mut conn) = *tx_guard {
                let pid = fetch_backend_pid(conn).await?;
                track_query(&pg, options.query_id, pid).await;
                let outcome = count_query.fetch_one(&mut **conn).await;
                untrack_query(&pg, options.query_id).await;
                outcome
            } else {
                drop(tx_guard);
                let mut conn = pg
                    .pool
                    .acquire()
                    .await
                    .map_err(|e| EngineError::connection_failed(pg_error_message(&e)))?;
                let pid = fetch_backend_pid(&mut conn).await?;
                track_query(&pg, options.query_id, pid).await;
                let outcome = count_query.fetch_one(&mut *conn).await;
                untrack_query(&pg, options.query_id).await;
                outcome
            }
        }
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

        let total_rows: i64 = count_row
            .try_get("cnt")
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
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
            "SELECT * FROM {} {} ORDER BY {} LIMIT {} OFFSET {}",
            table_ref,
            data_where,
            plan.order_by(|col| quote_ident(col)),
            fetch_size,
            options.rows_to_skip()
        )
    } else {
        format!(
            "SELECT * FROM {}{}{} LIMIT {} OFFSET {}",
            table_ref, where_sql, order_sql, fetch_size, offset
        )
    };

    let data_query = params.bind(sqlx::query(sqlx::AssertSqlSafe(data_sql.as_str())));

    let (pg_rows, ctx) = {
        let mut tx_guard = pg.lock_transaction().await?;
        let mut pooled;
        let conn = match *tx_guard {
            Some(ref mut conn) => conn,
            None => {
                pooled = pg
                    .pool
                    .acquire()
                    .await
                    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
                &mut pooled
            }
        };
        let rows: Vec<PgRow> = data_query
            .fetch_all(&mut **conn)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
        let ctx = match rows.first() {
            Some(row) => load_decode_context(&mut **conn, row.columns()).await,
            None => DecodeContext::default(),
        };
        (rows, ctx)
    };

    let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

    let result = if pg_rows.is_empty() {
        let col_meta_sql = "SELECT column_name, data_type, is_nullable FROM information_schema.columns WHERE table_catalog = $1 AND table_schema = $2 AND table_name = $3 ORDER BY ordinal_position";
        let col_meta_rows: Vec<PgRow> = {
            let mut tx_guard = pg.lock_transaction().await?;
            if let Some(ref mut conn) = *tx_guard {
                sqlx::query(col_meta_sql)
                    .bind(&namespace.database)
                    .bind(schema_name)
                    .bind(table)
                    .fetch_all(&mut **conn)
                    .await
            } else {
                sqlx::query(col_meta_sql)
                    .bind(&namespace.database)
                    .bind(schema_name)
                    .bind(table)
                    .fetch_all(&pg.pool)
                    .await
            }
        }
        .unwrap_or_default();

        let columns: Vec<ColumnInfo> = col_meta_rows
            .iter()
            .filter_map(|r| {
                let name: String = r.try_get("column_name").ok()?;
                let data_type: String = r.try_get("data_type").ok()?;
                let is_nullable: String = r.try_get("is_nullable").ok()?;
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
        let (columns, rows) = columns_and_rows(&pg_rows, &ctx);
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
        // Minted from the last row actually returned, so the over-fetched row
        // that `from_optional_total` trimmed never becomes a boundary — it
        // would skip one row per page.
        let next_cursor = paginated
            .has_more
            .then(|| next_cursor_for(&paginated.result, plan))
            .flatten();
        paginated = paginated.with_keyset(next_cursor);
    }

    if !exact_count && options.wants_any_total() && options.estimate_matches_scope() {
        let (estimate, as_of) = pg_row_estimate(&pg.pool, schema_name, table).await;
        return Ok(paginated.with_estimate(estimate, as_of));
    }

    Ok(paginated)
}

/// Cursor for the page after `result`, or `None` when it cannot be built.
fn next_cursor_for(result: &QueryResult, plan: &KeysetPlan) -> Option<String> {
    let last = result.rows.last()?;
    let columns: Vec<String> = result
        .columns
        .iter()
        .map(|col| col.name.to_string())
        .collect();
    plan.mint(&columns, &last.values)
}

/// Planner row estimate from the catalog, with the freshness of the statistics
/// behind it. `reltuples` is -1 on a table that was never analyzed, and stale
/// after a bulk load — hence the timestamp travelling with the number.
async fn pg_row_estimate(pool: &PgPool, schema: &str, table: &str) -> (Option<u64>, Option<i64>) {
    let row: Option<(f32, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
        r#"
        SELECT c.reltuples,
               GREATEST(s.last_analyze, s.last_autoanalyze) AS analyzed_at
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        LEFT JOIN pg_stat_all_tables s ON s.relid = c.oid
        WHERE n.nspname = $1 AND c.relname = $2
        "#,
    )
    .bind(schema)
    .bind(table)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    match row {
        Some((reltuples, analyzed_at)) if reltuples >= 0.0 => (
            Some(reltuples as u64),
            analyzed_at.map(|ts| ts.timestamp_millis()),
        ),
        _ => (None, None),
    }
}

// Describe Table

// Namespaces & collections (default PG-compat implementation, matviews included)

/// Default `list_namespaces` implementation: lists every non-system schema in
/// the current database. Drivers with stricter exclusion lists (e.g. CockroachDB)
/// keep their own override.
pub async fn list_namespaces_default(
    sessions: &SessionMap,
    session: SessionId,
) -> EngineResult<Vec<Namespace>> {
    let pg = get_session(sessions, session).await?;
    let pool = &pg.pool;

    let current_db: (String,) = sqlx::query_as("SELECT current_database()")
        .fetch_one(pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    let rows: Vec<(String,)> = sqlx::query_as(
        r#"
        SELECT nspname
        FROM pg_catalog.pg_namespace
        WHERE nspname NOT IN ('information_schema', 'pg_catalog', 'pg_toast')
          AND nspname NOT LIKE 'pg_temp_%'
        ORDER BY nspname
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    Ok(rows
        .into_iter()
        .map(|(name,)| Namespace::with_schema(&current_db.0, name))
        .collect())
}

/// Default `list_collections` implementation: tables, views and materialized
/// views. Drivers without matview support (CockroachDB) keep their own override.
pub async fn list_collections_default(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    options: CollectionListOptions,
) -> EngineResult<CollectionList> {
    let pg = get_session(sessions, session).await?;
    let pool = &pg.pool;

    let schema = namespace.schema.as_deref().unwrap_or("public");
    let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

    let count_row: (i64,) = sqlx::query_as(
        r#"
        SELECT COUNT(*) FROM (
            SELECT table_name AS name
            FROM information_schema.tables
            WHERE table_schema = $1
            AND ($2 IS NULL OR table_name LIKE $3)
            UNION ALL
            SELECT matviewname AS name
            FROM pg_matviews
            WHERE schemaname = $1
            AND ($2 IS NULL OR matviewname LIKE $3)
        ) combined
        "#,
    )
    .bind(schema)
    .bind(&search_pattern)
    .bind(&search_pattern)
    .fetch_one(pool)
    .await
    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    let mut query_str = r#"
        SELECT name, ctype FROM (
            SELECT table_name AS name,
                CASE WHEN table_type = 'VIEW' THEN 'View' ELSE 'Table' END AS ctype
            FROM information_schema.tables
            WHERE table_schema = $1
            AND ($2 IS NULL OR table_name LIKE $3)
            UNION ALL
            SELECT matviewname AS name, 'MaterializedView' AS ctype
            FROM pg_matviews
            WHERE schemaname = $1
            AND ($2 IS NULL OR matviewname LIKE $3)
        ) combined ORDER BY name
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
        .bind(schema)
        .bind(&search_pattern)
        .bind(&search_pattern)
        .fetch_all(pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    let collections = rows
        .into_iter()
        .map(|(name, ctype)| {
            let collection_type = match ctype.as_str() {
                "View" => CollectionType::View,
                "MaterializedView" => CollectionType::MaterializedView,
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
        total_count: count_row.0 as u32,
    })
}

// Routines

pub async fn list_routines(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    options: RoutineListOptions,
) -> EngineResult<RoutineList> {
    let pg = get_session(sessions, session).await?;
    let pool = &pg.pool;
    let schema = namespace.schema.as_deref().unwrap_or("public");
    let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

    let type_filter = match &options.routine_type {
        Some(RoutineType::Function) => Some("f"),
        Some(RoutineType::Procedure) => Some("p"),
        None => None,
    };

    let count_row: (i64,) = sqlx::query_as(
        r#"
        SELECT COUNT(*)
        FROM pg_proc p JOIN pg_namespace n ON p.pronamespace = n.oid
        WHERE n.nspname = $1 AND p.prokind IN ('f', 'p')
        AND ($2 IS NULL OR p.proname LIKE $3)
        AND ($4 IS NULL OR p.prokind = $4)
        "#,
    )
    .bind(schema)
    .bind(&search_pattern)
    .bind(&search_pattern)
    .bind(&type_filter)
    .fetch_one(pool)
    .await
    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    let mut query_str = r#"
        SELECT p.proname::text, p.prokind::text,
               pg_get_function_identity_arguments(p.oid)::text,
               pg_get_function_result(p.oid)::text,
               l.lanname::text
        FROM pg_proc p JOIN pg_namespace n ON p.pronamespace = n.oid
        LEFT JOIN pg_language l ON p.prolang = l.oid
        WHERE n.nspname = $1 AND p.prokind IN ('f', 'p')
        AND ($2 IS NULL OR p.proname LIKE $3)
        AND ($4 IS NULL OR p.prokind = $4)
        ORDER BY p.proname
    "#
    .to_string();

    if let Some(limit) = options.page_size {
        query_str.push_str(&format!(" LIMIT {}", limit));
        if let Some(page) = options.page {
            query_str.push_str(&format!(" OFFSET {}", (page.max(1) - 1) * limit));
        }
    }

    let rows: Vec<(String, String, String, Option<String>, Option<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(query_str.as_str()))
            .bind(schema)
            .bind(&search_pattern)
            .bind(&search_pattern)
            .bind(&type_filter)
            .fetch_all(pool)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    let routines = rows
        .into_iter()
        .map(|(name, kind, args, return_type, language)| Routine {
            namespace: namespace.clone(),
            name,
            routine_type: if kind == "p" {
                RoutineType::Procedure
            } else {
                RoutineType::Function
            },
            arguments: args,
            return_type,
            language,
        })
        .collect();

    Ok(RoutineList {
        routines,
        total_count: count_row.0 as u32,
    })
}

pub async fn get_routine_definition(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    routine_name: &str,
    routine_type: RoutineType,
    arguments: Option<&str>,
) -> EngineResult<RoutineDefinition> {
    let pg = get_session(sessions, session).await?;
    let pool = &pg.pool;
    let schema = namespace.schema.as_deref().unwrap_or("public");

    let kind_filter = match routine_type {
        RoutineType::Function => "f",
        RoutineType::Procedure => "p",
    };

    let query = if arguments.is_some() {
        r#"
        SELECT p.proname::text, pg_get_functiondef(p.oid)::text, l.lanname::text,
               pg_get_function_identity_arguments(p.oid)::text, pg_get_function_result(p.oid)::text
        FROM pg_proc p JOIN pg_namespace n ON p.pronamespace = n.oid
        LEFT JOIN pg_language l ON p.prolang = l.oid
        WHERE n.nspname = $1 AND p.proname = $2 AND p.prokind = $3
        AND pg_get_function_identity_arguments(p.oid) = $4
        LIMIT 1
        "#
    } else {
        r#"
        SELECT p.proname::text, pg_get_functiondef(p.oid)::text, l.lanname::text,
               pg_get_function_identity_arguments(p.oid)::text, pg_get_function_result(p.oid)::text
        FROM pg_proc p JOIN pg_namespace n ON p.pronamespace = n.oid
        LEFT JOIN pg_language l ON p.prolang = l.oid
        WHERE n.nspname = $1 AND p.proname = $2 AND p.prokind = $3
        AND ($4::text IS NULL)
        LIMIT 1
        "#
    };

    let args_bind = arguments.unwrap_or("");

    let row: (
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    ) = sqlx::query_as(query)
        .bind(schema)
        .bind(routine_name)
        .bind(kind_filter)
        .bind(args_bind)
        .fetch_optional(pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?
        .ok_or_else(|| {
            EngineError::execution_error(format!(
                "Routine '{}' not found in schema '{}'",
                routine_name, schema
            ))
        })?;

    let (name, def, lang, args, ret) = row;
    Ok(RoutineDefinition {
        name,
        namespace: namespace.clone(),
        routine_type,
        definition: def
            .unwrap_or_else(|| format!("-- Could not retrieve definition for {}", routine_name)),
        language: lang,
        arguments: args,
        return_type: ret,
    })
}

pub async fn drop_routine(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    routine_name: &str,
    routine_type: RoutineType,
    arguments: Option<&str>,
) -> EngineResult<RoutineOperationResult> {
    let pg = get_session(sessions, session).await?;
    let schema = namespace.schema.as_deref().unwrap_or("public");

    let type_keyword = match routine_type {
        RoutineType::Function => "FUNCTION",
        RoutineType::Procedure => "PROCEDURE",
    };
    let args_clause = arguments.unwrap_or("");
    let sql = format!(
        "DROP {} {}.{}({})",
        type_keyword,
        quote_ident(schema),
        quote_ident(routine_name),
        args_clause
    );

    let start = Instant::now();
    sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&pg.pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    Ok(RoutineOperationResult {
        success: true,
        executed_command: sql,
        message: None,
        execution_time_ms: start.elapsed().as_millis() as f64,
    })
}

// Triggers

pub async fn list_triggers(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    options: TriggerListOptions,
) -> EngineResult<TriggerList> {
    let pg = get_session(sessions, session).await?;
    let pool = &pg.pool;
    let schema = namespace.schema.as_deref().unwrap_or("public");
    let search_pattern = options.search.as_ref().map(|s| format!("%{}%", s));

    let count_row: (i64,) = sqlx::query_as(
        r#"
        SELECT COUNT(DISTINCT t.tgname)
        FROM pg_trigger t
        JOIN pg_class c ON t.tgrelid = c.oid
        JOIN pg_namespace n ON c.relnamespace = n.oid
        WHERE n.nspname = $1 AND NOT t.tgisinternal
        AND ($2::text IS NULL OR t.tgname::text ILIKE $2)
        "#,
    )
    .bind(schema)
    .bind(&search_pattern)
    .fetch_one(pool)
    .await
    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    let mut query_str = r#"
        SELECT t.tgname::text, c.relname::text, t.tgtype::int,
               t.tgenabled::text, p.proname::text
        FROM pg_trigger t
        JOIN pg_class c ON t.tgrelid = c.oid
        JOIN pg_namespace n ON c.relnamespace = n.oid
        JOIN pg_proc p ON t.tgfoid = p.oid
        WHERE n.nspname = $1 AND NOT t.tgisinternal
        AND ($2::text IS NULL OR t.tgname::text ILIKE $2)
        ORDER BY t.tgname
    "#
    .to_string();

    if let Some(limit) = options.page_size {
        query_str.push_str(&format!(" LIMIT {}", limit));
        if let Some(page) = options.page {
            query_str.push_str(&format!(" OFFSET {}", (page.max(1) - 1) * limit));
        }
    }

    let rows: Vec<(String, String, i32, String, String)> =
        sqlx::query_as(sqlx::AssertSqlSafe(query_str.as_str()))
            .bind(schema)
            .bind(&search_pattern)
            .fetch_all(pool)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    let triggers = rows
        .into_iter()
        .map(
            |(name, table_name, tg_type, enabled_char, function_name)| Trigger {
                namespace: namespace.clone(),
                name,
                table_name,
                timing: decode_trigger_timing(tg_type),
                events: decode_trigger_events(tg_type),
                enabled: enabled_char != "D",
                function_name: Some(function_name),
            },
        )
        .collect();

    Ok(TriggerList {
        triggers,
        total_count: count_row.0 as u32,
    })
}

pub async fn get_trigger_definition(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    trigger_name: &str,
) -> EngineResult<TriggerDefinition> {
    let pg = get_session(sessions, session).await?;
    let schema = namespace.schema.as_deref().unwrap_or("public");

    let row: (String, String, i32, String, String, String) = sqlx::query_as(
        r#"
        SELECT t.tgname::text, c.relname::text, t.tgtype::int,
               t.tgenabled::text, p.proname::text, pg_get_triggerdef(t.oid)::text
        FROM pg_trigger t
        JOIN pg_class c ON t.tgrelid = c.oid
        JOIN pg_namespace n ON c.relnamespace = n.oid
        JOIN pg_proc p ON t.tgfoid = p.oid
        WHERE n.nspname = $1 AND t.tgname = $2 AND NOT t.tgisinternal
        LIMIT 1
        "#,
    )
    .bind(schema)
    .bind(trigger_name)
    .fetch_optional(&pg.pool)
    .await
    .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?
    .ok_or_else(|| EngineError::execution_error("Trigger not found"))?;

    let (name, table_name, tg_type, enabled_char, function_name, definition) = row;

    Ok(TriggerDefinition {
        name,
        namespace: namespace.clone(),
        table_name,
        timing: decode_trigger_timing(tg_type),
        events: decode_trigger_events(tg_type),
        definition,
        enabled: enabled_char != "D",
        function_name: Some(function_name),
    })
}

pub async fn drop_trigger(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    trigger_name: &str,
    table_name: &str,
) -> EngineResult<TriggerOperationResult> {
    let pg = get_session(sessions, session).await?;
    let schema = namespace.schema.as_deref().unwrap_or("public");

    let sql = format!(
        "DROP TRIGGER {} ON {}.{}",
        quote_ident(trigger_name),
        quote_ident(schema),
        quote_ident(table_name)
    );

    let start = Instant::now();
    sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&pg.pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    Ok(TriggerOperationResult {
        success: true,
        executed_command: sql,
        message: None,
        execution_time_ms: start.elapsed().as_millis() as f64,
    })
}

pub async fn toggle_trigger(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    trigger_name: &str,
    table_name: &str,
    enable: bool,
) -> EngineResult<TriggerOperationResult> {
    let pg = get_session(sessions, session).await?;
    let schema = namespace.schema.as_deref().unwrap_or("public");

    let action = if enable { "ENABLE" } else { "DISABLE" };
    let sql = format!(
        "ALTER TABLE {}.{} {} TRIGGER {}",
        quote_ident(schema),
        quote_ident(table_name),
        action,
        quote_ident(trigger_name)
    );

    let start = Instant::now();
    sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&pg.pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

    Ok(TriggerOperationResult {
        success: true,
        executed_command: sql,
        message: None,
        execution_time_ms: start.elapsed().as_millis() as f64,
    })
}

// Schema operations

pub async fn create_schema(
    sessions: &SessionMap,
    session: SessionId,
    name: &str,
    driver_label: &str,
) -> EngineResult<()> {
    let pg = get_session(sessions, session).await?;

    if name.is_empty() || name.len() > 63 {
        return Err(EngineError::validation(
            "Schema name must be between 1 and 63 characters",
        ));
    }

    let query = format!("CREATE SCHEMA {}", quote_ident(name));
    sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .execute(&pg.pool)
        .await
        .map_err(|e| {
            tracing::error!("{}: Failed to create schema: {}", driver_label, e);
            let msg = pg_error_message(&e);
            if msg.contains("permission denied") {
                EngineError::auth_failed(format!("Permission denied: {}", msg))
            } else if msg.contains("exists") {
                EngineError::validation(format!("Schema '{}' already exists", name))
            } else {
                EngineError::execution_error(msg)
            }
        })?;

    Ok(())
}

pub async fn drop_schema(
    sessions: &SessionMap,
    session: SessionId,
    name: &str,
    driver_label: &str,
) -> EngineResult<()> {
    let pg = get_session(sessions, session).await?;

    if name.is_empty() || name.len() > 63 {
        return Err(EngineError::validation(
            "Schema name must be between 1 and 63 characters",
        ));
    }

    let query = format!("DROP SCHEMA {} CASCADE", quote_ident(name));
    sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .execute(&pg.pool)
        .await
        .map_err(|e| {
            tracing::error!("{}: Failed to drop schema: {}", driver_label, e);
            let msg = pg_error_message(&e);
            if msg.contains("permission denied") {
                EngineError::auth_failed(format!("Permission denied: {}", msg))
            } else if msg.contains("does not exist") {
                EngineError::validation(format!("Schema '{}' does not exist", name))
            } else {
                EngineError::execution_error(msg)
            }
        })?;

    tracing::info!("{}: Successfully dropped schema '{}'", driver_label, name);
    Ok(())
}

// Internal helpers

async fn load_types(
    conn: &mut PgConnection,
    namespace: &Namespace,
    table: &str,
) -> EngineResult<ColumnTypes> {
    let schema = namespace.schema.as_deref().unwrap_or("public");
    ColumnTypes::load(conn, schema, table)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))
}

fn key_predicates(params: &mut Params, keys: &[&String], row: &RowData) -> Vec<String> {
    keys.iter()
        .map(|k| format!("{}={}", quote_ident(k), params.push(k, &row.columns[*k])))
        .collect()
}

fn qualified_table_name(namespace: &Namespace, table: &str, include_database: bool) -> String {
    if include_database {
        let schema = namespace.schema.as_deref().unwrap_or("main");
        format!(
            "{}.{}.{}",
            quote_ident(&namespace.database),
            quote_ident(schema),
            quote_ident(table)
        )
    } else if let Some(schema) = &namespace.schema {
        format!("{}.{}", quote_ident(schema), quote_ident(table))
    } else {
        quote_ident(table)
    }
}

fn decode_trigger_timing(tg_type: i32) -> TriggerTiming {
    if tg_type & (1 << 6) != 0 {
        TriggerTiming::InsteadOf
    } else if tg_type & (1 << 1) != 0 {
        TriggerTiming::Before
    } else {
        TriggerTiming::After
    }
}

fn decode_trigger_events(tg_type: i32) -> Vec<TriggerEvent> {
    let mut events = Vec::new();
    if tg_type & (1 << 2) != 0 {
        events.push(TriggerEvent::Insert);
    }
    if tg_type & (1 << 3) != 0 {
        events.push(TriggerEvent::Delete);
    }
    if tg_type & (1 << 4) != 0 {
        events.push(TriggerEvent::Update);
    }
    if tg_type & (1 << 5) != 0 {
        events.push(TriggerEvent::Truncate);
    }
    events
}

// Connection string builder

/// Characters that would end the path segment or be misread inside it. `:` and
/// `@` stay literal — MotherDuck's `md:` database relies on it.
const DB_SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

pub fn build_pg_connection_string(config: &ConnectionConfig, default_db: &str) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

    let db = config.database.as_deref().unwrap_or(default_db);

    // Explicit ssl_mode wins; otherwise derive a sslmode from the boolean.
    let ssl_mode =
        config
            .ssl_mode
            .as_deref()
            .unwrap_or(if config.ssl { "require" } else { "disable" });

    let encoded_user = utf8_percent_encode(&config.username, NON_ALPHANUMERIC);
    let encoded_pass = utf8_percent_encode(&config.password, NON_ALPHANUMERIC);
    let encoded_db = utf8_percent_encode(db, DB_SEGMENT);

    let mut conn_str = format!(
        "postgres://{}:{}@{}:{}/{}?sslmode={}",
        encoded_user,
        encoded_pass,
        qore_core::types::host_for_url(&config.host),
        config.port,
        encoded_db,
        ssl_mode
    );

    if ssl_mode != "disable" {
        for (key, path) in [
            ("sslrootcert", &config.ssl_ca_cert),
            ("sslcert", &config.ssl_client_cert),
            ("sslkey", &config.ssl_client_key),
        ] {
            if let Some(path) = path.as_deref().filter(|p| !p.is_empty()) {
                conn_str.push_str(&format!(
                    "&{key}={}",
                    utf8_percent_encode(path, NON_ALPHANUMERIC)
                ));
            }
        }
    }

    conn_str
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duckdb_table_names_include_catalog_and_schema() {
        let namespace = Namespace::with_schema("analytics", "sales");
        assert_eq!(
            qualified_table_name(&namespace, "orders", true),
            "\"analytics\".\"sales\".\"orders\""
        );
    }

    #[test]
    fn postgres_table_names_remain_schema_qualified() {
        let namespace = Namespace::with_schema("application", "public");
        assert_eq!(
            qualified_table_name(&namespace, "users", false),
            "\"public\".\"users\""
        );
    }

    #[test]
    fn motherduck_namespace_selects_catalog_and_schema() {
        let namespace = Namespace::with_schema("analytics", "sales");
        assert_eq!(
            namespace_statement("motherduck", Some(&namespace), false).as_deref(),
            Some("USE \"analytics\".\"sales\"")
        );
    }

    #[test]
    fn tls_files_reach_the_connection_string_encoded() {
        use std::str::FromStr;

        let config = ConnectionConfig {
            host: "db".into(),
            port: 5432,
            username: "app".into(),
            ssl: true,
            ssl_mode: Some("verify-full".into()),
            ssl_ca_cert: Some("/certs/ca.crt".into()),
            ssl_client_cert: Some(r"C:\Users\me\My Certs\client&1.crt".into()),
            ssl_client_key: Some("/certs/client#key.pem".into()),
            ..Default::default()
        };
        let conn_str = build_pg_connection_string(&config, "postgres");
        assert!(conn_str.contains("sslmode=verify-full"));

        let (_, query) = conn_str.split_once('?').unwrap();
        let params: HashMap<&str, String> = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| {
                (
                    k,
                    percent_encoding::percent_decode_str(v)
                        .decode_utf8_lossy()
                        .into_owned(),
                )
            })
            .collect();
        assert_eq!(params["sslrootcert"], "/certs/ca.crt");
        assert_eq!(params["sslcert"], r"C:\Users\me\My Certs\client&1.crt");
        assert_eq!(params["sslkey"], "/certs/client#key.pem");
        PgConnectOptions::from_str(&conn_str).unwrap();

        let disabled = build_pg_connection_string(
            &ConnectionConfig {
                ssl: false,
                ssl_mode: None,
                ..config
            },
            "postgres",
        );
        assert!(!disabled.contains("sslcert"), "{disabled}");
    }

    #[test]
    fn postgres_namespace_keeps_search_path_behavior() {
        let namespace = Namespace::with_schema("application", "private");
        assert_eq!(
            namespace_statement("postgres", Some(&namespace), true).as_deref(),
            Some("SET LOCAL search_path TO \"private\", public")
        );
    }
}
