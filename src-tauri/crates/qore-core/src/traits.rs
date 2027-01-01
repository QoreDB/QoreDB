// SPDX-License-Identifier: Apache-2.0

//! `DataEngine` — the trait every database driver implements. Defines the
//! universal surface for connections, queries, schema, and sessions across
//! SQL and NoSQL engines.

use async_trait::async_trait;

use crate::error::{EngineError, EngineResult};
use crate::types::{
    CancelSupport, CollectionList, CollectionListOptions, ColumnInfo, ConnectionConfig,
    CreationOptions, DriverCapabilities, EventDefinition, EventList, EventListOptions,
    EventOperationResult, ForeignKey, Hypertable, MaintenanceOperationInfo, MaintenanceRequest,
    MaintenanceResult, Namespace, PaginatedQueryResult, PaginationCapability, QueryId, QueryResult,
    RoutineDefinition, RoutineList, RoutineListOptions, RoutineOperationResult, RoutineType, Row,
    RowData, SequenceDefinition, SequenceList, SequenceListOptions, SequenceOperationResult,
    SessionId, TableQueryOptions, TableSchema, TriggerDefinition, TriggerList, TriggerListOptions,
    TriggerOperationResult, TruncateAllResult, Value,
};

/// Events emitted during query streaming
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Column definitions (emitted once at the start)
    Columns(Vec<ColumnInfo>),
    /// A single data row
    Row(Row),
    /// A batch of data rows
    RowBatch(Vec<Row>),
    /// Error occurred during streaming
    Error(String),
    /// Streaming complete. Contains affected rows count if applicable.
    Done(u64),
}

/// Sender for streaming events
pub type StreamSender = tokio::sync::mpsc::Sender<StreamEvent>;

/// Universal database driver interface. One implementor per backend
/// (PostgreSQL, MySQL, MongoDB, …).
#[async_trait]
pub trait DataEngine: Send + Sync {
    /// Returns the unique identifier for this driver (e.g., "postgres", "mysql", "mongodb")
    fn driver_id(&self) -> &'static str;

    /// Returns a human-readable name for this driver
    fn driver_name(&self) -> &'static str;

    /// Local branches of a database, for the engines that can hold one.
    fn branches(&self) -> Option<&dyn crate::branch::BranchEngine> {
        None
    }

    /// Tests the connection without establishing a persistent session
    ///
    /// Use this to validate credentials before saving a connection.
    async fn test_connection(&self, config: &ConnectionConfig) -> EngineResult<()>;

    /// Establishes a connection and returns a session identifier
    ///
    /// The session ID is used for all subsequent operations on this connection.
    async fn connect(&self, config: &ConnectionConfig) -> EngineResult<SessionId>;

    /// Closes a session and releases associated resources
    async fn disconnect(&self, session: SessionId) -> EngineResult<()>;

    /// Lightweight health check for an active session.
    ///
    /// Returns `Ok(())` if the connection is alive, or an error if unreachable.
    /// Used by the keep-alive monitor to detect stale connections.
    async fn ping(&self, session: SessionId) -> EngineResult<()>;

    /// Lists all namespaces (databases/schemas) accessible in this session
    async fn list_namespaces(&self, session: SessionId) -> EngineResult<Vec<Namespace>>;

    /// Lists all collections (tables/views/collections) in a namespace
    async fn list_collections(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: CollectionListOptions,
    ) -> EngineResult<CollectionList>;

    /// Lists routines (functions/procedures) in a namespace.
    /// Default returns empty list for drivers without routine support.
    async fn list_routines(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: RoutineListOptions,
    ) -> EngineResult<RoutineList> {
        let _ = (session, namespace, options);
        Ok(RoutineList {
            routines: Vec::new(),
            total_count: 0,
        })
    }

    /// Check if the driver supports routines (functions/procedures).
    fn supports_routines(&self) -> bool {
        false
    }

    /// Gets the full definition (CREATE statement) of a routine.
    /// Default returns NotSupported.
    async fn get_routine_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        routine_name: &str,
        routine_type: RoutineType,
        arguments: Option<&str>,
    ) -> EngineResult<RoutineDefinition> {
        let _ = (session, namespace, routine_name, routine_type, arguments);
        Err(EngineError::not_supported(
            "Getting routine definitions is not supported by this driver",
        ))
    }

    /// Drops a routine (function or procedure).
    /// Default returns NotSupported.
    async fn drop_routine(
        &self,
        session: SessionId,
        namespace: &Namespace,
        routine_name: &str,
        routine_type: RoutineType,
        arguments: Option<&str>,
    ) -> EngineResult<RoutineOperationResult> {
        let _ = (session, namespace, routine_name, routine_type, arguments);
        Err(EngineError::not_supported(
            "Dropping routines is not supported by this driver",
        ))
    }

    /// Lists sequences in a namespace (MariaDB 10.3+).
    /// Default returns empty list for drivers without sequence support.
    async fn list_sequences(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: SequenceListOptions,
    ) -> EngineResult<SequenceList> {
        let _ = (session, namespace, options);
        Ok(SequenceList {
            sequences: Vec::new(),
            total_count: 0,
        })
    }

    /// Check if the driver supports sequences.
    fn supports_sequences(&self) -> bool {
        false
    }

    /// Gets the full definition (CREATE statement) of a sequence.
    /// Default returns NotSupported.
    async fn get_sequence_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        sequence_name: &str,
    ) -> EngineResult<SequenceDefinition> {
        let _ = (session, namespace, sequence_name);
        Err(EngineError::not_supported(
            "Getting sequence definitions is not supported by this driver",
        ))
    }

    /// Drops a sequence.
    /// Default returns NotSupported.
    async fn drop_sequence(
        &self,
        session: SessionId,
        namespace: &Namespace,
        sequence_name: &str,
    ) -> EngineResult<SequenceOperationResult> {
        let _ = (session, namespace, sequence_name);
        Err(EngineError::not_supported(
            "Dropping sequences is not supported by this driver",
        ))
    }

    /// Lists triggers in a namespace.
    /// Default returns empty list for drivers without trigger support.
    async fn list_triggers(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: TriggerListOptions,
    ) -> EngineResult<TriggerList> {
        let _ = (session, namespace, options);
        Ok(TriggerList {
            triggers: Vec::new(),
            total_count: 0,
        })
    }

    /// Check if the driver supports triggers.
    fn supports_triggers(&self) -> bool {
        false
    }

    /// TimescaleDB hypertables of a namespace. Empty for every other engine
    /// and when the extension is not installed.
    async fn list_hypertables(
        &self,
        session: SessionId,
        namespace: &Namespace,
    ) -> EngineResult<Vec<Hypertable>> {
        let _ = (session, namespace);
        Ok(Vec::new())
    }

    /// Lists scheduled events in a namespace (MySQL only).
    /// Default returns empty list for drivers without event support.
    async fn list_events(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: EventListOptions,
    ) -> EngineResult<EventList> {
        let _ = (session, namespace, options);
        Ok(EventList {
            events: Vec::new(),
            total_count: 0,
        })
    }

    /// Check if the driver supports scheduled events.
    fn supports_events(&self) -> bool {
        false
    }

    /// Gets the full definition (CREATE statement) of a trigger.
    /// Default returns NotSupported.
    async fn get_trigger_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
    ) -> EngineResult<TriggerDefinition> {
        let _ = (session, namespace, trigger_name);
        Err(EngineError::not_supported(
            "Getting trigger definitions is not supported by this driver",
        ))
    }

    /// Drops a trigger.
    /// Default returns NotSupported.
    async fn drop_trigger(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
        table_name: &str,
    ) -> EngineResult<TriggerOperationResult> {
        let _ = (session, namespace, trigger_name, table_name);
        Err(EngineError::not_supported(
            "Dropping triggers is not supported by this driver",
        ))
    }

    /// Enables or disables a trigger.
    /// Default returns NotSupported.
    async fn toggle_trigger(
        &self,
        session: SessionId,
        namespace: &Namespace,
        trigger_name: &str,
        table_name: &str,
        enable: bool,
    ) -> EngineResult<TriggerOperationResult> {
        let _ = (session, namespace, trigger_name, table_name, enable);
        Err(EngineError::not_supported(
            "Toggling triggers is not supported by this driver",
        ))
    }

    /// Gets the full definition (CREATE statement) of a scheduled event.
    /// Default returns NotSupported.
    async fn get_event_definition(
        &self,
        session: SessionId,
        namespace: &Namespace,
        event_name: &str,
    ) -> EngineResult<EventDefinition> {
        let _ = (session, namespace, event_name);
        Err(EngineError::not_supported(
            "Getting event definitions is not supported by this driver",
        ))
    }

    /// Drops a scheduled event.
    /// Default returns NotSupported.
    async fn drop_event(
        &self,
        session: SessionId,
        namespace: &Namespace,
        event_name: &str,
    ) -> EngineResult<EventOperationResult> {
        let _ = (session, namespace, event_name);
        Err(EngineError::not_supported(
            "Dropping events is not supported by this driver",
        ))
    }

    /// Returns the options available when creating a database (charsets, collations, etc.).
    /// Default implementation returns empty options (no driver-specific choices).
    async fn get_creation_options(&self, session: SessionId) -> EngineResult<CreationOptions> {
        let _ = session;
        Ok(CreationOptions {
            charsets: Vec::new(),
        })
    }

    /// Creates a new database (or schema in PostgreSQL)
    ///
    /// For MongoDB, 'options' can contain {"collection": "name"} to create the initial collection.
    async fn create_database(
        &self,
        session: SessionId,
        name: &str,
        options: Option<Value>,
    ) -> EngineResult<()>;

    /// Drops an existing database (or schema in PostgreSQL)
    async fn drop_database(&self, session: SessionId, name: &str) -> EngineResult<()>;

    /// Executes a query and returns the result
    ///
    /// For SQL engines: executes SQL statements
    /// For MongoDB: expects JSON query format
    async fn execute(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult>;

    /// Executes a query with an optional namespace context.
    ///
    /// Default implementation ignores the namespace and delegates to `execute()`.
    /// Drivers that need per-query database/schema selection (e.g. MySQL `USE db`,
    /// PostgreSQL `SET LOCAL search_path`) can override this.
    async fn execute_in_namespace(
        &self,
        session: SessionId,
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        let _ = namespace;
        self.execute(session, query, query_id).await
    }

    /// Executes a query and streams results via the provided sender
    async fn execute_stream(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        let _ = (session, query, query_id, sender);
        Err(EngineError::not_supported(
            "Streaming is not supported by this driver",
        ))
    }

    /// Streams query results with an optional namespace context.
    ///
    /// Default implementation ignores the namespace and delegates to `execute_stream()`.
    async fn execute_stream_in_namespace(
        &self,
        session: SessionId,
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        let _ = namespace;
        self.execute_stream(session, query, query_id, sender).await
    }

    /// Returns the schema of a table/collection
    ///
    /// Includes column types, nullability, default values, and primary key info.
    async fn describe_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
    ) -> EngineResult<TableSchema>;

    /// Returns a preview of the table data (first N rows)
    async fn preview_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        limit: u32,
    ) -> EngineResult<QueryResult>;

    /// Queries table data with pagination, sorting, and filtering support.
    ///
    /// Preferred method for table browsing. Default falls back to
    /// `preview_table` (no real pagination) for backwards compatibility.
    async fn query_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        options: TableQueryOptions,
    ) -> EngineResult<PaginatedQueryResult> {
        let page = options.effective_page();
        let page_size = options.effective_page_size();
        // No over-fetch here: `preview_table` ignores the offset, so an extra
        // row would only produce a `has_more` that means nothing.
        let result = self
            .preview_table(session, namespace, table, page_size)
            .await?;
        let total = result.rows.len() as u64;
        Ok(PaginatedQueryResult::new(result, total, page, page_size))
    }

    /// Opt-in for optional row images around a mutation. Ordinary browsing is
    /// not sufficient: read failures/cancellation must not abort caller writes.
    fn supports_safe_row_capture(&self) -> bool {
        false
    }

    /// Read optional mutation evidence. Transactional drivers must finish error
    /// recovery before allowing another command on the same connection, even
    /// when the caller stops awaiting this future. Unqualified drivers do no I/O.
    async fn query_table_for_capture(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        options: TableQueryOptions,
    ) -> EngineResult<PaginatedQueryResult> {
        if !self.supports_safe_row_capture() {
            return Err(EngineError::not_supported(
                "Safe row capture is unavailable for this driver",
            ));
        }
        self.query_table(session, namespace, table, options).await
    }

    /// Fetches rows from a referenced table for a given foreign key value.
    ///
    /// Default implementation returns NotSupported. SQL drivers should override.
    async fn peek_foreign_key(
        &self,
        session: SessionId,
        namespace: &Namespace,
        foreign_key: &ForeignKey,
        value: &Value,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        let _ = (session, namespace, foreign_key, value, limit);
        Err(EngineError::not_supported(
            "Foreign key peek is not supported by this driver",
        ))
    }

    /// Cancels a running query for the given session
    async fn cancel(&self, session: SessionId, query_id: Option<QueryId>) -> EngineResult<()> {
        let _ = (session, query_id);
        Err(EngineError::not_supported(
            "Query cancellation is not supported by this driver",
        ))
    }

    /// Reports cancellation support level for this driver.
    fn cancel_support(&self) -> CancelSupport {
        CancelSupport::None
    }

    /// Reports whether the driver supports SSH tunneling.
    fn supports_ssh(&self) -> bool {
        true
    }

    /// What this driver can promise about walking a result set.
    ///
    /// The conservative default is offset-only with no snapshot: every driver
    /// can do that. Promising more is an explicit act.
    fn pagination_capability(&self) -> PaginationCapability {
        PaginationCapability::default()
    }

    /// Aggregated driver capabilities.
    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            transactions: self.supports_transactions(),
            mutations: self.supports_mutations(),
            cancel: self.cancel_support(),
            supports_ssh: self.supports_ssh(),
            schema: self.supports_schema(),
            streaming: self.supports_streaming(),
            explain: self.supports_explain(),
            explain_prefix: self.explain_prefix().map(str::to_string),
            maintenance: self.supports_maintenance(),
            row_history: self.supports_safe_row_capture(),
            pagination: self.pagination_capability(),
        }
    }

    // Default implementations return NotSupported.

    /// Begin a transaction for the session. Subsequent queries on this
    /// session join the transaction until `commit` or `rollback`.
    ///
    /// For pooled drivers (SQLx) this acquires a dedicated connection.
    async fn begin_transaction(&self, session: SessionId) -> EngineResult<()> {
        let _ = session;
        Err(EngineError::not_supported(
            "Transactions are not supported by this driver",
        ))
    }

    /// Same as `begin_transaction`, with the foreign keys left aside until the
    /// end. SQLite rebuilds a table by dropping it, which would otherwise delete
    /// the rows that refer to it. Only the caller can check the result.
    async fn begin_without_foreign_keys(&self, session: SessionId) -> EngineResult<()> {
        let _ = session;
        Err(EngineError::not_supported(
            "Foreign keys cannot be turned off with this driver",
        ))
    }

    /// Same as `begin_transaction`, with a `BEGIN` that the user wrote with
    /// options, such as an isolation level.
    async fn begin_transaction_with(
        &self,
        session: SessionId,
        statement: &str,
    ) -> EngineResult<()> {
        let _ = (session, statement);
        Err(EngineError::not_supported(
            "Transaction options are not supported by this driver",
        ))
    }

    /// Keeps one connection for the statements that carry `query_id`, until
    /// `release_connection`: a session may have several, and what a script sets
    /// or creates for its session must be there for its next statement. `false`
    /// when the driver has no such thing or the session's transaction, which
    /// already has its connection, is open.
    async fn pin_connection(
        &self,
        session: SessionId,
        namespace: Option<&Namespace>,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        let _ = (session, namespace, query_id);
        Ok(false)
    }

    /// Closes the connection kept for `query_id`. Returns whether that rolled
    /// back a transaction, for the drivers that can tell.
    async fn release_connection(
        &self,
        session: SessionId,
        query_id: QueryId,
    ) -> EngineResult<bool> {
        let _ = (session, query_id);
        Ok(false)
    }

    /// Whether the transaction of the session is open. `None` when the driver
    /// does not follow it.
    async fn has_open_transaction(&self, session: SessionId) -> Option<bool> {
        let _ = session;
        None
    }

    /// Applies a change of the connection's read-only setting to an open session.
    async fn set_read_only(&self, session: SessionId, read_only: bool) {
        let _ = (session, read_only);
    }

    /// Commit the current transaction.
    async fn commit(&self, session: SessionId) -> EngineResult<()> {
        let _ = session;
        Err(EngineError::not_supported(
            "Transactions are not supported by this driver",
        ))
    }

    /// Rollback the current transaction.
    async fn rollback(&self, session: SessionId) -> EngineResult<()> {
        let _ = session;
        Err(EngineError::not_supported(
            "Transactions are not supported by this driver",
        ))
    }

    /// Check if the driver supports transactions for the given session.
    async fn supports_transactions_for_session(&self, session: SessionId) -> bool {
        let _ = session;
        self.supports_transactions()
    }

    /// Check if the driver supports transactions.
    fn supports_transactions(&self) -> bool {
        false
    }

    /// Check if the driver supports schema inspection (describe, list, etc).
    fn supports_schema(&self) -> bool {
        true
    }

    /// Check if the driver supports streaming results.
    fn supports_streaming(&self) -> bool {
        false
    }

    /// Check if the driver supports explain plans.
    fn supports_explain(&self) -> bool {
        false
    }

    /// Prefix to put before a statement to get its execution plan. The one
    /// table every surface (editor, MCP, CLI) reads; SQL Server has no EXPLAIN
    /// statement (plans come from `SET SHOWPLAN_*`), hence `None` there.
    fn explain_prefix(&self) -> Option<&'static str> {
        if !self.supports_explain() {
            return None;
        }
        Some(match self.driver_id().to_ascii_lowercase().as_str() {
            "mysql" | "mariadb" | "planetscale" => "EXPLAIN FORMAT=JSON",
            "tidb" | "starrocks" | "doris" | "singlestore" | "bigquery" => "EXPLAIN",
            "sqlite" => "EXPLAIN QUERY PLAN",
            "snowflake" => "EXPLAIN USING TABULAR",
            "sqlserver" | "azuresql" | "synapse" => return None,
            _ => "EXPLAIN (FORMAT JSON)",
        })
    }

    // Default implementations return NotSupported.

    /// Insert a new row. Returns `QueryResult` with `affected_rows = 1`.
    async fn insert_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        let _ = (session, namespace, table, data);
        Err(EngineError::not_supported(
            "Insert operations are not supported by this driver",
        ))
    }

    /// Insert exactly once, optionally returning the requested column values
    /// from that statement. Unsupported drivers retain the ordinary INSERT
    /// behavior and return no values; callers must not retry the write to obtain
    /// them. Values are internal evidence, not a public or post-trigger image.
    async fn insert_row_returning(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        data: &RowData,
        returning_columns: &[String],
    ) -> EngineResult<crate::types::RowInsertResult> {
        let _ = returning_columns;
        self.insert_row(session, namespace, table, data)
            .await
            .map(Into::into)
    }

    /// Update a row identified by primary key. `affected_rows` reports how
    /// many rows matched.
    async fn update_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
        data: &RowData,
    ) -> EngineResult<QueryResult> {
        let _ = (session, namespace, table, primary_key, data);
        Err(EngineError::not_supported(
            "Update operations are not supported by this driver",
        ))
    }

    /// Delete a row identified by primary key. `affected_rows` reports how
    /// many rows matched.
    async fn delete_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &RowData,
    ) -> EngineResult<QueryResult> {
        let _ = (session, namespace, table, primary_key);
        Err(EngineError::not_supported(
            "Delete operations are not supported by this driver",
        ))
    }

    /// Check if the driver supports CRUD mutations.
    fn supports_mutations(&self) -> bool {
        false
    }

    // Default implementations return NotSupported or empty.

    /// Returns the list of maintenance operations available for this driver.
    /// Default returns empty (no maintenance support).
    async fn list_maintenance_operations(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
    ) -> EngineResult<Vec<MaintenanceOperationInfo>> {
        let _ = (session, namespace, table);
        Ok(Vec::new())
    }

    /// Runs a maintenance operation on a table.
    /// Default returns NotSupported.
    async fn run_maintenance(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        request: &MaintenanceRequest,
    ) -> EngineResult<MaintenanceResult> {
        let _ = (session, namespace, table, request);
        Err(EngineError::not_supported(
            "Maintenance operations are not supported by this driver",
        ))
    }

    /// Check if the driver supports maintenance operations.
    fn supports_maintenance(&self) -> bool {
        false
    }

    /// Check if the driver supports truncating all tables in a namespace.
    fn supports_truncate_all(&self) -> bool {
        false
    }

    /// Truncates (empties) all base tables in a namespace.
    /// Default returns NotSupported.
    async fn truncate_all(
        &self,
        session: SessionId,
        namespace: &Namespace,
    ) -> EngineResult<TruncateAllResult> {
        let _ = (session, namespace);
        Err(EngineError::not_supported(
            "Truncate all is not supported by this driver",
        ))
    }
}
