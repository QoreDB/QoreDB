// SPDX-License-Identifier: Apache-2.0

//! Desktop commands over the shared migration runner in
//! `qore_service::migrations`: they resolve the workspace, the session state and
//! the user's confirmation, nothing else.

use std::sync::Arc;

use qore_service::interceptor::QuerySource;
use qore_service::migrations::{
    self, ApplyMigrationResponse, ApplyRequest, MigrationDirection, MigrationOverrides,
    MigrationServices, MigrationStatusReport, TargetSelection,
};
use tauri::State;

use crate::commands::parse_session_id;
use crate::commands::workspace::SharedWorkspaceManager;
use crate::workspace::types::WorkspaceSource;

const MIGRATION_CONFIRMATION_ACTION: &str = "apply_migration";

fn consume_migration_confirmation(
    store: &crate::commands::confirmation::ConfirmationTokenStore,
    token: Option<&str>,
) -> Result<bool, String> {
    let Some(token) = token else {
        return Ok(false);
    };
    store.consume(MIGRATION_CONFIRMATION_ACTION, token)?;
    Ok(true)
}

/// Applies (`up`) or rolls back (`down`) a migration of the active workspace
/// against the session's database.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn apply_migration(
    state: State<'_, crate::SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    session_id: String,
    filename: String,
    direction: MigrationDirection,
    database: String,
    schema: Option<String>,
    confirmation_token: Option<String>,
    force: Option<bool>,
    allow_out_of_order: Option<bool>,
) -> Result<ApplyMigrationResponse, String> {
    let workspace = {
        let mgr = ws_manager.lock().await;
        let ws = mgr.active();
        if ws.source == WorkspaceSource::Default {
            return Err("Migrations require a file-based workspace".to_string());
        }
        ws.path.clone()
    };
    let (session_manager, interceptor, policy, confirmation_tokens, query_cache) = {
        let guard = state.lock().await;
        (
            Arc::clone(&guard.session_manager),
            Arc::clone(&guard.interceptor),
            guard.policy.clone(),
            Arc::clone(&guard.confirmation_tokens),
            Arc::clone(&guard.query_cache),
        )
    };
    let session = parse_session_id(&session_id)?;
    let acknowledged = consume_migration_confirmation(
        confirmation_tokens.as_ref(),
        confirmation_token.as_deref(),
    )?;

    let response = migrations::apply(
        &MigrationServices {
            session_manager: &session_manager,
            interceptor: &interceptor,
            policy: &policy,
            source: QuerySource::User,
        },
        session,
        &workspace,
        TargetSelection {
            database: Some(&database),
            schema: schema.as_deref(),
        },
        ApplyRequest {
            filename: &filename,
            direction,
            acknowledged,
            overrides: MigrationOverrides {
                force: force.unwrap_or(false),
                allow_out_of_order: allow_out_of_order.unwrap_or(false),
            },
        },
    )
    .await?;

    // Schema likely changed: drop cached previews for this connection.
    if response.success {
        if let Some(key) = session_manager.connection_key(session).await {
            query_cache.invalidate_connection(&key);
        }
    }

    Ok(response)
}

/// Returns the applied/pending status of the active workspace's migrations for
/// the given connection. None if the workspace is the default.
#[tauri::command]
pub async fn get_migration_status(
    state: State<'_, crate::SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    session_id: String,
    database: Option<String>,
    schema: Option<String>,
) -> Result<Option<MigrationStatusReport>, String> {
    let workspace = {
        let mgr = ws_manager.lock().await;
        let ws = mgr.active();
        if ws.source == WorkspaceSource::Default {
            return Ok(None);
        }
        ws.path.clone()
    };
    let session_manager = {
        let guard = state.lock().await;
        Arc::clone(&guard.session_manager)
    };
    migrations::status(
        &session_manager,
        parse_session_id(&session_id)?,
        &workspace,
        TargetSelection {
            database: database.as_deref(),
            schema: schema.as_deref(),
        },
    )
    .await
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_confirmation_requires_a_matching_single_use_token() {
        let store = crate::commands::confirmation::ConfirmationTokenStore::new();
        assert!(!consume_migration_confirmation(&store, None).unwrap());

        let (wrong_action, _) = store.issue("clear_audit_log");
        assert!(consume_migration_confirmation(&store, Some(&wrong_action)).is_err());

        let (token, _) = store.issue(MIGRATION_CONFIRMATION_ACTION);
        assert!(consume_migration_confirmation(&store, Some(&token)).unwrap());
        assert!(consume_migration_confirmation(&store, Some(&token)).is_err());
    }
}
