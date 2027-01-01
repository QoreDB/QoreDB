// SPDX-License-Identifier: Apache-2.0

//! Tauri commands for the backup / restore subsystem.
//!
//! Frontend usage:
//! ```ts
//! const tools = await invoke('detect_backup_tools');
//! await invoke('set_backup_tool_path', { tool: 'pg_dump', path: '/usr/local/bin/pg_dump' });
//! const outcome = await invoke('start_backup', { options, connectionId, projectId });
//! // Listen for live progress: window.listen('backup-progress', cb);
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use tauri::{AppHandle, Emitter, State};

use crate::backup::runner::{ActiveBackups, EventSink};
use crate::backup::{
    BLOCKED_BY_POLICY, BackupEvent, BackupFormat, BackupJobOutcome, BackupMode, BackupOptions,
    BackupTool, BackupToolInfo, BackupToolPaths, CONFIRMATION_REQUIRED, READ_ONLY, RestoreOptions,
    TOOL_MISSING, detect_tool, run_backup, run_duckdb_backup, run_duckdb_restore, run_restore,
};
use crate::commands::connection::resolve_saved_connection;
use crate::commands::workspace::SharedWorkspaceManager;
use crate::engine::session_manager::open_network_path;
use crate::engine::types::ConnectionConfig;
use crate::interceptor::{Environment, QueryExecutionResult, SafetyAction, map_environment};
use crate::policy::SafetyPolicy;

/// Event topic emitted on every line of stdout/stderr and on completion.
const BACKUP_EVENT: &str = "backup-progress";

#[derive(Debug, serde::Serialize)]
pub struct DetectBackupToolsResponse {
    pub tools: Vec<BackupToolInfo>,
}

/// Resolve every known backup binary against `$PATH` and any saved override.
#[tauri::command]
pub async fn detect_backup_tools(
    state: State<'_, crate::SharedState>,
) -> Result<DetectBackupToolsResponse, String> {
    let overrides = {
        let state = state.lock().await;
        Arc::clone(&state.backup_tool_paths)
    };

    let tools = BackupTool::all()
        .iter()
        .map(|tool| detect_tool(*tool, &overrides))
        .collect();

    Ok(DetectBackupToolsResponse { tools })
}

/// Register a custom path for a tool. Pass an empty string to clear it.
///
/// The path is validated before being stored: it must point at an existing,
/// non-symlink file whose basename matches the expected binary name for the
/// requested tool (e.g. only `pg_dump` / `pg_dump.exe` for `BackupTool::PgDump`).
/// Without this check, an attacker who could invoke this IPC command from the
/// webview could redirect `pg_dump` to `/bin/sh` or any other binary, which
/// would then run with the arguments the backup runner produces (cf. audit
/// B6-C3).
#[tauri::command]
pub async fn set_backup_tool_path(
    state: State<'_, crate::SharedState>,
    tool: BackupTool,
    path: String,
) -> Result<(), String> {
    let overrides = {
        let state = state.lock().await;
        Arc::clone(&state.backup_tool_paths)
    };

    let trimmed = path.trim();
    if trimmed.is_empty() {
        overrides.clear(tool);
        return Ok(());
    }

    let validated = validate_backup_tool_path(tool, trimmed)?;
    overrides.set(tool, validated);
    Ok(())
}

/// Resolves `path` to a real, existing file and verifies that its basename
/// matches the expected binary name (or `<name>.exe` on any platform — Wine
/// setups under Linux ship `.exe` artefacts).
fn validate_backup_tool_path(tool: BackupTool, path: &str) -> Result<PathBuf, String> {
    let candidate = PathBuf::from(path);

    // Reject relative paths — an override is meant to point at a specific
    // installation, not a `$PATH` lookup.
    if !candidate.is_absolute() {
        return Err(format!("Backup tool path must be absolute, got `{}`", path));
    }

    // Resolve symlinks. This both catches `pg_dump -> /bin/sh` (the symlink
    // attack) and surfaces dangling-symlink misconfiguration up-front.
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|e| format!("Backup tool path `{}` is not accessible: {}", path, e))?;

    let metadata = std::fs::metadata(&canonical)
        .map_err(|e| format!("Backup tool path `{}` stat failed: {}", path, e))?;
    if !metadata.is_file() {
        return Err(format!("Backup tool path `{}` is not a regular file", path));
    }

    let basename = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("Backup tool path `{}` has no filename", path))?;
    let expected = tool.binary_name();
    let basename_lower = basename.to_ascii_lowercase();
    let matches = basename_lower == expected || basename_lower == format!("{}.exe", expected);
    if !matches {
        return Err(format!(
            "Backup tool path `{}` does not match expected binary `{}` (got `{}`)",
            path, expected, basename
        ));
    }

    Ok(canonical)
}

/// Where to connect is not part of the request: host, user, TLS, tunnel and
/// protections come from the saved connection, never from the caller.
#[derive(Deserialize)]
pub struct BackupRequest {
    pub mode: BackupMode,
    pub format: BackupFormat,
    /// Overrides the saved password when set.
    pub password: Option<String>,
    /// A sibling of the connection's own database, for servers that list several.
    pub database: Option<String>,
    pub tables: Vec<String>,
    pub output_path: PathBuf,
}

/// See [`BackupRequest`].
#[derive(Deserialize)]
pub struct RestoreRequest {
    pub password: Option<String>,
    pub database: Option<String>,
    pub input_path: PathBuf,
    pub format: BackupFormat,
}

async fn resolve_target(
    app: &AppHandle,
    state: &State<'_, crate::SharedState>,
    ws_manager: &State<'_, SharedWorkspaceManager>,
    project_id: &str,
    connection_id: &str,
    password: Option<String>,
    database: Option<String>,
) -> Result<ConnectionConfig, String> {
    if state.lock().await.vault_lock.is_locked() {
        return Err("Vault is locked".to_string());
    }
    let (mut config, ..) =
        resolve_saved_connection(app, ws_manager, project_id, connection_id).await?;
    if let Some(password) = password.filter(|value| !value.is_empty()) {
        config.password = password;
    }
    if let Some(database) = database.filter(|value| !value.is_empty()) {
        config.database = Some(database);
    }
    Ok(config)
}

fn tool_path(tool: BackupTool, overrides: &BackupToolPaths) -> Result<PathBuf, String> {
    detect_tool(tool, overrides)
        .path
        .ok_or_else(|| format!("{TOOL_MISSING}: {}", tool.binary_name()))
}

fn is_file_database(config: &ConnectionConfig) -> bool {
    matches!(config.driver.as_str(), "sqlite" | "duckdb")
}

/// Spawn the right binary for the given driver, stream events, return the
/// final outcome. DuckDB short-circuits to the driver since it ships
/// `EXPORT DATABASE` natively and needs no external binary.
#[tauri::command]
pub async fn start_backup(
    app: AppHandle,
    state: State<'_, crate::SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    options: BackupRequest,
    connection_id: String,
    project_id: String,
) -> Result<BackupJobOutcome, String> {
    let config = resolve_target(
        &app,
        &state,
        &ws_manager,
        &project_id,
        &connection_id,
        options.password,
        options.database,
    )
    .await?;
    let options = BackupOptions {
        config,
        mode: options.mode,
        format: options.format,
        tables: options.tables,
        stored_code: Vec::new(),
        output_path: options.output_path,
    };

    let (overrides, active, sessions) = {
        let state = state.lock().await;
        (
            Arc::clone(&state.backup_tool_paths),
            Arc::clone(&state.active_backups),
            Arc::clone(&state.session_manager),
        )
    };
    let sink: Arc<dyn EventSink> = Arc::new(AppHandleSink { app });

    if options.config.driver == "duckdb" {
        return run_duckdb_backup(options, sessions, sink, active).await;
    }

    let tool = backup_tool_for_driver(&options.config.driver, options.format)?;
    let binary = tool_path(tool, &overrides)?;
    if is_file_database(&options.config) {
        return run_backup(binary, tool, options, sink, active).await;
    }

    // Held until the tool has finished: dropping it closes the tunnel.
    let (config, _network) = open_network_path(&options.config)
        .await
        .map_err(|e| e.sanitized_message())?;
    let options = BackupOptions { config, ..options };
    run_backup(binary, tool, options, sink, active).await
}

/// A restore runs statements nobody has read: whatever the file holds, it is
/// treated as a dangerous query.
fn authorize_restore(
    config: &ConnectionConfig,
    policy: &SafetyPolicy,
    acknowledged: bool,
) -> Result<(), String> {
    if config.read_only {
        return Err(READ_ONLY.to_string());
    }
    if map_environment(&config.environment) == Environment::Production {
        if policy.prod_block_dangerous_sql {
            return Err(BLOCKED_BY_POLICY.to_string());
        }
        if policy.prod_require_confirmation && !acknowledged {
            return Err(CONFIRMATION_REQUIRED.to_string());
        }
    }
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn start_restore(
    app: AppHandle,
    state: State<'_, crate::SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    options: RestoreRequest,
    connection_id: String,
    project_id: String,
    acknowledged_dangerous: Option<bool>,
    confirmation_token: Option<String>,
) -> Result<BackupJobOutcome, String> {
    // A restore needs no session: its token is bound to the connection instead.
    let acknowledged = crate::commands::confirmation::acknowledge_dangerous(
        &state,
        &connection_id,
        acknowledged_dangerous,
        confirmation_token.as_deref(),
    )
    .await?;
    let config = resolve_target(
        &app,
        &state,
        &ws_manager,
        &project_id,
        &connection_id,
        options.password,
        options.database,
    )
    .await?;

    let (overrides, active, sessions, interceptor, policy, query_cache) = {
        let state = state.lock().await;
        (
            Arc::clone(&state.backup_tool_paths),
            Arc::clone(&state.active_backups),
            Arc::clone(&state.session_manager),
            Arc::clone(&state.interceptor),
            state.policy.clone(),
            Arc::clone(&state.query_cache),
        )
    };
    authorize_restore(&config, &policy, acknowledged)?;

    // The user's own safety rules, and a trace in the audit log.
    let context = interceptor.build_context(
        &connection_id,
        &format!("RESTORE DATABASE FROM '{}'", options.input_path.display()),
        &config.driver,
        map_environment(&config.environment),
        config.read_only,
        acknowledged,
        config.database.as_deref(),
        None,
        true,
    );
    let safety = interceptor.pre_execute(&context);
    let started = std::time::Instant::now();
    let result = if safety.allowed {
        let options = RestoreOptions {
            config,
            input_path: options.input_path,
            format: options.format,
        };
        let sink: Arc<dyn EventSink> = Arc::new(AppHandleSink { app });
        let result = restore(options, &overrides, Arc::clone(&sessions), sink, active).await;
        // A restore that failed may have written too.
        for session in sessions.sessions_of_connection(&connection_id).await {
            if let Some(key) = sessions.connection_key(session).await {
                query_cache.invalidate_connection(&key);
            }
        }
        result
    } else {
        let code = match safety.action {
            SafetyAction::RequireConfirmation => CONFIRMATION_REQUIRED,
            _ => BLOCKED_BY_POLICY,
        };
        Err(format!("{code}: {}", safety.message.unwrap_or_default()))
    };
    interceptor.post_execute(
        &context,
        &QueryExecutionResult {
            success: result.as_ref().is_ok_and(|outcome| outcome.success),
            error: result.as_ref().err().cloned(),
            execution_time_ms: started.elapsed().as_secs_f64() * 1000.0,
            row_count: None,
        },
        !safety.allowed,
        safety.triggered_rule.as_deref(),
    );
    result
}

async fn restore(
    options: RestoreOptions,
    overrides: &BackupToolPaths,
    sessions: Arc<crate::engine::session_manager::SessionManager>,
    sink: Arc<dyn EventSink>,
    active: Arc<ActiveBackups>,
) -> Result<BackupJobOutcome, String> {
    if options.config.driver == "duckdb" {
        return run_duckdb_restore(options, sessions, sink, active).await;
    }

    let tool = restore_tool_for_driver(&options.config.driver, options.format)?;
    let binary = tool_path(tool, overrides)?;
    if is_file_database(&options.config) {
        return run_restore(binary, tool, options, sink, active).await;
    }

    // Held until the tool has finished: dropping it closes the tunnel.
    let (config, _network) = open_network_path(&options.config)
        .await
        .map_err(|e| e.sanitized_message())?;
    let options = RestoreOptions { config, ..options };
    run_restore(binary, tool, options, sink, active).await
}

/// Cancel a running backup or restore job. Returns `true` if the job was found
/// and signalled.
#[tauri::command]
pub async fn cancel_backup(
    state: State<'_, crate::SharedState>,
    job_id: String,
) -> Result<bool, String> {
    let active: Arc<ActiveBackups> = {
        let state = state.lock().await;
        Arc::clone(&state.active_backups)
    };
    Ok(active.cancel(&job_id))
}

fn backup_tool_for_driver(driver: &str, format: BackupFormat) -> Result<BackupTool, String> {
    let driver_lower = driver.to_ascii_lowercase();
    match (driver_lower.as_str(), format) {
        // PostgreSQL family — supabase / neon / timescale all reuse pg_dump.
        (
            "postgres" | "postgresql" | "supabase" | "neon" | "timescaledb" | "cockroachdb"
            | "yugabytedb",
            _,
        ) => Ok(BackupTool::PgDump),
        ("mysql" | "planetscale" | "tidb" | "starrocks" | "doris" | "singlestore", _) => {
            Ok(BackupTool::MysqlDump)
        }
        ("mariadb", _) => Ok(BackupTool::MariaDbDump),
        ("mongodb" | "documentdb", _) => Ok(BackupTool::MongoDump),
        ("sqlite", _) => Ok(BackupTool::Sqlite3),
        (other, _) => Err(format!("Backup not supported for driver '{}'", other)),
    }
}

fn restore_tool_for_driver(driver: &str, format: BackupFormat) -> Result<BackupTool, String> {
    let driver_lower = driver.to_ascii_lowercase();
    match (driver_lower.as_str(), format) {
        (
            "postgres" | "postgresql" | "supabase" | "neon" | "timescaledb" | "cockroachdb"
            | "yugabytedb",
            BackupFormat::PostgresCustom,
        ) => Ok(BackupTool::PgRestore),
        (
            "postgres" | "postgresql" | "supabase" | "neon" | "timescaledb" | "cockroachdb"
            | "yugabytedb",
            _,
        ) => Ok(BackupTool::Psql),
        (
            "mysql" | "mariadb" | "planetscale" | "tidb" | "starrocks" | "doris" | "singlestore",
            _,
        ) => Ok(BackupTool::Mysql),
        ("mongodb" | "documentdb", _) => Ok(BackupTool::MongoRestore),
        ("sqlite", _) => Ok(BackupTool::Sqlite3),
        (other, _) => Err(format!("Restore not supported for driver '{}'", other)),
    }
}

struct AppHandleSink {
    app: AppHandle,
}

impl EventSink for AppHandleSink {
    fn emit(&self, job_id: &str, event: BackupEvent) {
        // Tag every event with its job_id so multiple concurrent jobs can
        // share the same window listener.
        let payload = serde_json::json!({
            "job_id": job_id,
            "event": event,
        });
        let _ = self.app.emit(BACKUP_EVENT, payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_obeys_the_protections_of_the_connection() {
        let policy = |block| SafetyPolicy {
            prod_require_confirmation: true,
            prod_block_dangerous_sql: block,
            max_query_duration_ms: None,
            max_result_rows: None,
            max_concurrent_queries: None,
            query_rate_limit_enabled: true,
        };
        let connection = |environment: &str, read_only| ConnectionConfig {
            environment: environment.into(),
            read_only,
            ..Default::default()
        };
        let restore = |environment, read_only, block, acknowledged| {
            authorize_restore(
                &connection(environment, read_only),
                &policy(block),
                acknowledged,
            )
        };

        assert_eq!(
            restore("development", true, false, true),
            Err(READ_ONLY.to_string())
        );
        assert_eq!(restore("development", false, false, false), Ok(()));
        assert_eq!(
            restore("production", false, false, false),
            Err(CONFIRMATION_REQUIRED.to_string())
        );
        assert_eq!(restore("production", false, false, true), Ok(()));
        assert_eq!(
            restore("production", false, true, true),
            Err(BLOCKED_BY_POLICY.to_string())
        );
    }

    #[test]
    fn wire_compatible_drivers_select_their_protocol_tools() {
        for driver in ["tidb", "starrocks", "doris", "singlestore"] {
            assert_eq!(
                backup_tool_for_driver(driver, BackupFormat::Sql),
                Ok(BackupTool::MysqlDump)
            );
            assert_eq!(
                restore_tool_for_driver(driver, BackupFormat::Sql),
                Ok(BackupTool::Mysql)
            );
        }
        assert_eq!(
            backup_tool_for_driver("yugabytedb", BackupFormat::Sql),
            Ok(BackupTool::PgDump)
        );
        assert_eq!(
            restore_tool_for_driver("yugabytedb", BackupFormat::PostgresCustom),
            Ok(BackupTool::PgRestore)
        );
    }
}
