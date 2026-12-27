// SPDX-License-Identifier: Apache-2.0

//! Exports the full DDL schema (tables, routines, triggers, events)
//! of a database to a .sql file.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::State;
use tracing::instrument;

use super::{SharedStateExt, parse_session_id};
use crate::engine::schema_export::{generate_tables_ddl, in_comment};
use crate::engine::sql_generator::SqlDialect;
use crate::engine::types::{
    CollectionListOptions, CollectionType, Namespace, RoutineListOptions, SequenceListOptions,
    TriggerListOptions,
};

#[derive(Debug, Deserialize)]
pub struct SchemaExportOptions {
    pub include_tables: Option<bool>,
    pub include_routines: Option<bool>,
    pub include_triggers: Option<bool>,
    pub include_events: Option<bool>,
    pub include_sequences: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct ExportSchemaResponse {
    pub success: bool,
    pub table_count: u32,
    pub routine_count: u32,
    pub trigger_count: u32,
    pub event_count: u32,
    pub sequence_count: u32,
    pub file_size_bytes: u64,
    pub error: Option<String>,
}

#[tauri::command]
#[instrument(
    skip(state, options),
    fields(session_id = %session_id, database = %database, schema = ?schema)
)]
pub async fn export_schema(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    file_path: String,
    options: SchemaExportOptions,
) -> Result<ExportSchemaResponse, String> {
    let session_manager = state.session_manager().await;
    let session = parse_session_id(&session_id)?;

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    let driver_id = driver.driver_id();

    // NoSQL drivers have no DDL dialect.
    if SqlDialect::from_driver_id(driver_id).is_none() {
        return Ok(ExportSchemaResponse {
            success: false,
            table_count: 0,
            routine_count: 0,
            trigger_count: 0,
            event_count: 0,
            sequence_count: 0,
            file_size_bytes: 0,
            error: Some("Schema export is not supported for this driver".to_string()),
        });
    }

    let namespace = Namespace {
        database: database.clone(),
        schema: schema.clone(),
    };

    let include_tables = options.include_tables.unwrap_or(true);
    let include_routines = options.include_routines.unwrap_or(true);
    let include_triggers = options.include_triggers.unwrap_or(true);
    let include_events = options.include_events.unwrap_or(true);
    let include_sequences = options.include_sequences.unwrap_or(true);

    let mut output = String::new();
    let mut table_count: u32 = 0;
    let mut routine_count: u32 = 0;
    let mut trigger_count: u32 = 0;
    let mut event_count: u32 = 0;
    let mut sequence_count: u32 = 0;

    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    output.push_str("-- ================================================\n");
    output.push_str("-- QoreDB Schema Export\n");
    output.push_str(&format!("-- Database: {}\n", database));
    if let Some(ref s) = schema {
        output.push_str(&format!("-- Schema: {}\n", s));
    }
    output.push_str(&format!("-- Driver: {}\n", driver_id));
    output.push_str(&format!("-- Date: {}\n", now));
    output.push_str("-- ================================================\n\n");

    // Before the tables, whose defaults may use them.
    if include_sequences && driver.supports_sequences() {
        let sequences = driver
            .list_sequences(
                session,
                &namespace,
                SequenceListOptions {
                    search: None,
                    page: None,
                    page_size: Some(10000),
                },
            )
            .await
            .map_err(|e| e.sanitized_message())?;

        if !sequences.sequences.is_empty() {
            output.push_str("-- ================================================\n");
            output.push_str("-- SEQUENCES\n");
            output.push_str("-- ================================================\n\n");

            for seq in &sequences.sequences {
                match driver
                    .get_sequence_definition(session, &namespace, &seq.name)
                    .await
                {
                    Ok(def) => {
                        output.push_str(&format!("-- Sequence: {}\n", seq.name));
                        output.push_str(&def.definition);
                        if !def.definition.ends_with(';') {
                            output.push(';');
                        }
                        output.push_str("\n\n");
                        sequence_count += 1;
                    }
                    Err(e) => {
                        output.push_str(&format!(
                            "-- ERROR: Failed to get definition for sequence {}: {}\n\n",
                            seq.name, e
                        ));
                    }
                }
            }
        }
    }

    if include_tables {
        let collections = driver
            .list_collections(
                session,
                &namespace,
                CollectionListOptions {
                    search: None,
                    page: None,
                    page_size: Some(10000),
                },
            )
            .await
            .map_err(|e| e.sanitized_message())?;

        let (tables, views): (Vec<_>, Vec<_>) = collections
            .collections
            .iter()
            .filter(|c| {
                matches!(
                    c.collection_type,
                    CollectionType::Table | CollectionType::View | CollectionType::MaterializedView
                )
            })
            .partition(|c| matches!(c.collection_type, CollectionType::Table));

        if !tables.is_empty() {
            output.push_str("-- ================================================\n");
            output.push_str("-- TABLES\n");
            output.push_str("-- ================================================\n\n");

            let mut described = Vec::with_capacity(tables.len());
            for table in &tables {
                match driver
                    .describe_table(session, &namespace, &table.name)
                    .await
                {
                    Ok(schema) => described.push((table.name.clone(), schema)),
                    Err(e) => {
                        output.push_str(&format!(
                            "-- ERROR: Failed to describe table {}: {}\n\n",
                            in_comment(&table.name),
                            in_comment(&e.sanitized_message())
                        ));
                    }
                }
            }
            table_count = described.len() as u32;
            if let Some(ddl) = generate_tables_ddl(&described, &namespace, driver_id) {
                output.push_str(&ddl);
            }
        }

        if !views.is_empty() {
            output.push_str("-- ================================================\n");
            output.push_str("-- VIEWS (not exported: QoreDB does not read their definition)\n");
            output.push_str("-- ================================================\n\n");
            for view in &views {
                output.push_str(&format!("-- View: {}\n", in_comment(&view.name)));
            }
            output.push('\n');
        }
    }

    if include_routines && driver.supports_routines() {
        let routines = driver
            .list_routines(
                session,
                &namespace,
                RoutineListOptions {
                    search: None,
                    page: None,
                    page_size: Some(10000),
                    routine_type: None,
                },
            )
            .await
            .map_err(|e| e.sanitized_message())?;

        if !routines.routines.is_empty() {
            output.push_str("-- ================================================\n");
            output.push_str("-- FUNCTIONS & PROCEDURES\n");
            output.push_str("-- ================================================\n\n");

            for routine in &routines.routines {
                let args = if routine.arguments.is_empty() {
                    None
                } else {
                    Some(routine.arguments.as_str())
                };

                match driver
                    .get_routine_definition(
                        session,
                        &namespace,
                        &routine.name,
                        routine.routine_type.clone(),
                        args,
                    )
                    .await
                {
                    Ok(def) => {
                        output.push_str(&format!(
                            "-- {:?}: {}\n",
                            routine.routine_type, routine.name
                        ));
                        output.push_str(&def.definition);
                        if !def.definition.ends_with(';') {
                            output.push(';');
                        }
                        output.push_str("\n\n");
                        routine_count += 1;
                    }
                    Err(e) => {
                        output.push_str(&format!(
                            "-- ERROR: Failed to get definition for {:?} {}: {}\n\n",
                            routine.routine_type, routine.name, e
                        ));
                    }
                }
            }
        }
    }

    if include_triggers && driver.supports_triggers() {
        let triggers = driver
            .list_triggers(
                session,
                &namespace,
                TriggerListOptions {
                    search: None,
                    page: None,
                    page_size: Some(10000),
                },
            )
            .await
            .map_err(|e| e.sanitized_message())?;

        if !triggers.triggers.is_empty() {
            output.push_str("-- ================================================\n");
            output.push_str("-- TRIGGERS\n");
            output.push_str("-- ================================================\n\n");

            for trigger in &triggers.triggers {
                match driver
                    .get_trigger_definition(session, &namespace, &trigger.name)
                    .await
                {
                    Ok(def) => {
                        output.push_str(&format!(
                            "-- Trigger: {} ON {}\n",
                            trigger.name, trigger.table_name
                        ));
                        output.push_str(&def.definition);
                        if !def.definition.ends_with(';') {
                            output.push(';');
                        }
                        output.push_str("\n\n");
                        trigger_count += 1;
                    }
                    Err(e) => {
                        output.push_str(&format!(
                            "-- ERROR: Failed to get definition for trigger {}: {}\n\n",
                            trigger.name, e
                        ));
                    }
                }
            }
        }
    }

    if include_events && driver.supports_events() {
        let events_list_options = crate::engine::types::EventListOptions {
            search: None,
            page: None,
            page_size: Some(10000),
        };

        let events = driver
            .list_events(session, &namespace, events_list_options)
            .await
            .map_err(|e| e.sanitized_message())?;

        if !events.events.is_empty() {
            output.push_str("-- ================================================\n");
            output.push_str("-- EVENTS\n");
            output.push_str("-- ================================================\n\n");

            for event in &events.events {
                match driver
                    .get_event_definition(session, &namespace, &event.name)
                    .await
                {
                    Ok(def) => {
                        output.push_str(&format!("-- Event: {}\n", event.name));
                        output.push_str(&def.definition);
                        if !def.definition.ends_with(';') {
                            output.push(';');
                        }
                        output.push_str("\n\n");
                        event_count += 1;
                    }
                    Err(e) => {
                        output.push_str(&format!(
                            "-- ERROR: Failed to get definition for event {}: {}\n\n",
                            event.name, e
                        ));
                    }
                }
            }
        }
    }

    // Validate the destination before writing: `file_path` comes from the
    // frontend and `tokio::fs::write` bypasses the Tauri `fs:scope` plugin
    // (cf. audit B6-C4). Without this guard, a forged IPC payload could
    // write `~/.ssh/authorized_keys` or `/etc/...`.
    let resolved = resolve_export_path(&file_path)?;

    let file_size_bytes = output.len() as u64;
    tokio::fs::write(&resolved, &output)
        .await
        .map_err(|e| format!("Failed to write file: {}", e))?;

    Ok(ExportSchemaResponse {
        success: true,
        table_count,
        routine_count,
        trigger_count,
        event_count,
        sequence_count,
        file_size_bytes,
        error: None,
    })
}

/// Whitelist of root directories the frontend may write schema dumps to.
/// Each entry is canonicalised on use so a symlink at `~/Documents` is
/// resolved before the prefix check. Returning an empty `Vec` is fine — the
/// caller will reject any path because no root matches.
fn allowed_export_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(p) = dirs::document_dir() {
        roots.push(p);
    }
    if let Some(p) = dirs::download_dir() {
        roots.push(p);
    }
    if let Some(p) = dirs::desktop_dir() {
        roots.push(p);
    }
    if let Some(mut p) = dirs::data_local_dir() {
        p.push("com.qoredb.app");
        roots.push(p);
    }
    roots
        .into_iter()
        .filter_map(|p| std::fs::canonicalize(&p).ok().or(Some(p)))
        .collect()
}

/// Resolve `requested` (frontend input) to an absolute path located under one
/// of the [`allowed_export_roots`]. Rejects:
/// * relative paths,
/// * paths whose parent directory cannot be canonicalised,
/// * paths that escape the whitelist via `..` once resolved.
fn resolve_export_path(requested: &str) -> Result<PathBuf, String> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return Err("Export path must not be empty".to_string());
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_absolute() {
        return Err(format!("Export path must be absolute, got `{}`", trimmed));
    }

    let parent = candidate
        .parent()
        .ok_or_else(|| format!("Export path `{}` has no parent directory", trimmed))?;
    let parent_canon = std::fs::canonicalize(parent)
        .map_err(|e| format!("Parent directory of `{}` is not accessible: {}", trimmed, e))?;

    let roots = allowed_export_roots();
    if !roots.iter().any(|root| parent_canon.starts_with(root)) {
        return Err(format!(
            "Export path `{}` is outside the allowed locations \
             (Documents, Downloads, Desktop, or app data directory)",
            trimmed
        ));
    }

    // Recombine the canonical parent with the requested filename so we don't
    // accidentally widen the path (e.g. symlinked Documents → /Volumes/Other).
    let filename = candidate
        .file_name()
        .ok_or_else(|| format!("Export path `{}` has no filename", trimmed))?;
    let mut resolved = parent_canon;
    resolved.push(Path::new(filename));
    Ok(resolved)
}
