// SPDX-License-Identifier: BUSL-1.1

use uuid::Uuid;

use qore_core::{QueryId, SessionId};
use qore_service::vault::VaultStorage;
use qore_service::vault::backend::default_provider;

use crate::config::{PROJECT_ID, ServerConfig};
use crate::state::AppState;

pub fn storage(config: &ServerConfig) -> VaultStorage {
    VaultStorage::new(PROJECT_ID, config.config_dir.clone(), default_provider())
}

pub fn parse_session(session_id: &str) -> Result<SessionId, String> {
    Uuid::parse_str(session_id)
        .map(SessionId)
        .map_err(|_| "invalid session id".to_string())
}

/// A `SELECT` in DuckDB reads the files of this server, and the URLs it reaches:
/// more than the right to read a database gives.
async fn close_local_files(state: &AppState, session: SessionId) -> Result<(), String> {
    let driver = state
        .ctx
        .session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;
    if driver.driver_id() != "duckdb" {
        return Ok(());
    }
    for sql in [
        "SET enable_external_access = false",
        "SET lock_configuration = true",
    ] {
        driver
            .execute(session, sql, QueryId::new())
            .await
            .map_err(|e| e.sanitized_message())?;
    }
    Ok(())
}

pub async fn connect_saved(
    state: &AppState,
    connection_id: &str,
    force_read_only: bool,
) -> Result<SessionId, String> {
    let store = storage(&state.config);
    let mut saved = store
        .get_connection(connection_id)
        .map_err(|_| "connection not found".to_string())?;
    if force_read_only {
        saved.read_only = true;
    }
    let creds = store
        .get_credentials(connection_id)
        .map_err(|e| e.sanitized_message())?;
    let config = saved
        .to_connection_config(&creds)
        .map_err(|e| e.sanitized_message())?;
    let session_manager = &state.ctx.session_manager;
    let session = qore_service::connection::connect(session_manager, config)
        .await
        .map_err(|e| e.sanitized())?;
    session_manager
        .set_saved_connection_identity(session, saved.id.clone(), saved.name.clone())
        .await;
    session_manager.set_masking(session, &saved.masking).await;
    if force_read_only && let Err(e) = close_local_files(state, session).await {
        let _ = session_manager.disconnect(session).await;
        return Err(e);
    }
    Ok(session)
}
