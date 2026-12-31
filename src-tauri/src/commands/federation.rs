// SPDX-License-Identifier: BUSL-1.1

//! Commands for executing federated queries across multiple database connections.
//! Federation is a Pro feature — Core builds return an explicit error.

use std::collections::HashMap;

use serde::Serialize;
use tauri::State;

use crate::SharedState;

const PRO_REQUIRED: &str = "Cross-database federation requires a Pro license.";

#[cfg(not(feature = "pro"))]
#[tauri::command]
pub async fn execute_federation_query(
    _state: State<'_, SharedState>,
    _window: tauri::Window,
    _query: String,
    _alias_map: HashMap<String, String>,
    _options: Option<serde_json::Value>,
    _on_stream: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<FederationQueryResponse, String> {
    Err(PRO_REQUIRED.to_string())
}

#[cfg(not(feature = "pro"))]
#[tauri::command]
pub async fn list_federation_sources(
    _state: State<'_, SharedState>,
) -> Result<Vec<serde_json::Value>, String> {
    Err(PRO_REQUIRED.to_string())
}

#[cfg(not(feature = "pro"))]
#[tauri::command]
pub async fn cancel_federation_query(_query_id: String) -> Result<bool, String> {
    Err(PRO_REQUIRED.to_string())
}

/// Whether the query was still running.
#[cfg(feature = "pro")]
#[tauri::command]
pub async fn cancel_federation_query(query_id: String) -> Result<bool, String> {
    Ok(manager::cancel_federation(&query_id))
}

/// Response for federation queries. Extends QueryResponse with federation metadata.
#[derive(Debug, Serialize)]
pub struct FederationQueryResponse {
    pub success: bool,
    pub result: Option<crate::engine::types::QueryResult>,
    pub error: Option<String>,
    pub query_id: Option<String>,
    pub federation: Option<FederationMeta>,
    /// See `QueryResponse::streamed_messages`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streamed_messages: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct FederationMeta {
    pub source_results: Vec<SourceFetchInfo>,
    pub duckdb_time_ms: f64,
    pub total_time_ms: f64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct SourceFetchInfo {
    pub alias: String,
    pub table: String,
    pub row_count: u64,
    pub fetch_time_ms: f64,
    pub row_limit_hit: bool,
    pub projected_columns: Option<Vec<String>>,
    pub pushed_predicates: Vec<String>,
    pub cache_hit: bool,
}

#[cfg(feature = "pro")]
use std::sync::Arc;

#[cfg(feature = "pro")]
use tauri::ipc::{Channel, InvokeResponseBody};

#[cfg(feature = "pro")]
use uuid::Uuid;

#[cfg(feature = "pro")]
use super::parse_session_id;
#[cfg(feature = "pro")]
use crate::commands::stream_msg::StreamDispatcher;
#[cfg(feature = "pro")]
use crate::engine::traits::StreamEvent;
#[cfg(feature = "pro")]
use qore_service::federation::manager;
#[cfg(feature = "pro")]
use qore_service::federation::types::{
    AliasEntry, ConnectionAliasMap, FederationQueryOptions, FederationSource, normalize_alias,
};

/// Executes a cross-database federation query.
///
/// The frontend provides:
/// - `query`: The SQL with 3-part identifiers (e.g., `prod_pg.public.users`)
/// - `alias_map`: mapping from alias to session_id
/// - `options`: timeout, streaming, row limit
#[cfg(feature = "pro")]
#[tauri::command]
pub async fn execute_federation_query(
    state: State<'_, SharedState>,
    window: tauri::Window,
    query: String,
    alias_map: HashMap<String, String>,
    options: Option<FederationQueryOptions>,
    on_stream: Channel<InvokeResponseBody>,
) -> Result<FederationQueryResponse, String> {
    super::license::require_pro(&state, PRO_REQUIRED).await?;
    let mut options = options.unwrap_or_default();

    let query_id = options
        .query_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    options.query_id = Some(query_id.clone());

    let streaming = options.stream.unwrap_or(false);

    let resolved_map = {
        let app_state = state.lock().await;
        resolve_alias_map(&alias_map, &app_state.session_manager).await?
    };

    let session_manager = {
        let app_state = state.lock().await;
        Arc::clone(&app_state.session_manager)
    };

    if streaming {
        let (tx, rx) = tokio::sync::mpsc::channel::<StreamEvent>(1024);

        let query_clone = query.clone();
        let _query_id_clone = query_id.clone();
        let options_clone = options.clone();
        let resolved_map_clone = resolved_map.clone();
        let sm = Arc::clone(&session_manager);

        let handle = tokio::spawn(async move {
            manager::execute_federation_stream(
                &query_clone,
                &resolved_map_clone,
                &sm,
                &options_clone,
                tx,
            )
            .await
        });

        // Uses the Tauri Channel (MessagePack) path identical to execute_query.
        let window_clone = window.clone();
        let qid = query_id.clone();
        let channel_clone = on_stream.clone();
        let forwarder = tokio::spawn(async move {
            StreamDispatcher::new(Some(&channel_clone), &window_clone, &qid)
                .forward(rx)
                .await
        });

        let meta = handle
            .await
            .map_err(|e| format!("Federation task panicked: {e}"))?
            .map_err(|e| e.sanitized_message())?;
        let streamed_messages = forwarder
            .await
            .map_err(|e| format!("Result stream stopped: {e}"))?;

        Ok(FederationQueryResponse {
            success: true,
            result: None,
            error: None,
            query_id: Some(query_id),
            federation: Some(convert_metadata(&meta)),
            streamed_messages: Some(streamed_messages),
        })
    } else {
        match manager::execute_federation(&query, &resolved_map, &session_manager, &options).await {
            Ok((result, meta)) => Ok(FederationQueryResponse {
                success: true,
                result: Some(result),
                error: None,
                query_id: Some(query_id),
                federation: Some(convert_metadata(&meta)),
                streamed_messages: None,
            }),
            Err(e) => Ok(FederationQueryResponse {
                success: false,
                result: None,
                error: Some(e.sanitized_message()),
                query_id: Some(query_id),
                federation: None,
                streamed_messages: None,
            }),
        }
    }
}

#[cfg(feature = "pro")]
#[tauri::command]
pub async fn list_federation_sources(
    state: State<'_, SharedState>,
) -> Result<Vec<FederationSource>, String> {
    let app_state = state.lock().await;
    let sessions = app_state.session_manager.list_sessions().await;

    let mut sources = Vec::new();
    let mut seen_display_names = std::collections::HashSet::new();

    for (session_id, display_name) in sessions {
        // Keep only the first session per unique connection name.
        if !seen_display_names.contains(&display_name) {
            if let Ok(driver) = app_state.session_manager.get_driver(session_id).await {
                let alias = normalize_alias(&display_name);
                sources.push(FederationSource {
                    alias,
                    session_id: session_id.0.to_string(),
                    driver: driver.driver_id().to_string(),
                    display_name: display_name.clone(),
                });
                seen_display_names.insert(display_name);
            }
        }
    }

    Ok(sources)
}

#[cfg(feature = "pro")]
async fn resolve_alias_map(
    alias_map: &HashMap<String, String>,
    session_manager: &Arc<crate::engine::SessionManager>,
) -> Result<ConnectionAliasMap, String> {
    let mut resolved = ConnectionAliasMap::new();

    for (alias, session_id_str) in alias_map {
        let session_id = parse_session_id(session_id_str)?;

        if !session_manager.session_exists(session_id).await {
            return Err(format!(
                "Session '{session_id_str}' not found for alias '{alias}'"
            ));
        }

        let driver = session_manager
            .get_driver(session_id)
            .await
            .map_err(|e| format!("Failed to get driver for '{alias}': {e}"))?;

        let display_name = session_manager
            .get_session_info(session_id)
            .await
            .unwrap_or_else(|| alias.clone());

        resolved.insert(
            alias.clone(),
            AliasEntry {
                session_id,
                driver_id: driver.driver_id().to_string(),
                display_name,
            },
        );
    }

    Ok(resolved)
}

#[cfg(feature = "pro")]
fn convert_metadata(meta: &qore_service::federation::types::FederationMetadata) -> FederationMeta {
    FederationMeta {
        source_results: meta
            .source_results
            .iter()
            .map(|s| SourceFetchInfo {
                alias: s.alias.clone(),
                table: s.table.clone(),
                row_count: s.row_count,
                fetch_time_ms: s.fetch_time_ms,
                row_limit_hit: s.row_limit_hit,
                projected_columns: s.projected_columns.clone(),
                pushed_predicates: s.pushed_predicates.clone(),
                cache_hit: s.cache_hit,
            })
            .collect(),
        duckdb_time_ms: meta.duckdb_time_ms,
        total_time_ms: meta.total_time_ms,
        warnings: meta.warnings.clone(),
    }
}

#[cfg(all(test, feature = "pro"))]
mod tests {
    use qore_service::federation::types::normalize_alias;

    #[test]
    fn normalizes_display_names() {
        assert_eq!(
            normalize_alias("Production PostgreSQL"),
            "production_postgresql"
        );
        assert_eq!(normalize_alias("my-db (SSH)"), "my_db_ssh");
        assert_eq!(normalize_alias("user@host:5432/db"), "user_host_5432_db");
        assert_eq!(normalize_alias("Simple"), "simple");
    }
}
