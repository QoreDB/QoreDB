// SPDX-License-Identifier: Apache-2.0

//! MariaDB Driver
//!
//! Thin wrapper over the MySQL driver that provides MariaDB-specific behavior.
//! MariaDB uses the same wire protocol and information_schema as MySQL, but
//! differs in system schema presence, storage engines (Aria), and some features.

use std::time::Instant;

use async_trait::async_trait;
use sqlx::Row as SqlxRow;

use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::{DataEngine, StreamSender};
use qore_core::types::{
    CancelSupport, CollectionList, CollectionListOptions, ConnectionConfig, CreationOptions,
    DriverCapabilities, EventDefinition, EventList, EventListOptions, EventOperationResult,
    ForeignKey, MaintenanceOperationInfo, MaintenanceRequest, MaintenanceResult, Namespace,
    PaginatedQueryResult, PaginationCapability, QueryId, QueryResult, RoutineDefinition,
    RoutineList, RoutineListOptions, RoutineOperationResult, RoutineType, RowData, Sequence,
    SequenceDefinition, SequenceList, SequenceListOptions, SequenceOperationResult, SessionId,
    TableQueryOptions, TableSchema, TriggerDefinition, TriggerList, TriggerListOptions,
    TriggerOperationResult, TruncateAllResult, Value,
};

use super::mysql::MySqlDriver;

/// MariaDB driver — delegates to MySqlDriver with MariaDB-specific overrides.
pub struct MariaDbDriver {
    inner: MySqlDriver,
}

impl MariaDbDriver {
    pub fn new() -> Self {
        Self {
            inner: MySqlDriver::new(),
        }
    }
}

impl Default for MariaDbDriver {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DataEngine for MariaDbDriver {
    fn driver_id(&self) -> &'static str {
        "mariadb"
    }

    fn driver_name(&self) -> &'static str {
        "MariaDB"
    }

    async fn test_connection(&self, config: &ConnectionConfig) -> EngineResult<()> {
        self.inner.test_connection(config).await
    }

    async fn connect(&self, config: &ConnectionConfig) -> EngineResult<SessionId> {
        self.inner.connect(config).await
    }

    async fn disconnect(&self, session: SessionId) -> EngineResult<()> {
        self.inner.disconnect(session).await
    }

    async fn ping(&self, session: SessionId) -> EngineResult<()> {
        self.inner.ping(session).await
    }

    /// MariaDB-specific namespace filtering.
    /// Unlike MySQL, MariaDB may not have `performance_schema` or `sys` enabled by default.
    /// We filter only the guaranteed system schemas.
    async fn list_namespaces(&self, session: SessionId) -> EngineResult<Vec<Namespace>> {
        let mysql_session = self.inner.get_session(session).await?;
        let pool = &mysql_session.pool;

        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata")
                .fetch_all(pool)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

        // MariaDB system schemas — performance_schema and sys are optional
        let system_dbs = ["information_schema", "mysql"];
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
        self.inner
            .list_collections(session, namespace, options)
            .await
    }

    fn supports_routines(&self) -> bool {
        true
    }

    async fn list_routines(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: RoutineListOptions,
    ) -> EngineResult<RoutineList> {
        self.inner.list_routines(session, namespace, options).await
    }

    async fn get_routine_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        routine_name: &str,
        routine_type: RoutineType,
        arguments: Option<&str>,
    ) -> EngineResult<RoutineDefinition> {
        self.inner
            .get_routine_definition(session, namespace, routine_name, routine_type, arguments)
            .await
    }

    async fn drop_routine(
        &self,
        session: SessionId,
        namespace: &Namespace,
        routine_name: &str,
        routine_type: RoutineType,
        arguments: Option<&str>,
    ) -> EngineResult<RoutineOperationResult> {
        self.inner
            .drop_routine(session, namespace, routine_name, routine_type, arguments)
            .await
    }

    fn supports_triggers(&self) -> bool {
        true
    }

    async fn list_triggers(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: TriggerListOptions,
    ) -> EngineResult<TriggerList> {
        self.inner.list_triggers(session, namespace, options).await
    }

    async fn get_trigger_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
    ) -> EngineResult<TriggerDefinition> {
        self.inner
            .get_trigger_definition(session, namespace, trigger_name)
            .await
    }

    async fn drop_trigger(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
        table_name: &str,
    ) -> EngineResult<TriggerOperationResult> {
        self.inner
            .drop_trigger(session, namespace, trigger_name, table_name)
            .await
    }

    fn supports_events(&self) -> bool {
        true
    }

    async fn list_events(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: EventListOptions,
    ) -> EngineResult<EventList> {
        self.inner.list_events(session, namespace, options).await
    }

    async fn get_event_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        event_name: &str,
    ) -> EngineResult<EventDefinition> {
        self.inner
            .get_event_definition(session, namespace, event_name)
            .await
    }

    async fn drop_event(
        &self,
        session: SessionId,
        namespace: &Namespace,
        event_name: &str,
    ) -> EngineResult<EventOperationResult> {
        self.inner.drop_event(session, namespace, event_name).await
    }

    fn supports_sequences(&self) -> bool {
        true
    }

    async fn list_sequences(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: SequenceListOptions,
    ) -> EngineResult<SequenceList> {
        let mysql_session = self.inner.get_session(session).await?;
        let pool = &mysql_session.pool;

        let search = options.search.unwrap_or_default();
        let page = options.page.unwrap_or(1).max(1);
        let page_size = options.page_size.unwrap_or(100).min(1000) as i64;
        let offset = ((page - 1) as i64) * page_size;
        let database = namespace.database.clone();

        // Wrap the search pattern with `%...%` and escape LIKE wildcards (`%`,
        // `_`, `\\`) so a user typing `50%` doesn't match every row containing
        // `50`. We bind the resulting string — sqlx parameterises it safely
        // regardless of `NO_BACKSLASH_ESCAPES` mode (cf. B3-C1 / B3-H5).
        let like_pattern = if search.is_empty() {
            None
        } else {
            let escaped = search
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            Some(format!("%{}%", escaped))
        };

        let total_count = if let Some(pattern) = like_pattern.as_ref() {
            let (cnt,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM information_schema.SEQUENCES \
                 WHERE SEQUENCE_SCHEMA = ? AND SEQUENCE_NAME LIKE ?",
            )
            .bind(&database)
            .bind(pattern)
            .fetch_one(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
            cnt as u32
        } else {
            let (cnt,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM information_schema.SEQUENCES WHERE SEQUENCE_SCHEMA = ?",
            )
            .bind(&database)
            .fetch_one(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
            cnt as u32
        };

        let rows = if let Some(pattern) = like_pattern.as_ref() {
            sqlx::query(
                "SELECT SEQUENCE_NAME, DATA_TYPE, START_VALUE, MINIMUM_VALUE, \
                 MAXIMUM_VALUE, `INCREMENT`, CYCLE_OPTION, CACHE_SIZE \
                 FROM information_schema.SEQUENCES \
                 WHERE SEQUENCE_SCHEMA = ? AND SEQUENCE_NAME LIKE ? \
                 ORDER BY SEQUENCE_NAME LIMIT ? OFFSET ?",
            )
            .bind(&database)
            .bind(pattern)
            .bind(page_size)
            .bind(offset)
            .fetch_all(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
        } else {
            sqlx::query(
                "SELECT SEQUENCE_NAME, DATA_TYPE, START_VALUE, MINIMUM_VALUE, \
                 MAXIMUM_VALUE, `INCREMENT`, CYCLE_OPTION, CACHE_SIZE \
                 FROM information_schema.SEQUENCES \
                 WHERE SEQUENCE_SCHEMA = ? \
                 ORDER BY SEQUENCE_NAME LIMIT ? OFFSET ?",
            )
            .bind(&database)
            .bind(page_size)
            .bind(offset)
            .fetch_all(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
        };

        let sequences = rows
            .into_iter()
            .map(|row| {
                let name: String = row.get("SEQUENCE_NAME");
                let data_type: String = row.get("DATA_TYPE");
                let start_value: i64 = row.get("START_VALUE");
                let min_value: i64 = row.get("MINIMUM_VALUE");
                let max_value: i64 = row.get("MAXIMUM_VALUE");
                let increment: i64 = row.get("INCREMENT");
                let cycle_option: String = row.get("CYCLE_OPTION");
                let cache_size: i64 = row.get("CACHE_SIZE");

                Sequence {
                    namespace: namespace.clone(),
                    name,
                    data_type,
                    start_value,
                    min_value,
                    max_value,
                    increment,
                    cycle: cycle_option == "1",
                    cache_size,
                }
            })
            .collect();

        Ok(SequenceList {
            sequences,
            total_count,
        })
    }

    async fn get_sequence_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        sequence_name: &str,
    ) -> EngineResult<SequenceDefinition> {
        let mysql_session = self.inner.get_session(session).await?;
        let pool = &mysql_session.pool;

        // SHOW CREATE SEQUENCE resolves the name against the current database, so USE it first.
        let use_sql = format!("USE `{}`", namespace.database.replace('`', "``"));
        sqlx::query(sqlx::AssertSqlSafe(use_sql.as_str()))
            .execute(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let query = format!(
            "SHOW CREATE SEQUENCE `{}`",
            sequence_name.replace('`', "``")
        );

        let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
            .fetch_one(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        // SHOW CREATE SEQUENCE returns columns: Table, Create Table
        let definition: String = row.try_get(1).unwrap_or_default();

        Ok(SequenceDefinition {
            name: sequence_name.to_string(),
            namespace: namespace.clone(),
            definition,
        })
    }

    async fn drop_sequence(
        &self,
        session: SessionId,
        namespace: &Namespace,
        sequence_name: &str,
    ) -> EngineResult<SequenceOperationResult> {
        let mysql_session = self.inner.get_session(session).await?;
        let pool = &mysql_session.pool;

        let sql = format!(
            "DROP SEQUENCE `{}`.`{}`",
            namespace.database.replace('`', "``"),
            sequence_name.replace('`', "``")
        );

        let start = Instant::now();
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(pool)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;

        Ok(SequenceOperationResult {
            success: true,
            executed_command: sql,
            message: Some(format!("Sequence `{}` dropped successfully", sequence_name)),
            execution_time_ms: elapsed,
        })
    }

    async fn get_creation_options(&self, session: SessionId) -> EngineResult<CreationOptions> {
        self.inner.get_creation_options(session).await
    }

    async fn create_database(
        &self,
        session: SessionId,
        name: &str,
        options: Option<Value>,
    ) -> EngineResult<()> {
        self.inner.create_database(session, name, options).await
    }

    async fn drop_database(&self, session: SessionId, name: &str) -> EngineResult<()> {
        self.inner.drop_database(session, name).await
    }

    async fn execute(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        self.inner.execute(session, query, query_id).await
    }

    async fn execute_in_namespace(
        &self,
        session: SessionId,
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        self.inner
            .execute_in_namespace(session, namespace, query, query_id)
            .await
    }

    async fn execute_stream(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        self.inner
            .execute_stream(session, query, query_id, sender)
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
        self.inner
            .execute_stream_in_namespace(session, namespace, query, query_id, sender)
            .await
    }

    async fn describe_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
    ) -> EngineResult<TableSchema> {
        self.inner.describe_table(session, namespace, table).await
    }

    async fn preview_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        self.inner
            .preview_table(session, namespace, table, limit)
            .await
    }

    async fn query_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        options: TableQueryOptions,
    ) -> EngineResult<PaginatedQueryResult> {
        self.inner
            .query_table(session, namespace, table, options)
            .await
    }

    async fn peek_foreign_key(
        &self,
        session: SessionId,
        namespace: &Namespace,
        foreign_key: &ForeignKey,
        value: &Value,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        self.inner
            .peek_foreign_key(session, namespace, foreign_key, value, limit)
            .await
    }

    async fn cancel(&self, session: SessionId, query_id: Option<QueryId>) -> EngineResult<()> {
        self.inner.cancel(session, query_id).await
    }

    fn cancel_support(&self) -> CancelSupport {
        self.inner.cancel_support()
    }

    async fn begin_transaction(&self, session: SessionId) -> EngineResult<()> {
        self.inner.begin_transaction(session).await
    }

    async fn begin_transaction_with(
        &self,
        session: SessionId,
        statement: &str,
    ) -> EngineResult<()> {
        self.inner.begin_transaction_with(session, statement).await
    }

    async fn pin_connection(
        &self,
        session: SessionId,
        namespace: Option<&Namespace>,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        self.inner
            .pin_connection(session, namespace, query_id)
            .await
    }

    async fn release_connection(
        &self,
        session: SessionId,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        self.inner.release_connection(session, query_id).await
    }

    async fn set_read_only(&self, session: SessionId, read_only: bool) {
        self.inner.set_read_only(session, read_only).await;
    }

    async fn has_open_transaction(&self, session: SessionId) -> Option<bool> {
        self.inner.has_open_transaction(session).await
    }

    async fn commit(&self, session: SessionId) -> EngineResult<()> {
        self.inner.commit(session).await
    }

    async fn rollback(&self, session: SessionId) -> EngineResult<()> {
        self.inner.rollback(session).await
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
        namespace: &Namespace,
        table: &str,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        self.inner.insert_row(session, namespace, table, data).await
    }

    async fn update_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        self.inner
            .update_row(session, namespace, table, primary_key, data)
            .await
    }

    async fn delete_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
    ) -> EngineResult<QueryResult> {
        self.inner
            .delete_row(session, namespace, table, primary_key)
            .await
    }

    fn supports_mutations(&self) -> bool {
        true
    }

    // MariaDB supports all MySQL maintenance ops plus the Aria storage engine.

    fn supports_maintenance(&self) -> bool {
        true
    }

    async fn list_maintenance_operations(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
    ) -> EngineResult<Vec<MaintenanceOperationInfo>> {
        self.inner
            .list_maintenance_operations(session, namespace, table)
            .await
    }

    async fn run_maintenance(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        request: &MaintenanceRequest,
    ) -> EngineResult<MaintenanceResult> {
        self.inner
            .run_maintenance(session, namespace, table, request)
            .await
    }

    fn supports_truncate_all(&self) -> bool {
        self.inner.supports_truncate_all()
    }

    async fn truncate_all(
        &self,
        session: SessionId,
        namespace: &Namespace,
    ) -> EngineResult<TruncateAllResult> {
        self.inner.truncate_all(session, namespace).await
    }

    fn pagination_capability(&self) -> PaginationCapability {
        self.inner.pagination_capability()
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            transactions: true,
            mutations: true,
            cancel: CancelSupport::Driver,
            supports_ssh: true,
            schema: true,
            streaming: true,
            explain: true,
            explain_prefix: self.explain_prefix().map(str::to_string),
            maintenance: true,
            row_history: self.supports_safe_row_capture(),
            pagination: self.pagination_capability(),
        }
    }
}
