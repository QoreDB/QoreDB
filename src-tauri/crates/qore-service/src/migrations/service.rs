// SPDX-License-Identifier: Apache-2.0

//! Migration use cases shared by the surfaces: status, plan, apply.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use qore_core::{DataEngine, SessionId};
use qore_drivers::session_manager::SessionManager;
use serde::Serialize;

use super::drivers::{
    default_schema_query, is_mysql_family, quotes_schema_target, schema_migration_driver_supported,
};
use super::files::{
    MigrationLintIssue, check_sections, lint_migrations, list_migration_filenames, parse_version,
    read_migration_file, split_up_down, summarize,
};
use super::history::{History, HistoryState, MigrationTarget, checksum_matches, inspect_history};
use super::runner::{
    ApplyClaim, ApplyMigrationResponse, MigrationBlockReason, MigrationDirection,
    MigrationOverrides, MigrationRun, blocked, fail, run_migration,
};
use super::script::read_script;
use crate::interceptor::{InterceptorPipeline, QuerySource, map_environment};
use crate::policy::SafetyPolicy;

pub struct MigrationServices<'a> {
    pub session_manager: &'a SessionManager,
    pub interceptor: &'a InterceptorPipeline,
    pub policy: &'a SafetyPolicy,
    pub source: QuerySource,
}

/// Database and schema a surface points a migration at. Blank values mean the
/// connection's own defaults.
#[derive(Debug, Clone, Copy, Default)]
pub struct TargetSelection<'a> {
    pub database: Option<&'a str>,
    pub schema: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct MigrationStatusEntry {
    pub version: String,
    pub name: String,
    pub filename: String,
    /// "applied" | "pending" | "rolled_back" | "failed"
    pub status: String,
    pub applied_at: Option<String>,
    /// Direction that failed on a non-transactional path. Lets the UI resume a
    /// failed rollback as `down` instead of accidentally offering `up`.
    pub failed_direction: Option<&'static str>,
    /// True when an applied file was edited after being applied (checksum drift).
    pub checksum_mismatch: bool,
    /// True when another file claims the same version: they would share one
    /// history row, so neither can be tracked correctly.
    pub duplicate_version: bool,
    /// True when the filename doesn't parse as `<version>_<slug>.sql`.
    pub malformed: bool,
}

/// A version the database says is in effect while no file describes it: deleted,
/// or applied from a branch this checkout does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrphanedMigration {
    pub version: String,
    pub name: String,
    /// "applied" | "failed"
    pub status: &'static str,
    pub applied_at: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MigrationStatusReport {
    /// Schema unqualified names resolve to, when the engine has such a notion
    /// and it could be determined.
    pub schema: Option<String>,
    pub migrations: Vec<MigrationStatusEntry>,
    pub orphans: Vec<OrphanedMigration>,
}

#[derive(Debug, Serialize)]
pub struct PlannedMigration {
    pub version: String,
    pub name: String,
    pub filename: String,
    /// Older than a version already applied.
    pub out_of_order: bool,
    pub statements: Vec<String>,
}

/// Something that stops the pending migrations from being applied as planned.
#[derive(Debug, Serialize)]
pub struct MigrationProblem {
    pub reason: MigrationBlockReason,
    pub message: String,
    pub overridable: bool,
}

#[derive(Debug, Serialize)]
pub struct MigrationPlan {
    pub schema: Option<String>,
    pub pending: Vec<PlannedMigration>,
    pub problems: Vec<MigrationProblem>,
    pub orphans: Vec<OrphanedMigration>,
}

#[derive(Debug, Serialize)]
pub struct AppliedMigration {
    pub version: String,
    pub filename: String,
    pub execution_ms: u64,
}

#[derive(Debug, Serialize)]
pub struct ApplyPendingReport {
    pub success: bool,
    pub applied: Vec<AppliedMigration>,
    /// The file the run stopped on, when a migration was refused or failed.
    pub stopped_on: Option<String>,
    pub failure: Option<ApplyMigrationResponse>,
}

pub struct ApplyRequest<'a> {
    pub filename: &'a str,
    pub direction: MigrationDirection,
    pub acknowledged: bool,
    pub overrides: MigrationOverrides,
}

struct MigrationFile {
    filename: String,
    content: String,
}

fn load_files(workspace: &Path) -> Result<Vec<MigrationFile>, String> {
    list_migration_filenames(workspace)?
        .into_iter()
        .map(|filename| {
            // A name the readers refuse is still listed, flagged as malformed.
            let path = workspace.join("migrations").join(&filename);
            let content = std::fs::read_to_string(&path)
                .map_err(|e| format!("Failed to read migration `{filename}`: {e}"))?;
            Ok(MigrationFile { filename, content })
        })
        .collect()
}

async fn session_driver(
    session_manager: &SessionManager,
    session: SessionId,
) -> Result<Arc<dyn DataEngine>, String> {
    session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())
}

/// Settles which schema a run works in. An explicit schema is refused where the
/// driver would ignore it, since the script would run somewhere else.
async fn resolve_target(
    driver: Arc<dyn DataEngine>,
    session: SessionId,
    selection: TargetSelection<'_>,
) -> Result<MigrationTarget, String> {
    let mut target = MigrationTarget::new(
        driver,
        session,
        selection.database.unwrap_or_default(),
        selection.schema,
    );
    let driver_id = target.driver_id();
    if target.schema.is_some() {
        if !quotes_schema_target(driver_id) {
            return Err(format!(
                "Driver '{driver_id}' does not support choosing a target schema"
            ));
        }
        return Ok(target);
    }
    if let Some(sql) = default_schema_query(driver_id) {
        // Unreadable: keep the engine's own resolution, as before this existed.
        if let Ok(result) = target.execute(sql).await {
            target.default_schema = result
                .rows
                .first()
                .and_then(|row| row.values.first())
                .and_then(|value| value.as_text())
                .map(str::to_string);
        }
    }
    Ok(target)
}

fn unsupported(driver_id: &str) -> String {
    format!("Driver '{driver_id}' is not supported by the Migrations Manager")
}

async fn inspect(
    session_manager: &SessionManager,
    session: SessionId,
    selection: TargetSelection<'_>,
) -> Result<(MigrationTarget, History), String> {
    let driver = session_driver(session_manager, session).await?;
    let driver_id = driver.driver_id();
    if !schema_migration_driver_supported(driver_id) {
        return Err(unsupported(driver_id));
    }
    let target = resolve_target(driver, session, selection).await?;
    if is_mysql_family(driver_id) && target.namespace().is_none() {
        return Err("Select a target database to read the migration history.".to_string());
    }
    let history = inspect_history(&target).await?;
    Ok((target, history))
}

/// Applied, pending and orphaned migrations. Never writes, so it also works on
/// a read-only session.
pub async fn status(
    session_manager: &SessionManager,
    session: SessionId,
    workspace: &Path,
    selection: TargetSelection<'_>,
) -> Result<MigrationStatusReport, String> {
    let files = load_files(workspace)?;
    let (target, history) = inspect(session_manager, session, selection).await?;
    Ok(MigrationStatusReport {
        schema: target.effective_schema().map(str::to_string),
        migrations: status_entries(&files, &history),
        orphans: orphans(&files, &history),
    })
}

fn issues_of(files: &[MigrationFile]) -> Vec<MigrationLintIssue> {
    let filenames: Vec<String> = files.iter().map(|f| f.filename.clone()).collect();
    lint_migrations(&filenames)
}

fn status_entries(files: &[MigrationFile], history: &History) -> Vec<MigrationStatusEntry> {
    let issues = issues_of(files);
    files
        .iter()
        .map(|file| {
            let summary = summarize(&file.filename);
            let row = history.find(&summary.version);
            let state = row.map(|row| row.state());
            MigrationStatusEntry {
                status: match state {
                    Some(HistoryState::Applied) => "applied",
                    Some(HistoryState::RolledBack) => "rolled_back",
                    Some(HistoryState::Failed) => "failed",
                    None => "pending",
                }
                .to_string(),
                applied_at: row.and_then(|row| row.applied_at.clone()),
                failed_direction: row.and_then(|row| row.failed_direction()),
                checksum_mismatch: state == Some(HistoryState::Applied)
                    && row.is_some_and(|row| !checksum_matches(&row.checksum, &file.content)),
                duplicate_version: issues.iter().any(|i| i.affects_duplicate(&file.filename)),
                malformed: issues.iter().any(|i| i.affects_malformed(&file.filename)),
                version: summary.version,
                name: summary.name,
                filename: file.filename.clone(),
            }
        })
        .collect()
}

fn orphans(files: &[MigrationFile], history: &History) -> Vec<OrphanedMigration> {
    let known: HashSet<String> = files
        .iter()
        .map(|f| summarize(&f.filename).version)
        .collect();
    let numbers = versions_of(files);
    let mut orphans: Vec<OrphanedMigration> = history
        .rows
        .iter()
        .filter(|row| {
            !known.contains(&row.version)
                && !parse_version(&row.version).is_ok_and(|v| numbers.contains(&v))
        })
        .filter_map(|row| {
            let status = match row.state() {
                HistoryState::Applied => "applied",
                HistoryState::Failed => "failed",
                // Its effects are gone, so nothing is missing.
                HistoryState::RolledBack => return None,
            };
            Some(OrphanedMigration {
                version: row.version.clone(),
                name: row.name.clone(),
                status,
                applied_at: row.applied_at.clone(),
            })
        })
        .collect();
    orphans.sort_by_key(|orphan| parse_version(&orphan.version).unwrap_or(u64::MAX));
    orphans
}

fn versions_of(files: &[MigrationFile]) -> Vec<u64> {
    files
        .iter()
        .filter_map(|f| parse_version(&f.filename).ok())
        .collect()
}

/// What `apply_pending` would run, and what stands in its way. Never writes.
pub async fn plan(
    session_manager: &SessionManager,
    session: SessionId,
    workspace: &Path,
    selection: TargetSelection<'_>,
) -> Result<MigrationPlan, String> {
    let files = load_files(workspace)?;
    let (target, history) = inspect(session_manager, session, selection).await?;
    let (pending, problems) = build_plan(target.driver_id(), &files, &history);
    Ok(MigrationPlan {
        schema: target.effective_schema().map(str::to_string),
        pending,
        problems,
        orphans: orphans(&files, &history),
    })
}

fn build_plan(
    driver_id: &str,
    files: &[MigrationFile],
    history: &History,
) -> (Vec<PlannedMigration>, Vec<MigrationProblem>) {
    let mut problems = Vec::new();
    let mut problem = |reason, message, overridable| {
        problems.push(MigrationProblem {
            reason,
            message,
            overridable,
        })
    };
    let last_applied = history
        .rows
        .iter()
        .filter(|row| row.state() == HistoryState::Applied)
        .filter_map(|row| parse_version(&row.version).ok())
        .max();

    let entries = status_entries(files, history);
    let mut pending = Vec::new();
    for (file, entry) in files.iter().zip(entries) {
        let filename = &file.filename;
        if entry.malformed {
            problem(
                MigrationBlockReason::MalformedVersion,
                malformed_message(filename),
                false,
            );
            continue;
        }
        if entry.duplicate_version {
            problem(
                MigrationBlockReason::DuplicateVersion,
                duplicate_message(&entry.version),
                false,
            );
            continue;
        }
        if entry.status == "failed" {
            problem(
                MigrationBlockReason::PartiallyApplied,
                format!("`{filename}` failed part-way: inspect the schema before going further."),
                true,
            );
            continue;
        }
        if entry.status == "applied" {
            if entry.checksum_mismatch {
                problem(
                    MigrationBlockReason::ChecksumMismatch,
                    format!("`{filename}` changed after it was applied."),
                    false,
                );
            }
            continue;
        }

        let is_drifted = history
            .find(&entry.version)
            .is_some_and(|row| !checksum_matches(&row.checksum, &file.content));
        if is_drifted {
            problem(
                MigrationBlockReason::ChecksumMismatch,
                format!(
                    "`{filename}` changed since it was applied and rolled back. Apply it from \
                     the Migrations Manager to accept its new content."
                ),
                true,
            );
        }

        // Parsed above: a malformed version never reaches this point.
        let version = parse_version(filename).unwrap_or_default();
        let out_of_order = last_applied.is_some_and(|last| version < last);
        if out_of_order {
            problem(
                MigrationBlockReason::OutOfOrder,
                format!("`{filename}` is older than a version already applied."),
                true,
            );
        }
        let up = split_up_down(&file.content).0;
        let script = check_sections(&file.content).and_then(|()| read_script(driver_id, &up));
        let statements: Vec<String> = match script.map(|script| script.statements) {
            Ok(statements) => {
                if statements.is_empty() {
                    problem(
                        MigrationBlockReason::EmptyScript,
                        format!("`{filename}` has nothing to run in its up section."),
                        false,
                    );
                }
                statements.iter().map(|s| s.text.to_string()).collect()
            }
            Err(e) => {
                problem(
                    MigrationBlockReason::UnsplittableScript,
                    format!("Cannot run `{filename}` safely: {e}"),
                    false,
                );
                Vec::new()
            }
        };
        pending.push((
            version,
            PlannedMigration {
                version: entry.version,
                name: entry.name,
                filename: filename.clone(),
                out_of_order,
                statements,
            },
        ));
    }
    // The directory listing is lexicographic, so `10_x` precedes `9_x`.
    pending.sort_by_key(|(version, _)| *version);
    (pending.into_iter().map(|(_, p)| p).collect(), problems)
}

fn duplicate_message(version: &str) -> String {
    format!(
        "Version {version} is used by more than one migration file. Renumber them before applying."
    )
}

fn malformed_message(filename: &str) -> String {
    format!("`{filename}` must be named `<version>_<name>.sql`, e.g. 0001_create_users.sql.")
}

/// Applies or rolls back one migration file of `workspace`. `Err` means the
/// request itself could not be served; a refusal is a response.
pub async fn apply(
    services: &MigrationServices<'_>,
    session: SessionId,
    workspace: &Path,
    selection: TargetSelection<'_>,
    request: ApplyRequest<'_>,
) -> Result<ApplyMigrationResponse, String> {
    let filename = request.filename;
    let content = read_migration_file(workspace, filename)?;
    let siblings = list_migration_filenames(workspace)?;
    let summary = summarize(filename);

    // The version prefix is the history table's primary key. A duplicate means
    // two files share one row; a malformed name means the version, and so the
    // ordering, is meaningless. Refuse before touching the database.
    let issues = lint_migrations(&siblings);
    if issues.iter().any(|i| i.affects_duplicate(filename)) {
        return Ok(blocked(
            MigrationBlockReason::DuplicateVersion,
            duplicate_message(&summary.version),
            false,
        ));
    }
    if issues.iter().any(|i| i.affects_malformed(filename)) {
        return Ok(blocked(
            MigrationBlockReason::MalformedVersion,
            malformed_message(filename),
            false,
        ));
    }

    if let Err(message) = check_sections(&content) {
        return Ok(blocked(
            MigrationBlockReason::UnsplittableScript,
            message,
            false,
        ));
    }
    let (up, down) = split_up_down(&content);
    let (script, section) = match request.direction {
        MigrationDirection::Up => (up, "up"),
        MigrationDirection::Down => (down, "down"),
    };
    if script.trim().is_empty() {
        return Ok(blocked(
            MigrationBlockReason::EmptyScript,
            format!("Migration has no {section} script"),
            false,
        ));
    }

    let driver = session_driver(services.session_manager, session).await?;
    if !schema_migration_driver_supported(driver.driver_id()) {
        return Ok(blocked(
            MigrationBlockReason::UnsupportedDriver,
            unsupported(driver.driver_id()),
            false,
        ));
    }

    // Session-level gate: read-only, driver capabilities, and the driver handle.
    // Its context is deliberately discarded: it hardcodes `sql_analysis: None`,
    // so it can't classify individual statements. `run_migration` builds its own.
    let session_id = session.0.to_string();
    let preflight = match crate::mutation::preflight(
        services.session_manager,
        services.interceptor,
        session,
        &session_id,
        &script,
        selection.database.unwrap_or_default(),
        request.acknowledged,
    )
    .await
    {
        Ok(preflight) => preflight,
        Err(message) => return Ok(fail(message)),
    };
    let target = match resolve_target(preflight.driver, session, selection).await {
        Ok(target) => target,
        Err(message) => return Ok(fail(message)),
    };

    let applied_by = services
        .session_manager
        .connection_key(session)
        .await
        .unwrap_or_else(|| "unknown".to_string());
    let claim_key = format!(
        "{applied_by}\n{}\n{}",
        target.database,
        target.schema.as_deref().unwrap_or_default()
    );
    let Some(_claim) = ApplyClaim::try_acquire(claim_key) else {
        return Ok(blocked(
            MigrationBlockReason::ConcurrentApply,
            "Another migration is running on this database.".to_string(),
            false,
        ));
    };

    let versions: Vec<u64> = siblings
        .iter()
        .filter_map(|f| parse_version(f).ok())
        .collect();
    Ok(run_migration(MigrationRun {
        target,
        interceptor: services.interceptor,
        policy: services.policy,
        session_id: &session_id,
        source: services.source,
        applied_by: &applied_by,
        environment: map_environment(&preflight.environment),
        version: &summary.version,
        name: &summary.name,
        file_content: &content,
        script: &script,
        versions: &versions,
        direction: request.direction,
        acknowledged: request.acknowledged,
        overrides: request.overrides,
    })
    .await)
}

/// Applies every pending migration in version order, up to `last_version` when
/// given, and stops at the first refusal or failure. Each one is recorded on
/// its own: what ran before the stop stays applied.
pub async fn apply_pending(
    services: &MigrationServices<'_>,
    session: SessionId,
    workspace: &Path,
    selection: TargetSelection<'_>,
    last_version: Option<u64>,
    acknowledged: bool,
    allow_out_of_order: bool,
) -> Result<ApplyPendingReport, String> {
    let plan = plan(services.session_manager, session, workspace, selection).await?;
    let mut report = ApplyPendingReport {
        success: true,
        applied: Vec::new(),
        stopped_on: None,
        failure: None,
    };
    // Refuse up front: starting would leave a run half done for a known reason.
    if let Some(problem) = plan
        .problems
        .into_iter()
        .find(|problem| problem.reason != MigrationBlockReason::OutOfOrder || !allow_out_of_order)
    {
        report.success = false;
        report.failure = Some(blocked(
            problem.reason,
            problem.message,
            problem.overridable,
        ));
        return Ok(report);
    }

    for migration in plan.pending {
        let beyond = |last| parse_version(&migration.filename).is_ok_and(|v| v > last);
        if last_version.is_some_and(beyond) {
            break;
        }
        let response = apply(
            services,
            session,
            workspace,
            selection,
            ApplyRequest {
                filename: &migration.filename,
                direction: MigrationDirection::Up,
                acknowledged,
                overrides: MigrationOverrides {
                    force: false,
                    allow_out_of_order,
                },
            },
        )
        .await?;
        if !response.success {
            report.success = false;
            report.stopped_on = Some(migration.filename);
            report.failure = Some(response);
            break;
        }
        report.applied.push(AppliedMigration {
            version: migration.version,
            filename: migration.filename,
            execution_ms: response.execution_ms,
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::super::history::{HistoryRow, checksum_v2};
    use super::*;

    fn file(filename: &str, up: &str) -> MigrationFile {
        MigrationFile {
            filename: filename.to_string(),
            content: format!("-- migrate:up\n{up}\n"),
        }
    }

    fn applied(version: &str, checksum: String) -> HistoryRow {
        HistoryRow {
            version: version.to_string(),
            name: "recorded".to_string(),
            checksum,
            applied_at: Some("2026-01-01T00:00:00Z".to_string()),
            rolled_back_at: None,
            failed_at: None,
        }
    }

    #[test]
    fn a_plan_lists_pending_files_in_numeric_order() {
        let files = [
            file("10_b.sql", "CREATE TABLE b (id int);\nDROP TABLE old;"),
            file("9_a.sql", "CREATE TABLE a (id int);"),
        ];
        let (pending, problems) = build_plan("postgres", &files, &History::default());
        let versions: Vec<_> = pending.iter().map(|p| p.version.as_str()).collect();
        assert_eq!(versions, ["9", "10"]);
        assert_eq!(pending[1].statements.len(), 2);
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn a_plan_reports_what_would_stop_the_run() {
        let kept = file("1_kept.sql", "CREATE TABLE kept (id int);");
        let kept_checksum = checksum_v2(&kept.content);
        let files = [
            kept,
            file("2_late.sql", "CREATE TABLE late (id int);"),
            file("3_edited.sql", "CREATE TABLE edited (id int);"),
            file("4_twin.sql", "SELECT 1;"),
            file("04_twin.sql", "SELECT 1;"),
            file("5_dead.sql", "SELECT 1;"),
            file("6_reworked.sql", "SELECT 1;"),
            file("7_empty.sql", "-- nothing yet"),
            file("oops.sql", "SELECT 1;"),
        ];
        let history = History {
            rows: vec![
                applied("0001", kept_checksum),
                applied("3", "v2:other".to_string()),
                HistoryRow {
                    failed_at: Some("2026-01-02T00:00:00Z".to_string()),
                    ..applied("5", String::new())
                },
                HistoryRow {
                    rolled_back_at: Some("2026-01-02T00:00:00Z".to_string()),
                    ..applied("6", "v2:other".to_string())
                },
            ],
        };
        let (pending, problems) = build_plan("postgres", &files, &history);
        let versions: Vec<_> = pending.iter().map(|p| p.version.as_str()).collect();
        assert_eq!(versions, ["2", "6", "7"]);
        assert!(pending[0].out_of_order);
        let mut reasons: Vec<_> = problems.iter().map(|p| format!("{:?}", p.reason)).collect();
        reasons.sort();
        assert_eq!(
            reasons,
            [
                "ChecksumMismatch",
                "ChecksumMismatch",
                "DuplicateVersion",
                "DuplicateVersion",
                "EmptyScript",
                "MalformedVersion",
                "OutOfOrder",
                "PartiallyApplied",
            ]
        );
    }

    #[test]
    fn orphans_are_the_rows_still_in_effect_without_a_file() {
        let files = [file("1_kept.sql", "SELECT 1;")];
        let history = History {
            rows: vec![
                applied("12", String::new()),
                applied("0001", String::new()),
                applied("3", String::new()),
                HistoryRow {
                    rolled_back_at: Some("2026-01-02T00:00:00Z".to_string()),
                    ..applied("4", String::new())
                },
            ],
        };
        let versions: Vec<_> = orphans(&files, &history)
            .into_iter()
            .map(|orphan| orphan.version)
            .collect();
        assert_eq!(versions, ["3", "12"]);
    }
}
