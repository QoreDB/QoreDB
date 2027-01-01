// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use qore_core::masking::{SessionMasking, mask_stream};
use qore_core::{
    DataEngine, EngineError, Namespace, PaginatedQueryResult, QueryId, QueryResult, SessionId,
    StreamEvent, StreamSender, TableQueryOptions, TableSchema,
};
use qore_drivers::query_manager::QueryManager;
use qore_drivers::session_manager::SessionManager;
use qore_drivers::{mongo_safety, redis_safety};
use qore_sql::safety as sql_safety;
use qore_sql::script_split::script_statements;

use crate::cache::QueryCache;
use crate::error::ServiceError;
use crate::governance;
use crate::interceptor::{
    Environment, InterceptorPipeline, QueryContext, QueryExecutionResult, QuerySource,
    SafetyAction, map_environment,
};
use crate::policy::SafetyPolicy;
use crate::ratelimit::QueryRateLimiter;
use crate::script::{Script, control_session_transaction};
use crate::virtual_relations::VirtualRelationStore;

const READ_ONLY_BLOCKED: &str = "Operation blocked: read-only mode";
const DANGEROUS_BLOCKED: &str = "Dangerous query blocked: confirmation required";
const DANGEROUS_BLOCKED_POLICY: &str = "Dangerous query blocked by policy";
const SQL_PARSE_BLOCKED: &str = "Operation blocked: SQL parser could not classify the query";
pub(crate) const RATE_LIMIT_BLOCKED: &str =
    "Operation blocked: query rate limit exceeded — too many queries in a short time";
const SAFETY_RULE_BLOCKED: &str = "Query blocked by safety rule";

fn is_mongo_mutation(query: &str) -> bool {
    matches!(
        mongo_safety::classify(query),
        mongo_safety::MongoQueryClass::Mutation | mongo_safety::MongoQueryClass::Unknown
    )
}

fn is_redis_mutation(query: &str) -> bool {
    matches!(
        redis_safety::classify(query),
        redis_safety::RedisQueryClass::Mutation
            | redis_safety::RedisQueryClass::Dangerous
            | redis_safety::RedisQueryClass::Unknown
    )
}

fn is_redis_dangerous(query: &str) -> bool {
    matches!(
        redis_safety::classify(query),
        redis_safety::RedisQueryClass::Dangerous
    )
}

/// Read endpoints reachable via `POST` on Elasticsearch / OpenSearch. ES uses
/// `POST` for searches, so the HTTP method alone cannot decide read vs write.
const SEARCH_READ_ENDPOINTS: [&str; 12] = [
    "_search",
    "_async_search",
    "_count",
    "_msearch",
    "_mget",
    "_analyze",
    "_explain",
    "_field_caps",
    "_validate",
    "_render",
    "_terms_enum",
    "_sql",
];

/// Whether an Elasticsearch / OpenSearch console has a write among its
/// requests. `GET`/`HEAD` are always reads; `POST` is a read only for known
/// search endpoints; `PUT`/`DELETE` (and anything unexpected) are writes.
fn is_search_mutation(query: &str) -> bool {
    let requests = qore_sql::search_console::split_requests(query);
    requests.is_empty()
        || requests.iter().any(|request| {
            let mut parts = request.split_whitespace();
            let method = parts.next().unwrap_or("").to_ascii_uppercase();
            let path = parts.next().unwrap_or("");
            match method.as_str() {
                "GET" | "HEAD" => false,
                "POST" => !is_search_read_path(path),
                _ => true,
            }
        })
}

/// The endpoint comes first or after the name of an index. Further on it is
/// something else: `POST /logs/_doc/_search` writes a document. So does
/// `/_search/../logs/_doc`, once the client has resolved it.
fn is_search_read_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if ["..", "%2e", "\\"].iter().any(|text| lower.contains(text)) {
        return false;
    }
    let path = path.split('?').next().unwrap_or("").trim_matches('/');
    path == "_cluster/allocation/explain"
        || path
            .split('/')
            .take(2)
            .any(|part| SEARCH_READ_ENDPOINTS.contains(&part))
}

/// Best-effort mutation classification without a session. `Some(false)` is a
/// read, `Some(true)` a write; `None` when a SQL query cannot be parsed (the
/// caller should fail closed). Mirrors the classification used by
/// [`preflight`].
pub fn classify_mutation(driver_id: &str, query: &str) -> Option<bool> {
    let driver_lower = driver_id.to_ascii_lowercase();
    match driver_lower.as_str() {
        "mongodb" | "documentdb" => Some(is_mongo_mutation(query)),
        "redis" | "valkey" | "dragonfly" | "keydb" | "garnet" => Some(is_redis_mutation(query)),
        "elasticsearch" | "opensearch" => Some(is_search_mutation(query)),
        _ => sql_safety::analyze_sql(driver_id, query)
            .ok()
            .map(|a| a.is_mutation),
    }
}

/// Masks `result` with the session's rules. Every path that returns rows
/// outside `execute`, `preview_table` and `query_table` calls it itself.
pub async fn apply_masking(
    session_manager: &SessionManager,
    session: SessionId,
    table: Option<&str>,
    result: &mut QueryResult,
) {
    if let Some(masking) = session_manager.masking(session).await {
        masking.apply(table, result);
    }
}

pub async fn describe_table(
    session_manager: &SessionManager,
    vr_store: &VirtualRelationStore,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    connection_id: Option<&str>,
) -> Result<TableSchema, ServiceError> {
    let driver = session_manager.get_driver(session).await?;
    let mut schema = driver.describe_table(session, namespace, table).await?;

    if let Some(conn_id) = connection_id {
        let virtual_fks = vr_store.get_foreign_keys_for_table(
            conn_id,
            &namespace.database,
            namespace.schema.as_deref(),
            table,
        );
        for vfk in virtual_fks {
            let is_duplicate = schema.foreign_keys.iter().any(|fk| {
                fk.column == vfk.column
                    && fk.referenced_table == vfk.referenced_table
                    && fk.referenced_column == vfk.referenced_column
            });
            if !is_duplicate {
                schema.foreign_keys.push(vfk);
            }
        }
    }

    Ok(schema)
}

pub async fn preview_table(
    session_manager: &SessionManager,
    query_manager: &QueryManager,
    query_cache: &QueryCache,
    policy: &SafetyPolicy,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    limit: u32,
    bypass_cache: bool,
) -> Result<QueryResult, ServiceError> {
    let effective_limit = governance::clamp_rows(policy, limit);

    let connection_key = session_manager.connection_key(session).await;
    let use_cache = !bypass_cache && connection_key.is_some();
    let cache_key = format!(
        "preview\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
        connection_key.as_deref().unwrap_or(""),
        namespace.database,
        namespace.schema.as_deref().unwrap_or(""),
        table,
        effective_limit
    );
    if use_cache {
        if let Some(hit) = query_cache.get(&cache_key) {
            if let Ok(mut result) = serde_json::from_str::<QueryResult>(&hit.value) {
                apply_masking(session_manager, session, Some(table), &mut result).await;
                return Ok(result);
            }
        }
    }

    governance::check_concurrent_limit(policy, query_manager)
        .await
        .map_err(ServiceError::Message)?;

    let driver = session_manager.get_driver(session).await?;

    match governance::with_timeout(
        policy,
        driver.preview_table(session, namespace, table, effective_limit),
    )
    .await
    {
        Ok(Ok(mut result)) => {
            if use_cache {
                if let Ok(json) = serde_json::to_string(&result) {
                    query_cache.put(cache_key, connection_key.unwrap_or_default(), json);
                }
            }
            apply_masking(session_manager, session, Some(table), &mut result).await;
            Ok(result)
        }
        Ok(Err(e)) => Err(ServiceError::Engine(e)),
        Err(timeout_msg) => Err(ServiceError::Message(timeout_msg)),
    }
}

pub async fn query_table(
    session_manager: &SessionManager,
    query_manager: &QueryManager,
    query_cache: &QueryCache,
    policy: &SafetyPolicy,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    mut options: TableQueryOptions,
    bypass_cache: bool,
) -> Result<(PaginatedQueryResult, Option<u64>), ServiceError> {
    if let Some(max_rows) = policy.max_result_rows {
        let max_page = max_rows as u32;
        options.page_size = Some(options.page_size.unwrap_or(50).min(max_page));
    }

    let connection_key = session_manager.connection_key(session).await;
    let use_cache = !bypass_cache && connection_key.is_some();
    let cache_key = format!(
        "query\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
        connection_key.as_deref().unwrap_or(""),
        namespace.database,
        namespace.schema.as_deref().unwrap_or(""),
        table,
        serde_json::to_string(&options).unwrap_or_default()
    );
    if use_cache {
        if let Some(hit) = query_cache.get(&cache_key) {
            if let Ok(mut result) = serde_json::from_str::<PaginatedQueryResult>(&hit.value) {
                apply_masking(session_manager, session, Some(table), &mut result.result).await;
                return Ok((result, Some(hit.age_ms)));
            }
        }
    }

    governance::check_concurrent_limit(policy, query_manager)
        .await
        .map_err(ServiceError::Message)?;

    let driver = session_manager.get_driver(session).await?;

    // An exact count stays bounded even when the policy configures no duration:
    // it is an explicit user action, not a licence to hold a connection forever.
    let budget = policy.max_query_duration_ms.or_else(|| {
        options
            .wants_exact_total()
            .then_some(crate::paths::EXACT_COUNT_TIMEOUT_MS)
    });

    match governance::with_timeout_ms(
        budget,
        driver.query_table(session, namespace, table, options),
    )
    .await
    {
        Ok(Ok(mut result)) => {
            if use_cache {
                if let Ok(json) = serde_json::to_string(&result) {
                    query_cache.put(cache_key, connection_key.unwrap_or_default(), json);
                }
            }
            apply_masking(session_manager, session, Some(table), &mut result.result).await;
            Ok((result, None))
        }
        Ok(Err(e)) => Err(ServiceError::Engine(e)),
        Err(timeout_msg) => Err(ServiceError::Message(timeout_msg)),
    }
}

pub struct Preflight {
    pub driver: Arc<dyn DataEngine>,
    pub context: QueryContext,
    pub environment: Environment,
    pub read_only: bool,
    pub is_mutation: bool,
    pub is_dangerous: bool,
    pub is_sql_driver: bool,
    pub connection_key: Option<String>,
    pub safety_warning: Option<String>,
    pub masking: Option<Arc<SessionMasking>>,
}

#[allow(clippy::too_many_arguments)]
pub async fn preflight(
    session_manager: &SessionManager,
    query_rate_limiter: &QueryRateLimiter,
    interceptor: &InterceptorPipeline,
    policy: &SafetyPolicy,
    session: SessionId,
    session_id: &str,
    query: &str,
    namespace: Option<&Namespace>,
    acknowledged: bool,
) -> Result<Preflight, String> {
    preflight_with_source(
        session_manager,
        query_rate_limiter,
        interceptor,
        policy,
        session,
        session_id,
        query,
        namespace,
        acknowledged,
        QuerySource::User,
    )
    .await
}

/// Same as [`preflight`] with an explicit query source (AI agent, MCP) so
/// safety checks and audit entries carry the right attribution.
#[allow(clippy::too_many_arguments)]
pub async fn preflight_with_source(
    session_manager: &SessionManager,
    query_rate_limiter: &QueryRateLimiter,
    interceptor: &InterceptorPipeline,
    policy: &SafetyPolicy,
    session: SessionId,
    session_id: &str,
    query: &str,
    namespace: Option<&Namespace>,
    acknowledged: bool,
    source: QuerySource,
) -> Result<Preflight, String> {
    let connection_key = session_manager.connection_key(session).await;

    if policy.query_rate_limit_enabled && !query_rate_limiter.try_acquire(session_id) {
        return Err(RATE_LIMIT_BLOCKED.to_string());
    }

    let read_only = session_manager
        .is_read_only(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    let environment_str = session_manager
        .get_environment(session)
        .await
        .unwrap_or_else(|_| "development".to_string());
    let environment = map_environment(&environment_str);
    let is_production = matches!(environment, Environment::Production);

    let is_mongo_driver = matches!(
        driver.driver_id().to_ascii_lowercase().as_str(),
        "mongodb" | "documentdb"
    );
    let is_redis_driver = matches!(
        driver.driver_id().to_ascii_lowercase().as_str(),
        "redis" | "valkey" | "dragonfly" | "keydb" | "garnet"
    );
    let is_search_driver = matches!(
        driver.driver_id().to_ascii_lowercase().as_str(),
        "elasticsearch" | "opensearch"
    );
    let is_sql_driver = !is_mongo_driver && !is_redis_driver && !is_search_driver;

    let sql_analysis = if is_sql_driver {
        match sql_safety::analyze_sql(driver.driver_id(), query) {
            Ok(analysis) => Some(analysis),
            Err(err) => {
                if read_only {
                    return Err(format!("{SQL_PARSE_BLOCKED}: {err}"));
                }
                if is_production {
                    if policy.prod_block_dangerous_sql {
                        return Err(format!(
                            "{DANGEROUS_BLOCKED_POLICY}: SQL parse error: {err}"
                        ));
                    }
                    // Fail closed in production: a query the parser cannot
                    // classify could be a mutation, so require explicit
                    // confirmation even when `prod_require_confirmation` is off.
                    if !acknowledged {
                        return Err(format!("{DANGEROUS_BLOCKED}: SQL parse error: {err}"));
                    }
                }
                None
            }
        }
    } else {
        None
    };

    if read_only {
        let is_mutation = if is_sql_driver {
            sql_analysis
                .as_ref()
                .map(|a| a.is_mutation)
                .unwrap_or(false)
        } else if is_mongo_driver {
            is_mongo_mutation(query)
        } else if is_redis_driver {
            is_redis_mutation(query)
        } else {
            is_search_mutation(query)
        };
        if is_mutation {
            return Err(READ_ONLY_BLOCKED.to_string());
        }
    }

    if is_production {
        let is_dangerous = if is_sql_driver {
            sql_analysis
                .as_ref()
                .map(|a| a.is_dangerous)
                .unwrap_or(false)
        } else if is_redis_driver {
            is_redis_dangerous(query)
        } else {
            false
        };
        if is_dangerous {
            if policy.prod_block_dangerous_sql {
                return Err(DANGEROUS_BLOCKED_POLICY.to_string());
            }
            if policy.prod_require_confirmation && !acknowledged {
                return Err(DANGEROUS_BLOCKED.to_string());
            }
        }
    }

    let is_mutation = if is_sql_driver {
        sql_analysis
            .as_ref()
            .map(|a| a.is_mutation)
            .unwrap_or(false)
    } else if is_mongo_driver {
        is_mongo_mutation(query)
    } else if is_redis_driver {
        is_redis_mutation(query)
    } else {
        is_search_mutation(query)
    };

    let is_dangerous = sql_analysis
        .as_ref()
        .map(|a| a.is_dangerous)
        .unwrap_or(false);

    let context = interceptor.build_context_with_source(
        session_id,
        query,
        driver.driver_id(),
        environment,
        read_only,
        acknowledged,
        namespace.map(|n| n.database.as_str()),
        sql_analysis.as_ref(),
        is_mutation,
        source,
    );

    let safety_result = interceptor.pre_execute(&context);
    if !safety_result.allowed {
        interceptor.post_execute(
            &context,
            &QueryExecutionResult {
                success: false,
                error: safety_result.message.clone(),
                execution_time_ms: 0.0,
                row_count: None,
            },
            true,
            safety_result.triggered_rule.as_deref(),
        );

        let error_msg = match safety_result.action {
            SafetyAction::Block => format!(
                "{}: {}",
                SAFETY_RULE_BLOCKED,
                safety_result.message.unwrap_or_default()
            ),
            SafetyAction::RequireConfirmation => format!(
                "{}: {}",
                DANGEROUS_BLOCKED,
                safety_result.message.unwrap_or_default()
            ),
            SafetyAction::Warn => "Warning triggered".to_string(),
        };
        return Err(error_msg);
    }

    let safety_warning = if matches!(safety_result.action, SafetyAction::Warn) {
        safety_result.triggered_rule.clone()
    } else {
        None
    };

    Ok(Preflight {
        driver,
        context,
        environment,
        read_only,
        is_mutation,
        is_dangerous,
        is_sql_driver,
        connection_key,
        safety_warning,
        masking: session_manager.masking(session).await,
    })
}

pub struct ExecuteOutcome {
    pub success: bool,
    pub result: Option<QueryResult>,
    /// Additional result sets when a multi-statement query is executed.
    /// Empty for single-statement queries.
    pub extra_results: Vec<QueryResult>,
    pub error: Option<String>,
    pub truncated: Option<bool>,
    pub truncated_total: Option<u64>,
    /// Whether the session has a transaction open, when its driver follows it.
    pub transaction_active: Option<bool>,
}

/// Statements that an agent sends share the transaction of the user, if any.
const TRANSACTION_OF_USER: &str =
    "The user has a transaction open on this connection: only they can end it";
const TRANSACTION_ALONE: &str =
    "A transaction has to be sent whole, from BEGIN to COMMIT, in the same query";

#[allow(clippy::too_many_arguments)]
pub async fn execute(
    query_manager: &QueryManager,
    query_cache: &QueryCache,
    interceptor: &InterceptorPipeline,
    policy: &SafetyPolicy,
    driver: Arc<dyn DataEngine>,
    context: &QueryContext,
    session: SessionId,
    namespace: Option<Namespace>,
    query: &str,
    query_id: QueryId,
    is_mutation: bool,
    connection_key: Option<&str>,
    safety_warning: Option<&str>,
    effective_timeout: Option<u64>,
    bypass_limits: bool,
    sql_statements: Option<Vec<String>>,
    stream_sender: Option<StreamSender>,
    masking: Option<Arc<SessionMasking>>,
    mut on_complete: impl FnMut(&QueryExecutionResult, Option<&QueryResult>),
) -> ExecuteOutcome {
    use tokio::time::{Duration, timeout};

    // Sent as it is, a `BEGIN` would open its transaction on one connection of
    // the session, and what follows could run on another.
    let control = match sql_statements {
        None => sql_safety::transaction_control(driver.driver_id(), query),
        Some(_) => None,
    };
    let control = match control {
        Some(_) if !driver.supports_transactions_for_session(session).await => None,
        control => control,
    };
    let run_control =
        async |control| control_session_transaction(driver.as_ref(), session, control, query).await;
    let touches_transaction = sql_statements.is_none()
        && driver.supports_transactions()
        && !matches!(driver.driver_id(), "mongodb" | "documentdb")
        && sql_safety::touches_transaction(driver.driver_id(), query);
    let ends_transaction = touches_transaction
        || context.source.is_agent() && sql_safety::commits_implicitly(driver.driver_id(), query);
    let refusal = async || {
        if !ends_transaction || !context.source.is_agent() {
            None
        } else if driver.has_open_transaction(session).await == Some(true) {
            Some(EngineError::not_supported(TRANSACTION_OF_USER))
        } else {
            control.map(|_| EngineError::not_supported(TRANSACTION_ALONE))
        }
    };

    if let Some(sender) = stream_sender {
        let sender = match &masking {
            Some(masking) => mask_stream(Arc::clone(masking), None, sender),
            None => sender,
        };
        let error_sender = sender.clone();
        let start_time = std::time::Instant::now();
        let execution = async {
            if let Some(error) = refusal().await {
                return Err(error);
            }
            let Some(control) = control else {
                return driver
                    .execute_stream_in_namespace(
                        session,
                        namespace.clone(),
                        query,
                        query_id,
                        sender,
                    )
                    .await;
            };
            run_control(control).await?;
            let _ = sender.send(StreamEvent::Done(0)).await;
            Ok(())
        };

        let result = if let Some(timeout_value) = effective_timeout {
            match timeout(Duration::from_millis(timeout_value), execution).await {
                Ok(res) => res,
                Err(_) => {
                    let _ = driver.cancel(session, Some(query_id)).await;
                    query_manager.finish(query_id).await;
                    crate::metrics::record_timeout();

                    let duration_ms = start_time.elapsed().as_micros() as f64 / 1000.0;
                    let exec_result = QueryExecutionResult {
                        success: false,
                        error: Some(format!("Operation timed out after {}ms", timeout_value)),
                        execution_time_ms: duration_ms,
                        row_count: None,
                    };
                    interceptor.post_execute(context, &exec_result, false, safety_warning);
                    on_complete(&exec_result, None);
                    let _ = error_sender
                        .send(StreamEvent::Error("Operation timed out".to_string()))
                        .await;
                    return ExecuteOutcome {
                        success: false,
                        result: None,
                        extra_results: Vec::new(),
                        error: Some(format!("Operation timed out after {}ms", timeout_value)),
                        truncated: None,
                        truncated_total: None,
                        transaction_active: driver.has_open_transaction(session).await,
                    };
                }
            }
        } else {
            execution.await
        };

        let duration_ms = start_time.elapsed().as_micros() as f64 / 1000.0;
        let transaction_active = driver.has_open_transaction(session).await;
        query_manager.finish(query_id).await;

        return match result {
            Ok(_) => {
                let exec_result = QueryExecutionResult {
                    success: true,
                    error: None,
                    execution_time_ms: duration_ms,
                    row_count: None,
                };
                interceptor.post_execute(context, &exec_result, false, safety_warning);
                on_complete(&exec_result, None);

                if is_mutation {
                    if let Some(key) = connection_key {
                        query_cache.invalidate_connection(key);
                    }
                }

                ExecuteOutcome {
                    success: true,
                    result: None,
                    extra_results: Vec::new(),
                    error: None,
                    truncated: None,
                    truncated_total: None,
                    transaction_active,
                }
            }
            Err(e) => {
                let exec_result = QueryExecutionResult {
                    success: false,
                    error: Some(e.sanitized_message()),
                    execution_time_ms: duration_ms,
                    row_count: None,
                };
                interceptor.post_execute(context, &exec_result, false, safety_warning);
                on_complete(&exec_result, None);

                ExecuteOutcome {
                    success: false,
                    result: None,
                    extra_results: Vec::new(),
                    error: Some(e.sanitized_message()),
                    truncated: None,
                    truncated_total: None,
                    transaction_active,
                }
            }
        };
    }

    let start_time = std::time::Instant::now();
    // Sent as it is, a transaction that fails midway would stay open on a
    // connection that other queries use.
    let sql_statements = match touches_transaction && control.is_none() {
        true => script_statements(driver.driver_id(), query),
        false => sql_statements,
    };
    let script = match &sql_statements {
        Some(_) => {
            Some(Script::start(Arc::clone(&driver), session, namespace.as_ref(), query_id).await)
        }
        None => None,
    };
    let (script, not_started) = match script {
        Some(Ok(script)) => (Some(script), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    let execution = async {
        if let Some(error) = not_started {
            return Err(error);
        }
        if let Some(error) = refusal().await {
            return Err(error);
        }
        if let (Some(statements), Some(script)) = (sql_statements, &script) {
            let mut results = Vec::with_capacity(statements.len());
            for (idx, statement) in statements.iter().enumerate() {
                match script.run(namespace.clone(), statement).await {
                    Ok(result) => results.push(result),
                    Err(e) => {
                        let outcome = match script.abandon().await {
                            true => "and the transaction was rolled back".to_string(),
                            false => format!("after {} succeeded", results.len()),
                        };
                        return Err(EngineError::execution_error(format!(
                            "Statement {} failed {outcome}: {e}",
                            idx + 1,
                        )));
                    }
                }
            }
            script.finish().await?;
            if results.is_empty() {
                return Err(EngineError::syntax_error("Empty SQL".to_string()));
            }
            Ok(results)
        } else if let Some(control) = control {
            run_control(control).await?;
            Ok(vec![QueryResult::with_affected_rows(0, 0.0)])
        } else {
            driver
                .execute_in_namespace(session, namespace.clone(), query, query_id)
                .await
                .map(|result| vec![result])
        }
    };

    let result = if let Some(timeout_value) = effective_timeout {
        match timeout(Duration::from_millis(timeout_value), execution).await {
            Ok(res) => res,
            Err(_) => {
                let _ = driver.cancel(session, Some(query_id)).await;
                if let Some(script) = &script {
                    script.abandon().await;
                }
                query_manager.finish(query_id).await;
                crate::metrics::record_timeout();

                let duration_ms = start_time.elapsed().as_micros() as f64 / 1000.0;
                let exec_result = QueryExecutionResult {
                    success: false,
                    error: Some(format!("Operation timed out after {}ms", timeout_value)),
                    execution_time_ms: duration_ms,
                    row_count: None,
                };
                interceptor.post_execute(context, &exec_result, false, safety_warning);
                on_complete(&exec_result, None);
                return ExecuteOutcome {
                    success: false,
                    result: None,
                    extra_results: Vec::new(),
                    error: Some(format!("Operation timed out after {}ms", timeout_value)),
                    truncated: None,
                    truncated_total: None,
                    transaction_active: driver.has_open_transaction(session).await,
                };
            }
        }
    } else {
        execution.await
    };

    let duration_ms = start_time.elapsed().as_micros() as f64 / 1000.0;
    let transaction_active = driver.has_open_transaction(session).await;
    let truncate_result = |r: &mut QueryResult| -> (Option<bool>, Option<u64>) {
        if bypass_limits {
            return (None, None);
        }
        if let Some(max_rows) = policy.max_result_rows {
            if r.rows.len() as u64 > max_rows {
                let total = r.rows.len() as u64;
                r.rows.truncate(max_rows as usize);
                return (Some(true), Some(total));
            }
        }
        (None, None)
    };
    let outcome = match result {
        Ok(mut results) => {
            crate::metrics::record_query(duration_ms, true);
            if let Some(masking) = &masking {
                for result in &mut results {
                    masking.apply(None, result);
                }
            }

            let mut primary = results.remove(0);
            primary.execution_time_ms = duration_ms;

            let exec_result = QueryExecutionResult {
                success: true,
                error: None,
                execution_time_ms: duration_ms,
                row_count: primary.affected_rows.map(|a| a as i64),
            };
            interceptor.post_execute(context, &exec_result, false, safety_warning);
            on_complete(&exec_result, Some(&primary));

            if is_mutation {
                if let Some(key) = connection_key {
                    query_cache.invalidate_connection(key);
                }
            }

            let (truncated, truncated_total) = truncate_result(&mut primary);
            let extra_results = results
                .into_iter()
                .map(|mut r| {
                    let _ = truncate_result(&mut r);
                    r
                })
                .collect();

            ExecuteOutcome {
                success: true,
                result: Some(primary),
                extra_results,
                error: None,
                truncated,
                truncated_total,
                transaction_active,
            }
        }
        Err(e) => {
            crate::metrics::record_query(duration_ms, false);

            // A script may have written before it failed.
            if is_mutation {
                if let Some(key) = connection_key {
                    query_cache.invalidate_connection(key);
                }
            }

            let exec_result = QueryExecutionResult {
                success: false,
                error: Some(e.sanitized_message()),
                execution_time_ms: duration_ms,
                row_count: None,
            };
            interceptor.post_execute(context, &exec_result, false, safety_warning);
            on_complete(&exec_result, None);

            ExecuteOutcome {
                success: false,
                result: None,
                extra_results: Vec::new(),
                error: Some(e.sanitized_message()),
                truncated: None,
                truncated_total: None,
                transaction_active,
            }
        }
    };

    query_manager.finish(query_id).await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::is_search_mutation;

    #[test]
    fn a_search_console_script_is_read_as_a_whole() {
        for read in [
            "GET /logs/_search",
            "POST /logs/_search?size=5\n{ \"query\": { \"match_all\": {} } }",
            "POST /_msearch\n{}\n{ \"size\": 1 }",
            "GET /a/_search\nHEAD /b",
            "POST /logs/_async_search?size=0\n{}",
        ] {
            assert!(!is_search_mutation(read), "{read}");
        }
        for write in [
            "",
            "GET /logs/_search\nDELETE /logs",
            "POST /logs/_doc/_search\n{ \"a\": 1 }",
            "POST /logs/_delete_by_query?q=_search",
            "PUT /logs",
            "POST /_search/../logs/_doc\n{ \"a\": 1 }",
            "POST /_search/%2E%2e/logs/_doc\n{ \"a\": 1 }",
        ] {
            assert!(is_search_mutation(write), "{write}");
        }
    }
}
