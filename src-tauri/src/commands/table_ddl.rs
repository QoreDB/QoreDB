// SPDX-License-Identifier: Apache-2.0

use qore_sql::ddl::{DdlScript, Renames, TableDefinition};
use serde::Serialize;
use tauri::State;

use super::{SharedStateExt, parse_session_id};
use crate::engine::types::Namespace;

#[derive(Debug, Serialize)]
pub struct TableDefinitionResponse {
    pub success: bool,
    pub definition: Option<TableDefinition>,
    pub error: Option<String>,
}

#[tauri::command]
pub async fn read_table_definition(
    state: State<'_, crate::SharedState>,
    session_id: String,
    namespace: Namespace,
    table: String,
) -> Result<TableDefinitionResponse, String> {
    let session_manager = state.session_manager().await;
    let session = parse_session_id(&session_id)?;
    let read = qore_service::table_ddl::read_table_definition(
        &session_manager,
        session,
        &namespace,
        &table,
    )
    .await;
    Ok(match read {
        Ok(definition) => TableDefinitionResponse {
            success: true,
            definition: Some(definition),
            error: None,
        },
        Err(error) => TableDefinitionResponse {
            success: false,
            definition: None,
            error: Some(error.sanitized()),
        },
    })
}

/// Writes SQL without running it: that goes through the usual query command,
/// and its guards.
#[tauri::command]
pub fn build_table_ddl(
    driver: String,
    before: Option<TableDefinition>,
    after: TableDefinition,
    renames: Option<Renames>,
) -> Result<DdlScript, String> {
    qore_service::table_ddl::build_table_ddl(
        &driver,
        before.as_ref(),
        &after,
        &renames.unwrap_or_default(),
    )
    .map_err(|error| error.sanitized())
}
