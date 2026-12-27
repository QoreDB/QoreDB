// SPDX-License-Identifier: BUSL-1.1

use qore_service::schema_diff::{
    CapturedSchema, CompareOptions, GeneratedMigration, SchemaDelta, SchemaSnapshot,
    capture_schema, compare_schemas, generate_migration,
};
use tauri::State;

use super::data_generator::license_allows_pro;
use super::{SharedStateExt, parse_session_id};

async fn ensure_pro(state: &State<'_, crate::SharedState>) -> Result<(), String> {
    match license_allows_pro(state).await {
        true => Ok(()),
        false => Err("Schema comparison requires a Pro license.".to_string()),
    }
}

#[tauri::command]
pub async fn capture_schema_snapshot(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: Option<String>,
) -> Result<CapturedSchema, String> {
    ensure_pro(&state).await?;
    let session = parse_session_id(&session_id)?;
    let driver = state
        .session_manager()
        .await
        .get_driver(session)
        .await
        .map_err(|error| error.sanitized_message())?;
    capture_schema(driver, session, database.as_deref())
        .await
        .map_err(|error| error.sanitized())
}

#[tauri::command]
pub async fn compare_schema_snapshots(
    state: State<'_, crate::SharedState>,
    left: SchemaSnapshot,
    right: SchemaSnapshot,
    options: Option<CompareOptions>,
) -> Result<SchemaDelta, String> {
    ensure_pro(&state).await?;
    compare_schemas(&left, &right, &options.unwrap_or_default()).map_err(|error| error.sanitized())
}

/// Writes the script without saving or running it.
#[tauri::command]
pub async fn generate_schema_migration(
    state: State<'_, crate::SharedState>,
    before: SchemaSnapshot,
    after: SchemaSnapshot,
) -> Result<GeneratedMigration, String> {
    ensure_pro(&state).await?;
    generate_migration(&before, &after).map_err(|error| error.sanitized())
}
