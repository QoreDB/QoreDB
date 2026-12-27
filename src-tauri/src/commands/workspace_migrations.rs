// SPDX-License-Identifier: Apache-2.0

//! Desktop commands over the active workspace's `.qoredb/migrations/` files.
//! Naming, parsing and linting live in `qore_service::migrations::files`.

use std::fs;

use qore_service::migrations::files::{
    MigrationSummary, list_migration_filenames, parse_version, read_migration_file, summarize,
    validate_migration_filename, validate_new_migration_filename,
};
use tauri::State;

use crate::commands::workspace::SharedWorkspaceManager;
use crate::engine::error::EngineError;
use crate::workspace::types::WorkspaceSource;
use crate::workspace::write_registry::WriteRegistry;

/// Lists the migrations of the active workspace, sorted by version.
/// Returns None if the workspace is the default (migrations are file-based only).
#[tauri::command]
pub async fn ws_list_migrations(
    ws_manager: State<'_, SharedWorkspaceManager>,
) -> Result<Option<Vec<MigrationSummary>>, String> {
    let mgr = ws_manager.lock().await;
    let ws = mgr.active();

    if ws.source == WorkspaceSource::Default {
        return Ok(None);
    }

    let filenames = list_migration_filenames(&ws.path)?;
    Ok(Some(filenames.iter().map(|f| summarize(f)).collect()))
}

/// Reads the raw content of a migration file.
/// Returns None if the workspace is the default.
#[tauri::command]
pub async fn ws_read_migration(
    ws_manager: State<'_, SharedWorkspaceManager>,
    filename: String,
) -> Result<Option<String>, String> {
    let mgr = ws_manager.lock().await;
    let ws = mgr.active();

    if ws.source == WorkspaceSource::Default {
        return Ok(None);
    }

    let content = read_migration_file(&ws.path, &filename)?;
    Ok(Some(content))
}

/// Writes (creates or overwrites) a migration file.
/// Does nothing if the workspace is the default.
#[tauri::command]
pub async fn ws_write_migration(
    ws_manager: State<'_, SharedWorkspaceManager>,
    write_registry: State<'_, WriteRegistry>,
    filename: String,
    content: String,
) -> Result<bool, String> {
    let mgr = ws_manager.lock().await;
    let ws = mgr.active();

    if ws.source == WorkspaceSource::Default {
        return Ok(false);
    }

    validate_new_migration_filename(&filename)?;

    // The version prefix is the history table's primary key: two files sharing
    // one would share a single row. Overwriting the same file stays allowed.
    let version = parse_version(&filename)?;
    if let Some(other) = list_migration_filenames(&ws.path)?
        .into_iter()
        .find(|f| f != &filename && parse_version(f).is_ok_and(|v| v == version))
    {
        return Err(
            EngineError::internal(format!("Version {version} is already used by {other}"))
                .to_string(),
        );
    }

    let dir = ws.path.join("migrations");
    fs::create_dir_all(&dir).map_err(|e| {
        EngineError::internal(format!("Failed to create migrations dir: {}", e)).to_string()
    })?;

    let path = dir.join(&filename);
    write_registry.register_with_auto_unregister(path.clone());
    fs::write(&path, content).map_err(|e| {
        EngineError::internal(format!("Failed to write migration: {}", e)).to_string()
    })?;

    Ok(true)
}

/// Deletes a migration file.
/// Does nothing if the workspace is the default.
#[tauri::command]
pub async fn ws_delete_migration(
    ws_manager: State<'_, SharedWorkspaceManager>,
    write_registry: State<'_, WriteRegistry>,
    filename: String,
) -> Result<bool, String> {
    let mgr = ws_manager.lock().await;
    let ws = mgr.active();

    if ws.source == WorkspaceSource::Default {
        return Ok(false);
    }

    validate_migration_filename(&filename)?;
    let path = ws.path.join("migrations").join(&filename);
    if !path.exists() {
        return Ok(false);
    }

    write_registry.register_with_auto_unregister(path.clone());
    fs::remove_file(&path).map_err(|e| {
        EngineError::internal(format!("Failed to delete migration: {}", e)).to_string()
    })?;

    Ok(true)
}
