// SPDX-License-Identifier: Apache-2.0

//! Applies or rolls back one migration. Pure orchestration over `DataEngine` +
//! `InterceptorPipeline`: no filesystem, no shared state, no surface.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use qore_core::{EngineError, EngineResult, QueryResult, Value};
use serde::{Deserialize, Serialize};

use super::drivers::{
    RunLock, has_search_path, is_lock_contention, is_mysql_family, run_lock,
    schema_migration_driver_supported,
};
use super::files::parse_version;
use super::history::{
    History, HistoryRow, HistoryState, MigrationTarget, checksum_matches, checksum_v2,
    prepare_history, read_history, sql_str,
};
use super::script::{Script, read_script};
use super::sqlite;
use crate::interceptor::{
    Environment, InterceptorPipeline, QueryContext, QueryExecutionResult, QueryOperationType,
    QuerySource, SafetyAction,
};
use crate::policy::SafetyPolicy;

/// Why a migration was refused before running. Machine-readable so the UI can
/// translate it rather than pattern-match an English string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationBlockReason {
    AlreadyApplied,
    NotApplied,
    AlreadyRolledBack,
    ChecksumMismatch,
    ConcurrentApply,
    DuplicateVersion,
    MalformedVersion,
    UnsplittableScript,
    EmptyScript,
    SafetyBlocked,
    UnsupportedDriver,
    /// A run died part-way and the driver could not undo it.
    PartiallyApplied,
    /// Another version should have run, or been rolled back, first.
    OutOfOrder,
}

#[derive(Debug, Serialize)]
pub struct ApplyMigrationResponse {
    pub success: bool,
    pub execution_ms: u64,
    pub error: Option<String>,
    /// Index of the statement that failed, when the failure was in the script.
    pub failed_statement: Option<usize>,
    pub blocked_reason: Option<MigrationBlockReason>,
    /// True when an override gets past this refusal: `allow_out_of_order` for
    /// `out_of_order`, `force` for the others.
    pub overridable: bool,
}

pub(crate) fn fail(msg: String) -> ApplyMigrationResponse {
    ApplyMigrationResponse {
        success: false,
        execution_ms: 0,
        error: Some(msg),
        failed_statement: None,
        blocked_reason: None,
        overridable: false,
    }
}

pub(crate) fn blocked(
    reason: MigrationBlockReason,
    msg: String,
    overridable: bool,
) -> ApplyMigrationResponse {
    ApplyMigrationResponse {
        blocked_reason: Some(reason),
        overridable,
        ..fail(msg)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationDirection {
    Up,
    Down,
}

/// Refusals the user reviewed and accepted. Separate flags: agreeing to run out
/// of order must not also accept a drifted file or a half-migrated schema.
#[derive(Debug, Clone, Copy, Default)]
pub struct MigrationOverrides {
    pub force: bool,
    pub allow_out_of_order: bool,
}

/// MySQL has more implicit-commit statements than the generic operation enum can
/// express (`RENAME TABLE`, `LOCK TABLES`, account-management statements, ...).
/// Use a positive list instead: only statements known to remain inside an
/// InnoDB transaction may opt into the transactional path. Unknown SQL is
/// deliberately conservative so a rollback can never pretend to undo a commit.
fn mysql_statement_is_transaction_safe(op: QueryOperationType, sql: &str) -> bool {
    if matches!(
        op,
        QueryOperationType::Select
            | QueryOperationType::Insert
            | QueryOperationType::Update
            | QueryOperationType::Delete
    ) {
        return true;
    }

    sql.trim_start()
        .split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("REPLACE"))
}

pub(crate) struct GuardRefusal {
    pub reason: MigrationBlockReason,
    pub message: String,
    pub overridable: bool,
}

/// Decides whether an apply/rollback may start. Pure: no I/O, so the truth table
/// is testable on its own.
pub(crate) fn check_guard(
    is_up: bool,
    row: Option<&HistoryRow>,
    checksum_ok: bool,
    force: bool,
) -> Result<(), GuardRefusal> {
    let drift = |overridable: bool| GuardRefusal {
        reason: MigrationBlockReason::ChecksumMismatch,
        message: if overridable {
            "This migration file changed since it was applied. Applying it now may not match \
             what ran before — re-run with force to proceed anyway."
                .to_string()
        } else {
            "This migration file changed after it was applied. Fix the schema with a new \
             migration rather than re-running an edited one."
                .to_string()
        },
        overridable,
    };

    let Some(row) = row else {
        return if is_up {
            Ok(())
        } else {
            Err(GuardRefusal {
                reason: MigrationBlockReason::NotApplied,
                message: "This migration was never applied, so there is nothing to roll back."
                    .to_string(),
                overridable: false,
            })
        };
    };

    match (row.state(), is_up) {
        // A run died part-way on a driver that could not roll it back, so the
        // schema is in an unknown state. Neither direction is safe until a human
        // has looked; forcing declares the database cleaned up by hand.
        (HistoryState::Failed, _) if !force => Err(GuardRefusal {
            reason: MigrationBlockReason::PartiallyApplied,
            message: "A previous run of this migration failed part-way and could not be rolled \
                      back, so the schema state is unknown. Inspect the database, fix it by \
                      hand, then force to proceed."
                .to_string(),
            overridable: true,
        }),
        (HistoryState::Failed, _) => Ok(()),

        (HistoryState::Applied, true) if checksum_ok => Err(GuardRefusal {
            reason: MigrationBlockReason::AlreadyApplied,
            message: "This migration is already applied.".to_string(),
            overridable: false,
        }),
        // Forcing would re-run an edited `up` over a schema it no longer
        // describes. A new migration is the only safe repair.
        (HistoryState::Applied, true) => Err(drift(false)),

        (HistoryState::Applied, false) if checksum_ok || force => Ok(()),
        // The `down` on disk may not undo what the `up` actually did.
        (HistoryState::Applied, false) => Err(drift(true)),

        // Rolled back: re-applying is legitimate.
        (HistoryState::RolledBack, true) if checksum_ok || force => Ok(()),
        (HistoryState::RolledBack, true) => Err(drift(true)),
        (HistoryState::RolledBack, false) => Err(GuardRefusal {
            reason: MigrationBlockReason::AlreadyRolledBack,
            message: "This migration is already rolled back.".to_string(),
            overridable: false,
        }),
    }
}

/// Versions listed in a refusal before it gets truncated.
const MAX_LISTED_VERSIONS: usize = 5;

/// Refuses a run that would leave a hole in the version order. Overridable: a
/// merged branch legitimately brings an older version after a newer one.
/// `versions` are those of every migration file, this one included.
pub(crate) fn check_order(
    direction: MigrationDirection,
    version: u64,
    versions: &[u64],
    history: &History,
) -> Result<(), GuardRefusal> {
    let applied: HashSet<u64> = history
        .rows
        .iter()
        .filter(|row| row.state() == HistoryState::Applied)
        .filter_map(|row| parse_version(&row.version).ok())
        .collect();
    let refuse = |mut conflicting: Vec<u64>, what: &str| {
        if conflicting.is_empty() {
            return Ok(());
        }
        conflicting.sort_unstable();
        conflicting.dedup();
        let hidden = conflicting.len().saturating_sub(MAX_LISTED_VERSIONS);
        let mut list = conflicting
            .iter()
            .take(MAX_LISTED_VERSIONS)
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        if hidden > 0 {
            list.push_str(&format!(" and {hidden} more"));
        }
        Err(GuardRefusal {
            reason: MigrationBlockReason::OutOfOrder,
            message: format!("Version {version} is out of order: {what} ({list})."),
            overridable: true,
        })
    };

    let later = applied.iter().copied().filter(|v| *v > version).collect();
    match direction {
        MigrationDirection::Down => refuse(later, "later versions are still applied"),
        MigrationDirection::Up => {
            let missing = versions
                .iter()
                .copied()
                .filter(|v| *v < version && !applied.contains(v))
                .collect();
            refuse(missing, "earlier versions are not applied")?;
            refuse(later, "later versions are already applied")
        }
    }
}

/// Serialises concurrent runs on one target inside this process. A double-click
/// dispatches two commands onto the async runtime; engines without a usable
/// lock would let both clear the guard before either writes its history row.
fn apply_locks() -> &'static Mutex<HashSet<String>> {
    static LOCKS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// RAII claim, released on drop so no early return can leak the key.
pub(crate) struct ApplyClaim {
    key: String,
}

impl ApplyClaim {
    pub(crate) fn try_acquire(key: String) -> Option<Self> {
        let mut locks = apply_locks().lock().ok()?;
        // Build the claim only once it is ours: dropping a refused one would lock
        // the set again on this thread, then free a key someone else holds.
        if !locks.insert(key.clone()) {
            return None;
        }
        Some(Self { key })
    }
}

impl Drop for ApplyClaim {
    fn drop(&mut self) {
        if let Ok(mut locks) = apply_locks().lock() {
            locks.remove(&self.key);
        }
    }
}

/// Everything the runner needs, resolved by the caller. Plain values so tests
/// can drive it with a mock driver.
pub(crate) struct MigrationRun<'a> {
    pub target: MigrationTarget,
    pub interceptor: &'a InterceptorPipeline,
    pub policy: &'a SafetyPolicy,
    pub session_id: &'a str,
    pub source: QuerySource,
    /// Connection identity, not the ephemeral session UUID.
    pub applied_by: &'a str,
    pub environment: Environment,
    pub version: &'a str,
    pub name: &'a str,
    /// Raw file body: the runner derives both checksums from it.
    pub file_content: &'a str,
    /// The already-selected section (`up` or `down`).
    pub script: &'a str,
    /// Versions of every migration file, for the ordering guard.
    pub versions: &'a [u64],
    pub direction: MigrationDirection,
    pub acknowledged: bool,
    pub overrides: MigrationOverrides,
}

fn exec_result(
    success: bool,
    error: Option<String>,
    ms: f64,
    rows: Option<i64>,
) -> QueryExecutionResult {
    QueryExecutionResult {
        success,
        error,
        execution_time_ms: ms,
        row_count: rows,
    }
}

/// The connection a run is pinned to. Everything from the lock to the last
/// history write goes through it.
struct OpenRun<'a> {
    target: &'a MigrationTarget,
    /// The driver keeps one connection for the whole run.
    pinned: bool,
    /// Rolling back undoes everything the script did.
    transactional: bool,
    named_lock: Option<String>,
    /// The connection keeps the `search_path` it is given until the run ends.
    owns_search_path: bool,
}

impl<'a> OpenRun<'a> {
    async fn open(
        target: &'a MigrationTarget,
        transactional: bool,
        without_foreign_keys: bool,
        lock: RunLock,
    ) -> Result<OpenRun<'a>, ApplyMigrationResponse> {
        let supports_tx = target
            .driver
            .supports_transactions_for_session(target.session)
            .await;
        // A named lock belongs to a connection, so a script MySQL commits on its
        // own still needs one held for it.
        let pinned = supports_tx && (transactional || matches!(lock, RunLock::MySqlNamed(_)));
        let mut run = OpenRun {
            target,
            pinned,
            transactional: supports_tx && transactional,
            named_lock: None,
            owns_search_path: pinned && has_search_path(target.driver_id()),
        };
        if !pinned {
            return Ok(run);
        }

        let begun = if without_foreign_keys {
            let driver = &target.driver;
            driver.begin_without_foreign_keys(target.session).await
        } else {
            target.driver.begin_transaction(target.session).await
        };
        if let Err(e) = begun {
            return Err(fail(format!(
                "Failed to begin transaction: {}",
                e.sanitized_message()
            )));
        }
        let busy = || {
            blocked(
                MigrationBlockReason::ConcurrentApply,
                "Another migration is running on this database.".to_string(),
                false,
            )
        };
        let failed = |message: String| fail(format!("Failed to lock migration history: {message}"));

        // A pooled connection keeps the path of whatever ran on it before.
        if run.owns_search_path
            && target.schema.is_none()
            && let Err(e) = target.execute("SET LOCAL search_path TO DEFAULT").await
        {
            run.abandon().await;
            return Err(fail(format!(
                "Failed to reset the search path: {}",
                e.sanitized_message()
            )));
        }

        let refusal = match lock {
            RunLock::None => return Ok(run),
            RunLock::Transaction(sql) => match target.execute(&sql).await {
                Ok(_) => return Ok(run),
                Err(e) if is_lock_contention(&e.to_string()) => busy(),
                Err(e) => failed(e.sanitized_message()),
            },
            RunLock::MySqlNamed(name) => {
                let sql = format!("SELECT GET_LOCK({}, 0)", sql_str(&name));
                match target.execute(&sql).await {
                    Ok(result) => match result.rows.first().and_then(|row| row.values.first()) {
                        Some(Value::Int(1)) => {
                            run.named_lock = Some(name);
                            return Ok(run);
                        }
                        Some(Value::Int(0)) => busy(),
                        _ => failed("GET_LOCK gave no answer".to_string()),
                    },
                    Err(e) => failed(e.sanitized_message()),
                }
            }
        };
        run.abandon().await;
        Err(refusal)
    }

    /// Runs a statement of the script. The history statements before it have
    /// already moved the connection to the chosen schema; saying so again would
    /// undo a `SET search_path` made by the script itself.
    async fn execute_script(&self, sql: &str) -> EngineResult<QueryResult> {
        if !self.owns_search_path {
            return self.target.execute(sql).await;
        }
        let target = MigrationTarget {
            schema: None,
            ..self.target.clone()
        };
        target.execute(sql).await
    }

    /// Undoes what can be undone and lets the next run start.
    async fn abandon(&self) {
        if !self.pinned {
            return;
        }
        // The driver hands the connection back to the pool as it rolls back, so
        // a named lock has to go first, once nothing is left uncommitted.
        if self.named_lock.is_some() {
            let _ = self.target.execute("ROLLBACK").await;
            self.release_named_lock().await;
        }
        let _ = self.target.driver.rollback(self.target.session).await;
    }

    async fn finish(&self) -> Result<(), String> {
        if !self.pinned {
            return Ok(());
        }
        if self.named_lock.is_some() {
            let committed = self.target.execute("COMMIT").await;
            if let Err(e) = committed {
                self.abandon().await;
                return Err(e.sanitized_message());
            }
            self.release_named_lock().await;
        }
        // Outlives the commit when the script did not say `LOCAL`, and would
        // follow the connection into the pool.
        if self.owns_search_path
            && let Err(e) = self.target.execute("SET search_path TO DEFAULT").await
        {
            self.abandon().await;
            return Err(e.sanitized_message());
        }
        self.target
            .driver
            .commit(self.target.session)
            .await
            .map_err(|e| e.sanitized_message())
    }

    async fn release_named_lock(&self) {
        let Some(name) = &self.named_lock else {
            return;
        };
        let sql = format!("SELECT RELEASE_LOCK({})", sql_str(name));
        if let Err(e) = self.target.execute(&sql).await {
            tracing::warn!(
                "failed to release the migration lock: {}",
                e.sanitized_message()
            );
        }
    }
}

/// Applies or rolls back a migration.
///
/// Never returns `Err`: every refusal is a `success: false` response carrying a
/// `blocked_reason`, which is the shape the frontend already consumes.
pub(crate) async fn run_migration(run: MigrationRun<'_>) -> ApplyMigrationResponse {
    let target = &run.target;
    let driver_id = target.driver_id();
    let is_production = matches!(run.environment, Environment::Production);

    // Defense in depth for internal callers: never let an unsupported engine
    // reach dialect selection or migration history, even if command preflight
    // is bypassed in a future code path.
    if !schema_migration_driver_supported(driver_id) {
        return blocked(
            MigrationBlockReason::UnsupportedDriver,
            format!("Driver '{driver_id}' is not supported by the Migrations Manager"),
            false,
        );
    }

    if is_mysql_family(driver_id) && target.namespace().is_none() {
        return fail(
            "Select a target database before applying or rolling back a MySQL migration."
                .to_string(),
        );
    }

    let Script {
        statements,
        without_foreign_keys,
    } = match read_script(driver_id, run.script) {
        Ok(script) => script,
        Err(e) => {
            return blocked(
                MigrationBlockReason::UnsplittableScript,
                format!("Cannot run this migration safely: {e}"),
                false,
            );
        }
    };
    if statements.is_empty() {
        return blocked(
            MigrationBlockReason::EmptyScript,
            "Migration script has no statements".to_string(),
            false,
        );
    }

    // Phase A: classify and vet EVERY statement before executing any of them.
    // A migration half-applied because statement 7 was blocked is worse than one
    // that never started. `analyze_sql` is LRU-cached and `pre_execute` is a
    // local rule match, so the extra pass costs nothing.
    let mut planned: Vec<(usize, &str, QueryContext, Option<String>)> = Vec::new();
    for stmt in &statements {
        let analysis = match qore_sql::safety::analyze_sql(driver_id, stmt.text) {
            Ok(a) => Some(a),
            Err(e) => {
                if is_production && (run.policy.prod_block_dangerous_sql || !run.acknowledged) {
                    return blocked(
                        MigrationBlockReason::SafetyBlocked,
                        format!(
                            "Statement {}: SQL could not be parsed for safety analysis ({e})",
                            stmt.index
                        ),
                        false,
                    );
                }
                None
            }
        };

        let ctx = run.interceptor.build_context_with_source(
            run.session_id,
            stmt.text,
            driver_id,
            run.environment,
            // Read-only sessions were already refused by the caller's preflight.
            false,
            run.acknowledged,
            Some(&target.database),
            analysis.as_ref(),
            false,
            run.source,
        );

        if is_production && analysis.is_some_and(|a| a.is_dangerous) {
            let refusal = if run.policy.prod_block_dangerous_sql {
                Some("blocked by production policy")
            } else if run.policy.prod_require_confirmation && !run.acknowledged {
                Some("requires confirmation")
            } else {
                None
            };
            if let Some(refusal) = refusal {
                run.interceptor.post_execute(
                    &ctx,
                    &exec_result(false, Some(refusal.to_string()), 0.0, None),
                    true,
                    None,
                );
                return blocked(
                    MigrationBlockReason::SafetyBlocked,
                    format!("Statement {}: dangerous statement {refusal}", stmt.index),
                    false,
                );
            }
        }

        let safety = run.interceptor.pre_execute(&ctx);
        if !safety.allowed {
            run.interceptor.post_execute(
                &ctx,
                &exec_result(false, safety.message.clone(), 0.0, None),
                true,
                safety.triggered_rule.as_deref(),
            );
            return ApplyMigrationResponse {
                // The UI's contract is 0-based.
                failed_statement: Some(stmt.index - 1),
                ..blocked(
                    MigrationBlockReason::SafetyBlocked,
                    format!(
                        "Statement {} blocked: {}",
                        stmt.index,
                        safety.message.unwrap_or_default()
                    ),
                    false,
                )
            };
        }
        let warn = if matches!(safety.action, SafetyAction::Warn) {
            safety.triggered_rule.clone()
        } else {
            None
        };
        planned.push((stmt.index, stmt.text, ctx, warn));
    }

    // History preparation stays outside the migration transaction so it
    // persists on rollback. It also upgrades tables created before `failed_at`
    // existed, before any guard attempts to read that column.
    if let Err(msg) = prepare_history(target).await {
        return fail(msg);
    }

    // MySQL reports transaction support, but many statements commit implicitly.
    // Only an all-safe DML/read script may use its transactional path; unknown
    // operations are treated conservatively because the generic enum does not
    // cover statements such as `RENAME TABLE` or `LOCK TABLES`.
    let transactional = !is_mysql_family(driver_id)
        || planned
            .iter()
            .all(|(_, sql, ctx, _)| mysql_statement_is_transaction_safe(ctx.operation_type, sql));
    let lock = run_lock(driver_id, &target.history_table(), &target.database);
    let open = match OpenRun::open(target, transactional, without_foreign_keys, lock).await {
        Ok(open) => open,
        Err(refusal) => return refusal,
    };

    // Read under the lock: a history read earlier could already be outdated.
    let recorded = match vet(&run).await {
        Ok(recorded) => recorded,
        Err(refusal) => {
            open.abandon().await;
            return refusal;
        }
    };

    // Claim before running the script: whoever writes the history row owns the
    // migration, even on engines that offer no lock.
    let now = chrono::Utc::now().to_rfc3339();
    if let Err(refusal) = claim(&run, recorded.as_ref(), &now).await {
        open.abandon().await;
        return refusal;
    }
    let history_version = match (run.direction, &recorded) {
        (MigrationDirection::Down, Some(row)) => row.version.as_str(),
        _ => run.version,
    };

    let broken_before = match without_foreign_keys {
        // SQLite refuses to check a schema where a reference has no unique key.
        true => sqlite::broken_references(target).await.ok(),
        false => None,
    };
    let started = std::time::Instant::now();
    for (index, sql, ctx, warn) in &planned {
        let t0 = std::time::Instant::now();
        let refusal = match driver_id == "sqlite" && !without_foreign_keys {
            true => sqlite::refuse_cascading_drop(target, sql).await,
            false => Ok(None),
        };
        let res = match refusal {
            Ok(None) => open.execute_script(sql).await,
            Ok(Some(message)) => Err(EngineError::execution_error(message)),
            Err(error) => Err(error),
        };
        let ms = t0.elapsed().as_micros() as f64 / 1000.0;
        let error = match res {
            Ok(r) => {
                run.interceptor.post_execute(
                    ctx,
                    &exec_result(true, None, ms, r.affected_rows.map(|n| n as i64)),
                    false,
                    warn.as_deref(),
                );
                continue;
            }
            Err(e) => e.sanitized_message(),
        };
        run.interceptor.post_execute(
            ctx,
            &exec_result(false, Some(error.clone()), ms, None),
            false,
            warn.as_deref(),
        );
        let message = if open.transactional {
            // The claim and every statement so far go away together.
            open.abandon().await;
            error
        } else {
            // Nothing can undo what already ran. Deleting the claim would report
            // "pending" over a half-migrated schema, so record the failure
            // instead and let a human resolve it.
            let failed_at = chrono::Utc::now().to_rfc3339();
            let marked = match mark_failed(target, history_version, &failed_at).await {
                Ok(()) => open.finish().await,
                // The connection may be what failed. Unmarked, the claim that an
                // implicit commit made permanent would read as applied.
                Err(_) => {
                    open.abandon().await;
                    mark_failed(target, history_version, &failed_at).await
                }
            };
            match marked {
                Ok(()) => format!(
                    "{error}\n\nThis driver may commit statements implicitly, so the statements \
                     that already ran could not be undone. The migration is marked as \
                     failed: check the schema before retrying."
                ),
                Err(marker) => format!(
                    "{error}\n\nThis driver may commit statements implicitly, so the statements \
                     that already ran could not be undone. QoreDB also could not mark the \
                     migration as failed ({marker}); the history state is uncertain and \
                     must be inspected manually."
                ),
            }
        };
        return ApplyMigrationResponse {
            execution_ms: started.elapsed().as_millis() as u64,
            failed_statement: Some(index - 1),
            ..fail(message)
        };
    }

    // Measured once, then used for both the history row and the response so the
    // two can never disagree.
    let elapsed_ms = started.elapsed().as_millis() as u64;

    if without_foreign_keys {
        let refusal = match (broken_before, sqlite::broken_references(target).await) {
            (None, _) => None,
            (Some(before), Ok(broken)) if broken <= before => None,
            (Some(before), Ok(broken)) => Some(format!(
                "{} row(s) would refer to a row that no longer exists. Nothing was changed.",
                broken - before
            )),
            (Some(_), Err(e)) => Some(e.sanitized_message()),
        };
        if let Some(message) = refusal {
            open.abandon().await;
            return fail(format!("Foreign key check failed: {message}"));
        }
    }

    let recorded = match run.direction {
        MigrationDirection::Up => format!("execution_ms = {elapsed_ms}"),
        MigrationDirection::Down => format!("rolled_back_at = {}", sql_str(&now)),
    };
    let sql = format!(
        "UPDATE {} SET {recorded} WHERE version = {}{}",
        target.history_table(),
        sql_str(history_version),
        match run.direction {
            MigrationDirection::Up => String::new(),
            MigrationDirection::Down => format!(" AND rolled_back_at = {}", sql_str(&now)),
        }
    );
    let failure = match target.execute(&sql).await {
        // What the script called rolled back, and the claim with it.
        Ok(result) if result.affected_rows == Some(0) => Some(
            "the script undid what the run had recorded, most likely with a ROLLBACK. Check \
             the schema before going further."
                .to_string(),
        ),
        Ok(_) => None,
        Err(e) => Some(e.sanitized_message()),
    };
    if let Some(message) = failure {
        open.abandon().await;
        return fail(format!("Failed to record migration history: {message}"));
    }

    if let Err(message) = open.finish().await {
        return fail(format!("Failed to commit: {message}"));
    }

    ApplyMigrationResponse {
        success: true,
        execution_ms: elapsed_ms,
        error: None,
        failed_statement: None,
        blocked_reason: None,
        overridable: false,
    }
}

/// Checks the recorded state and returns this migration's row, if any.
async fn vet(run: &MigrationRun<'_>) -> Result<Option<HistoryRow>, ApplyMigrationResponse> {
    let history = read_history(&run.target).await.map_err(fail)?;
    let row = history.find(run.version);
    let checksum_ok = row.is_none_or(|r| checksum_matches(&r.checksum, run.file_content));
    let refused =
        |refusal: GuardRefusal| blocked(refusal.reason, refusal.message, refusal.overridable);

    check_guard(
        run.direction == MigrationDirection::Up,
        row,
        checksum_ok,
        run.overrides.force,
    )
    .map_err(refused)?;

    // The caller refuses malformed names, which are the only ones without a number.
    if let (false, Ok(version)) = (run.overrides.allow_out_of_order, parse_version(run.version)) {
        check_order(run.direction, version, run.versions, &history).map_err(refused)?;
    }
    Ok(row.cloned())
}

/// Marks a run that could not be undone. The schema is neither migrated nor
/// untouched, and saying either would be a lie.
async fn mark_failed(target: &MigrationTarget, version: &str, now: &str) -> Result<(), String> {
    let sql = format!(
        "UPDATE {} SET failed_at = {} WHERE version = {}",
        target.history_table(),
        sql_str(now),
        sql_str(version)
    );
    let result = target
        .execute(&sql)
        .await
        .map_err(|e| e.sanitized_message())?;
    if result.affected_rows == Some(0) {
        return Err("the history claim no longer exists".to_string());
    }
    Ok(())
}

/// Writes the history row before the script runs. A lost race surfaces as a
/// primary-key conflict (up) or a zero-row update (down).
async fn claim(
    run: &MigrationRun<'_>,
    recorded: Option<&HistoryRow>,
    now: &str,
) -> Result<(), ApplyMigrationResponse> {
    let target = &run.target;
    let table = target.history_table();
    let record_failure = |e: qore_core::EngineError| {
        fail(format!(
            "Failed to record migration history: {}",
            e.sanitized_message()
        ))
    };
    // The row may have been written under another padding of the same number.
    let recorded_version = recorded.map_or(run.version, |row| row.version.as_str());

    if run.direction == MigrationDirection::Up {
        // Clear a row the guard already cleared us to reuse (rolled back, or
        // failed and force-retried) so the insert can claim it.
        let del = format!(
            "DELETE FROM {table} WHERE version = {} \
             AND (rolled_back_at IS NOT NULL OR failed_at IS NOT NULL)",
            sql_str(recorded_version)
        );
        target.execute(&del).await.map_err(record_failure)?;

        let ins = format!(
            "INSERT INTO {table} (version, name, checksum, applied_at, applied_by, execution_ms, rolled_back_at, failed_at) \
             VALUES ({}, {}, {}, {}, {}, 0, NULL, NULL)",
            sql_str(run.version),
            sql_str(run.name),
            sql_str(&checksum_v2(run.file_content)),
            sql_str(now),
            sql_str(run.applied_by),
        );
        if let Err(e) = target.execute(&ins).await {
            return Err(blocked(
                MigrationBlockReason::ConcurrentApply,
                format!(
                    "This migration could not be claimed, most likely because someone else is \
                     applying it: {}",
                    e.sanitized_message()
                ),
                false,
            ));
        }
        return Ok(());
    }

    // Matches an applied row, or a failed one the guard cleared us to retry.
    let upd = format!(
        "UPDATE {table} SET rolled_back_at = {}, failed_at = NULL WHERE version = {} \
         AND (rolled_back_at IS NULL OR failed_at IS NOT NULL)",
        sql_str(now),
        sql_str(recorded_version)
    );
    let result = target.execute(&upd).await.map_err(record_failure)?;
    if result.affected_rows == Some(0) {
        return Err(blocked(
            MigrationBlockReason::ConcurrentApply,
            "This migration was rolled back by someone else.".to_string(),
            false,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use qore_core::testing::{DriverCall, MockDriver, affected_result, empty_result};
    use qore_core::types::{ColumnInfo, QueryResult, Row, Value};
    use qore_core::{DataEngine, SessionId};

    use super::*;

    const FILE: &str =
        "-- migrate:up\nCREATE TABLE t (id int);\n\n-- migrate:down\nDROP TABLE t;\n";

    fn row(checksum: &str, rolled_back: Option<&str>) -> HistoryRow {
        HistoryRow {
            version: "0001".to_string(),
            name: "create_t".to_string(),
            checksum: checksum.to_string(),
            applied_at: Some("2026-01-01T00:00:00Z".to_string()),
            rolled_back_at: rolled_back.map(String::from),
            failed_at: None,
        }
    }

    fn failed_row(checksum: &str) -> HistoryRow {
        HistoryRow {
            failed_at: Some("2026-01-02T00:00:00Z".to_string()),
            ..row(checksum, None)
        }
    }

    fn text_col(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            masked: false,
        }
    }

    fn history_columns() -> Vec<ColumnInfo> {
        vec![
            text_col("version"),
            text_col("name"),
            text_col("checksum"),
            text_col("applied_at"),
            text_col("rolled_back_at"),
            text_col("failed_at"),
        ]
    }

    fn history_result(
        checksum: &str,
        rolled_back: Option<&str>,
        failed: Option<&str>,
    ) -> QueryResult {
        QueryResult {
            columns: history_columns(),
            rows: vec![Row {
                values: vec![
                    Value::Text("0001".into()),
                    Value::Text("create_t".into()),
                    Value::Text(checksum.into()),
                    Value::Text("2026-01-01T00:00:00Z".into()),
                    rolled_back.map_or(Value::Null, |s| Value::Text(s.into())),
                    failed.map_or(Value::Null, |s| Value::Text(s.into())),
                ],
            }],
            affected_rows: None,
            execution_time_ms: 0.0,
        }
    }

    fn empty_history() -> QueryResult {
        QueryResult {
            columns: history_columns(),
            rows: Vec::new(),
            affected_rows: None,
            execution_time_ms: 0.0,
        }
    }

    struct Harness {
        _dir: tempfile::TempDir,
        interceptor: InterceptorPipeline,
        policy: SafetyPolicy,
    }

    fn harness() -> Harness {
        let dir = tempfile::tempdir().expect("tempdir");
        let interceptor = InterceptorPipeline::new(dir.path().join("interceptor"));
        Harness {
            _dir: dir,
            interceptor,
            policy: SafetyPolicy {
                prod_require_confirmation: true,
                prod_block_dangerous_sql: false,
                max_query_duration_ms: None,
                max_result_rows: None,
                max_concurrent_queries: None,
                query_rate_limit_enabled: false,
            },
        }
    }

    fn run<'a>(
        h: &'a Harness,
        driver: Arc<dyn DataEngine>,
        is_up: bool,
        script: &'a str,
        environment: Environment,
    ) -> MigrationRun<'a> {
        MigrationRun {
            target: MigrationTarget::new(driver, SessionId::new(), "app", None),
            interceptor: &h.interceptor,
            policy: &h.policy,
            session_id: "sess-1",
            source: QuerySource::User,
            applied_by: "conn-1",
            environment,
            version: "0001",
            name: "create_t",
            file_content: FILE,
            script,
            versions: &[1],
            direction: if is_up {
                MigrationDirection::Up
            } else {
                MigrationDirection::Down
            },
            acknowledged: false,
            overrides: MigrationOverrides::default(),
        }
    }

    /// MySQL runs hold a named lock, which has to be granted explicitly.
    fn mysql() -> Arc<MockDriver> {
        let driver = Arc::new(MockDriver::new("mysql").with_transactions(true));
        driver.add("GET_LOCK", int_result(1));
        driver
    }

    fn int_result(value: i64) -> QueryResult {
        QueryResult {
            rows: vec![Row {
                values: vec![Value::Int(value)],
            }],
            ..empty_result()
        }
    }

    fn position(log: &[DriverCall], needle: &str) -> usize {
        log.iter()
            .position(|c| matches!(c, DriverCall::Execute(q) if q.contains(needle)))
            .unwrap_or_else(|| panic!("`{needle}` never ran: {log:?}"))
    }

    fn executed(driver: &MockDriver) -> Vec<String> {
        driver
            .call_log()
            .into_iter()
            .filter_map(|c| match c {
                DriverCall::Execute(q) => Some(q),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn unsupported_driver_is_refused_before_any_database_call() {
        let h = harness();
        let driver = Arc::new(MockDriver::new("clickhouse"));
        let response = run_migration(run(
            &h,
            driver.clone(),
            true,
            "CREATE TABLE t (id Int64)",
            Environment::Development,
        ))
        .await;

        assert!(!response.success);
        assert_eq!(
            response.blocked_reason,
            Some(MigrationBlockReason::UnsupportedDriver)
        );
        assert!(driver.call_log().is_empty());
    }

    #[tokio::test]
    async fn down_on_unapplied_migration_never_executes_the_script() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            false,
            "DROP TABLE t;",
            Environment::Development,
        ))
        .await;

        assert!(!resp.success);
        assert_eq!(resp.blocked_reason, Some(MigrationBlockReason::NotApplied));
        // The whole point: the destructive script must never have run.
        assert!(
            !executed(&driver).iter().any(|q| q.contains("DROP TABLE t")),
            "rollback script ran despite the migration never being applied"
        );
    }

    #[tokio::test]
    async fn mysql_requires_a_target_database_before_touching_history() {
        let driver = mysql();
        driver.set_default(empty_result());
        let h = harness();
        let d = Arc::clone(&driver);
        let mut migration = run(
            &h,
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        );
        migration.target.database = String::new();

        let response = run_migration(migration).await;

        assert!(!response.success);
        assert!(
            response
                .error
                .is_some_and(|error| error.contains("target database"))
        );
        assert!(driver.calls().is_empty());
    }

    #[tokio::test]
    async fn up_already_applied_is_refused_without_running_the_script() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add(
            "SELECT version, name",
            history_result(&checksum_v2(FILE), None, None),
        );
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        ))
        .await;

        assert_eq!(
            resp.blocked_reason,
            Some(MigrationBlockReason::AlreadyApplied)
        );
        assert!(
            !executed(&driver)
                .iter()
                .any(|q| q.contains("CREATE TABLE t"))
        );
        assert_eq!(
            *driver.call_log().last().expect("last"),
            DriverCall::Rollback,
            "the lock must not outlive the refusal"
        );
    }

    #[tokio::test]
    async fn up_claims_history_before_running_statements() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        ))
        .await;
        assert!(resp.success, "{:?}", resp.error);
        assert!(driver.namespace_calls().iter().all(|namespace| {
            namespace
                .as_ref()
                .is_some_and(|namespace| namespace.database == "app")
        }));

        let log = driver.call_log();
        let pos = |needle: &str| {
            log.iter()
                .position(|c| matches!(c, DriverCall::Execute(q) if q.contains(needle)))
        };
        let begin = log
            .iter()
            .position(|c| *c == DriverCall::Begin)
            .expect("begin");
        let ddl = pos("CREATE TABLE IF NOT EXISTS qoredb_migrations").expect("history ddl");
        let insert = pos("INSERT INTO qoredb_migrations").expect("claim");
        let script = pos("CREATE TABLE t (id int)").expect("script");
        let commit = log
            .iter()
            .position(|c| *c == DriverCall::Commit)
            .expect("commit");

        // History DDL stays outside the transaction; the claim is inside it and
        // precedes the script, so a lost race can't run the script twice.
        assert!(ddl < begin, "history DDL must run before BEGIN");
        assert!(begin < insert, "claim must be inside the transaction");
        assert!(insert < script, "claim must precede the script");
        assert!(script < commit);
    }

    #[tokio::test]
    async fn failed_statement_rolls_back_and_reports_zero_based_index() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.add_err("CREATE TABLE b", "boom");
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE a (id int);\nCREATE TABLE b (id int);",
            Environment::Development,
        ))
        .await;

        assert!(!resp.success);
        assert_eq!(resp.failed_statement, Some(1));
        assert_eq!(
            *driver.call_log().last().expect("last"),
            DriverCall::Rollback
        );
    }

    #[tokio::test]
    async fn mysql_ddl_holds_a_named_lock_on_one_connection() {
        // DDL commits implicitly, so the lock cannot live in a transaction; it
        // needs the connection the driver pins, and must go before that
        // connection returns to the pool.
        let driver = mysql();
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let resp = run_migration(run(
            &harness(),
            driver.clone(),
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;

        assert!(resp.success, "{:?}", resp.error);
        let log = driver.call_log();
        let lock = position(&log, "GET_LOCK");
        assert_eq!(log[lock - 1], DriverCall::Begin);
        assert!(lock < position(&log, "SELECT version, name"));
        assert!(position(&log, "CREATE TABLE a") < position(&log, "COMMIT"));
        assert!(position(&log, "COMMIT") < position(&log, "RELEASE_LOCK"));
        assert_eq!(*log.last().expect("last"), DriverCall::Commit);
    }

    #[tokio::test]
    async fn a_held_mysql_lock_refuses_the_run() {
        let driver = Arc::new(MockDriver::new("mysql").with_transactions(true));
        driver.add("GET_LOCK", int_result(0));
        driver.set_default(empty_result());

        let resp = run_migration(run(
            &harness(),
            driver.clone(),
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;

        assert_eq!(
            resp.blocked_reason,
            Some(MigrationBlockReason::ConcurrentApply)
        );
        let ran = executed(&driver);
        assert!(!ran.iter().any(|q| q.contains("CREATE TABLE a")));
        assert!(!ran.iter().any(|q| q.contains("INSERT INTO")));
        // Not ours to release.
        assert!(!ran.iter().any(|q| q.contains("RELEASE_LOCK")));
        assert_eq!(
            *driver.call_log().last().expect("last"),
            DriverCall::Rollback
        );
    }

    #[tokio::test]
    async fn postgres_locks_the_history_before_reading_it() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());
        let resp = run_migration(run(
            &harness(),
            driver.clone(),
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;
        assert!(resp.success, "{:?}", resp.error);
        let log = driver.call_log();
        let lock = position(&log, "LOCK TABLE");
        assert!(log[..lock].contains(&DriverCall::Begin));
        assert!(lock < position(&log, "SELECT version, name"));

        let busy = Arc::new(MockDriver::new("postgres").with_transactions(true));
        busy.add_err("LOCK TABLE", "could not obtain lock on relation");
        busy.set_default(empty_result());
        let resp = run_migration(run(
            &harness(),
            busy.clone(),
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;
        assert_eq!(
            resp.blocked_reason,
            Some(MigrationBlockReason::ConcurrentApply)
        );
        assert!(!executed(&busy).iter().any(|q| q.contains("CREATE TABLE a")));
    }

    #[tokio::test]
    async fn a_lock_error_that_is_not_contention_fails_the_run() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add_err("LOCK TABLE", "permission denied");
        driver.set_default(empty_result());
        let resp = run_migration(run(
            &harness(),
            driver.clone(),
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;
        assert!(!resp.success);
        assert_eq!(resp.blocked_reason, None);
        assert!(
            !executed(&driver)
                .iter()
                .any(|q| q.contains("CREATE TABLE a"))
        );
    }

    #[tokio::test]
    async fn a_row_recorded_under_another_padding_is_reused() {
        // v0.1.42 stored the filename's own text. Rolling back `1_x.sql` must
        // update the `0001` row rather than claim it was never applied.
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add(
            "SELECT version, name",
            history_result(&checksum_v2(FILE), None, None),
        );
        driver.set_default(empty_result());
        let h = harness();
        let mut migration = run(
            &h,
            driver.clone(),
            false,
            "DROP TABLE t;",
            Environment::Development,
        );
        migration.version = "1";
        let resp = run_migration(migration).await;
        assert!(resp.success, "{:?}", resp.error);
        let update = executed(&driver)
            .into_iter()
            .find(|q| q.contains("SET rolled_back_at"))
            .expect("rollback recorded");
        assert!(update.contains("WHERE version = '0001'"), "{update}");
    }

    #[tokio::test]
    async fn a_chosen_schema_reaches_every_statement_and_the_history() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());
        let h = harness();
        let mut migration = run(
            &h,
            driver.clone(),
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        );
        migration.target.schema = Some("tenant".to_string());
        let resp = run_migration(migration).await;
        assert!(resp.success, "{:?}", resp.error);
        // The connection stays in the schema the claim moved it to.
        for (sql, namespace) in executed(&driver).iter().zip(driver.namespace_calls()) {
            let schema = namespace.and_then(|namespace| namespace.schema);
            let is_history = sql.contains("qoredb_migrations");
            if is_history || sql.starts_with("CREATE TABLE a") {
                assert_eq!(schema.as_deref(), is_history.then_some("tenant"), "{sql}");
            }
        }
        assert!(
            executed(&driver)
                .iter()
                .filter(|q| q.contains("qoredb_migrations"))
                .all(|q| q.contains("\"tenant\".qoredb_migrations"))
        );
    }

    #[tokio::test]
    async fn a_failure_the_connection_could_not_record_is_recorded_on_another() {
        let attempt = async |lost_at: Option<usize>| {
            let driver = mysql();
            driver.add("SELECT version, name", empty_history());
            driver.add_err("CREATE TABLE a (id int)", "server has gone away");
            driver.set_default(empty_result());
            if let Some(n) = lost_at {
                driver.fail_nth_execute(n, "server has gone away");
            }
            let resp = run_migration(run(
                &harness(),
                driver.clone(),
                true,
                "CREATE TABLE a (id int);",
                Environment::Development,
            ))
            .await;
            (executed(&driver), resp.error.expect("error"))
        };
        let is_marker = |sql: &String| sql.contains("SET failed_at");
        let (ran, _) = attempt(None).await;
        let marker = ran.iter().position(is_marker).expect("marker");

        let (ran, error) = attempt(Some(marker)).await;
        assert_eq!(ran.iter().filter(|sql| is_marker(sql)).count(), 2);
        assert!(error.contains("marked as failed"), "{error}");
    }

    #[tokio::test]
    async fn accepting_a_gap_does_not_accept_a_drifted_file() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add(
            "SELECT version, name",
            history_result("v2:other", Some("2026-01-02T00:00:00Z"), None),
        );
        driver.set_default(empty_result());
        let h = harness();
        let mut migration = run(
            &h,
            driver.clone(),
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        );
        migration.overrides.allow_out_of_order = true;
        let resp = run_migration(migration).await;
        assert_eq!(
            resp.blocked_reason,
            Some(MigrationBlockReason::ChecksumMismatch)
        );
    }

    fn history_of(rows: &[(&str, bool)]) -> History {
        History {
            rows: rows
                .iter()
                .map(|(version, applied)| HistoryRow {
                    version: version.to_string(),
                    ..row("c", (!applied).then_some("2026-01-02T00:00:00Z"))
                })
                .collect(),
        }
    }

    #[test]
    fn order_guard_refuses_gaps_and_late_versions() {
        use MigrationDirection::{Down, Up};
        let refused = |direction, version, rows: &[(&str, bool)]| {
            check_order(direction, version, &[1, 2, 3], &history_of(rows))
                .err()
                .map(|refusal| {
                    assert_eq!(refusal.reason, MigrationBlockReason::OutOfOrder);
                    assert!(refusal.overridable);
                    refusal.message
                })
        };

        assert_eq!(refused(Up, 1, &[]), None);
        assert_eq!(refused(Up, 2, &[("0001", true)]), None);
        assert!(refused(Up, 3, &[("0001", true)]).is_some_and(|m| m.contains("(2)")));
        // A rolled-back version is a gap too.
        assert!(refused(Up, 2, &[("0001", false)]).is_some());
        // Merged late: a newer version, even without a file, already ran.
        assert!(refused(Up, 2, &[("0001", true), ("9", true)]).is_some_and(|m| m.contains("(9)")));

        assert_eq!(refused(Down, 2, &[("1", true), ("2", true)]), None);
        assert!(refused(Down, 1, &[("1", true), ("2", true)]).is_some());
        assert_eq!(refused(Down, 1, &[("1", true), ("2", false)]), None);
    }

    #[test]
    fn a_claim_excludes_the_same_target_until_dropped() {
        let claim = ApplyClaim::try_acquire("conn\napp\n".to_string()).expect("first");
        assert!(ApplyClaim::try_acquire("conn\napp\n".to_string()).is_none());
        assert!(
            ApplyClaim::try_acquire("conn\napp\n".to_string()).is_none(),
            "a refused claim must not free the one in progress"
        );
        assert!(ApplyClaim::try_acquire("conn\nother\n".to_string()).is_some());
        drop(claim);
        assert!(ApplyClaim::try_acquire("conn\napp\n".to_string()).is_some());
    }

    #[tokio::test]
    async fn mysql_dml_only_migration_still_uses_a_transaction() {
        // DML rolls back fine on MySQL; only DDL forfeits the transaction.
        let driver = mysql();
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "INSERT INTO a VALUES (1);",
            Environment::Development,
        ))
        .await;

        assert!(resp.success, "{:?}", resp.error);
        driver.add_err("INSERT INTO a", "boom");
        let failed = run_migration(run(
            &harness(),
            driver.clone(),
            true,
            "INSERT INTO a VALUES (1);",
            Environment::Development,
        ))
        .await;
        assert!(!failed.success);
        assert!(
            !executed(&driver)
                .iter()
                .any(|q| q.contains("SET failed_at")),
            "a rolled-back run leaves nothing to inspect"
        );
        assert_eq!(
            *driver.call_log().last().expect("last"),
            DriverCall::Rollback
        );
    }

    #[tokio::test]
    async fn mysql_rename_then_failure_marks_partial_instead_of_rolling_back() {
        // `RENAME TABLE` is classified as Other by the generic first-keyword
        // mapper, but MySQL commits it implicitly. Unknown operations must stay
        // on the conservative non-transactional path.
        let driver = mysql();
        driver.add("SELECT version, name", empty_history());
        driver.add_err("INSERT INTO missing", "table does not exist");
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "RENAME TABLE users TO old_users; INSERT INTO missing VALUES (1);",
            Environment::Development,
        ))
        .await;

        assert!(!resp.success);
        assert!(!driver.call_log().contains(&DriverCall::Rollback));
        assert!(
            executed(&driver)
                .iter()
                .any(|q| q.contains("SET failed_at"))
        );
    }

    #[tokio::test]
    async fn failed_mysql_ddl_marks_the_migration_failed_not_pending() {
        let driver = mysql();
        driver.add("SELECT version, name", empty_history());
        driver.add_err("CREATE TABLE a (id int)", "boom");
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;

        assert!(!resp.success);
        let ran = executed(&driver);
        // The statements that already ran cannot be undone, so claiming the
        // migration is pending would be a lie about the schema.
        assert!(
            ran.iter().any(|q| q.contains("SET failed_at")),
            "expected a failure marker, got {ran:?}"
        );
        // The claim's own DELETE is conditional (it only clears a rolled-back or
        // previously-failed row). An unconditional one would erase the record and
        // report the half-migrated schema as pending.
        assert!(
            !ran.iter()
                .any(|q| q.starts_with("DELETE") && !q.contains("failed_at IS NOT NULL")),
            "the claim must not be erased after a failure: {ran:?}"
        );
        assert!(
            resp.error
                .expect("error")
                .contains("may commit statements implicitly")
        );
    }

    #[tokio::test]
    async fn failed_marker_error_is_reported_as_uncertain_history() {
        let driver = mysql();
        driver.add("SELECT version, name", empty_history());
        driver.add_err("CREATE TABLE a (id int)", "script failed");
        driver.add_err("SET failed_at", "history unavailable");
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;

        let error = resp.error.expect("error");
        assert!(error.contains("could not mark the migration as failed"));
        assert!(error.contains("history state is uncertain"));
    }

    #[tokio::test]
    async fn pre_failed_at_history_table_is_upgraded_before_guard_read() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add_err("SELECT failed_at", "column does not exist");
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE a (id int);",
            Environment::Development,
        ))
        .await;

        assert!(resp.success, "{:?}", resp.error);
        assert!(
            executed(&driver)
                .iter()
                .any(|q| q == "ALTER TABLE qoredb_migrations ADD COLUMN failed_at VARCHAR(64)")
        );
    }

    #[tokio::test]
    async fn a_failed_migration_is_refused_until_forced() {
        let driver = mysql();
        driver.add(
            "SELECT version, name",
            history_result(&checksum_v2(FILE), None, Some("2026-01-02T00:00:00Z")),
        );
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        ))
        .await;

        assert_eq!(
            resp.blocked_reason,
            Some(MigrationBlockReason::PartiallyApplied)
        );
        assert!(resp.overridable);
        assert!(
            !executed(&driver)
                .iter()
                .any(|q| q.contains("CREATE TABLE t (id int)"))
        );
    }

    #[tokio::test]
    async fn down_claim_with_zero_affected_rows_aborts_before_the_script() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add(
            "SELECT version, name",
            history_result(&checksum_v2(FILE), None, None),
        );
        driver.add(
            "UPDATE qoredb_migrations SET rolled_back_at",
            affected_result(0),
        );
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            false,
            "DROP TABLE t;",
            Environment::Development,
        ))
        .await;

        assert_eq!(
            resp.blocked_reason,
            Some(MigrationBlockReason::ConcurrentApply)
        );
        assert!(!executed(&driver).iter().any(|q| q.contains("DROP TABLE t")));
    }

    #[tokio::test]
    async fn multi_statement_up_executes_each_statement_verbatim() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let script = "CREATE TABLE a (id int); -- keep\nINSERT INTO a VALUES ('x;y');";
        let d = Arc::clone(&driver);
        let resp = run_migration(run(&harness(), d, true, script, Environment::Development)).await;
        assert!(resp.success, "{:?}", resp.error);

        let ran = executed(&driver);
        assert!(ran.iter().any(|q| q == "CREATE TABLE a (id int)"));
        // The comment trails the separator, so it belongs to the next statement
        // and must survive verbatim — a sqlparser re-render would drop it.
        assert!(
            ran.iter()
                .any(|q| q == "-- keep\nINSERT INTO a VALUES ('x;y')"),
            "statement text was not preserved verbatim: {ran:?}"
        );
    }

    #[tokio::test]
    async fn unsplittable_script_is_refused_before_any_execution() {
        let driver = Arc::new(MockDriver::new("mysql"));
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END //",
            Environment::Development,
        ))
        .await;

        assert_eq!(
            resp.blocked_reason,
            Some(MigrationBlockReason::UnsplittableScript)
        );
        assert!(
            driver.call_log().is_empty(),
            "nothing may run before a safe split"
        );
    }

    #[tokio::test]
    async fn history_read_failure_fails_closed() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("CREATE TABLE IF NOT EXISTS", empty_result());
        driver.add_err("SELECT version, name", "connection lost");
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        ))
        .await;

        // An unreadable history must never be treated as "nothing applied".
        assert!(!resp.success);
        assert!(
            resp.error
                .as_deref()
                .is_some_and(|e| e.contains("Failed to read migration history"))
        );
        assert!(
            !executed(&driver)
                .iter()
                .any(|q| q.contains("CREATE TABLE t (id int)"))
        );
    }

    #[tokio::test]
    async fn execution_ms_in_history_matches_the_response() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        ))
        .await;
        assert!(resp.success);

        let update = executed(&driver)
            .into_iter()
            .find(|q| q.contains("SET execution_ms"))
            .expect("execution_ms update");
        assert!(
            update.contains(&format!("execution_ms = {}", resp.execution_ms)),
            "history and response disagree: {update} vs {}",
            resp.execution_ms
        );
    }

    #[tokio::test]
    async fn applied_by_records_the_connection_not_the_session() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        ))
        .await;

        let insert = executed(&driver)
            .into_iter()
            .find(|q| q.contains("INSERT INTO qoredb_migrations"))
            .expect("claim");
        assert!(insert.contains("'conn-1'"));
        assert!(!insert.contains("sess-1"));
    }

    #[tokio::test]
    async fn claim_stores_the_up_only_checksum() {
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        run_migration(run(
            &harness(),
            d,
            true,
            "CREATE TABLE t (id int);",
            Environment::Development,
        ))
        .await;

        let insert = executed(&driver)
            .into_iter()
            .find(|q| q.contains("INSERT INTO qoredb_migrations"))
            .expect("claim");
        assert!(insert.contains(&checksum_v2(FILE)));
    }

    #[tokio::test]
    async fn each_statement_is_audited() {
        let h = harness();
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        let resp = run_migration(run(
            &h,
            d,
            true,
            "CREATE TABLE a (id int);\nCREATE TABLE b (id int);",
            Environment::Development,
        ))
        .await;
        assert!(resp.success, "{:?}", resp.error);

        let audit = h
            .interceptor
            .get_audit_entries(100, 0, None, None, None, None, None, None);
        // Two script statements audited; history bookkeeping is not user SQL.
        assert_eq!(
            audit
                .iter()
                .filter(|e| e.query.contains("CREATE TABLE"))
                .count(),
            2
        );
        assert!(
            !audit.iter().any(|e| e.query.contains("qoredb_migrations")),
            "internal bookkeeping must not pollute the audit log"
        );
    }

    #[tokio::test]
    async fn create_then_drop_classifies_the_drop_separately() {
        let h = harness();
        let driver = Arc::new(MockDriver::new("postgres").with_transactions(true));
        driver.add("SELECT version, name", empty_history());
        driver.set_default(empty_result());

        let d = Arc::clone(&driver);
        run_migration(run(
            &h,
            d,
            true,
            "CREATE TABLE a (id int);\nDROP TABLE b;",
            Environment::Development,
        ))
        .await;

        // The old path classified the whole script by its first word, so the DROP
        // hid behind the CREATE and escaped every operation-scoped safety rule.
        let audit = h
            .interceptor
            .get_audit_entries(100, 0, None, None, None, None, None, None);
        let drop_entry = audit
            .iter()
            .find(|e| e.query.contains("DROP TABLE b"))
            .expect("drop audited");
        assert_eq!(
            drop_entry.operation_type,
            crate::interceptor::QueryOperationType::Drop
        );
    }

    #[test]
    fn guard_allows_fresh_up() {
        assert!(check_guard(true, None, true, false).is_ok());
    }

    #[test]
    fn guard_refuses_up_when_already_applied() {
        let r = row("c", None);
        let e = check_guard(true, Some(&r), true, false)
            .err()
            .expect("refused");
        assert_eq!(e.reason, MigrationBlockReason::AlreadyApplied);
        assert!(!e.overridable);
    }

    #[test]
    fn guard_allows_up_after_rollback() {
        let r = row("c", Some("2026-01-02T00:00:00Z"));
        assert!(check_guard(true, Some(&r), true, false).is_ok());
    }

    #[test]
    fn guard_refuses_down_when_never_applied() {
        let e = check_guard(false, None, true, false)
            .err()
            .expect("refused");
        assert_eq!(e.reason, MigrationBlockReason::NotApplied);
        assert!(!e.overridable);
    }

    #[test]
    fn guard_refuses_down_when_already_rolled_back() {
        let r = row("c", Some("2026-01-02T00:00:00Z"));
        let e = check_guard(false, Some(&r), true, false)
            .err()
            .expect("refused");
        assert_eq!(e.reason, MigrationBlockReason::AlreadyRolledBack);
    }

    #[test]
    fn guard_refuses_applied_up_on_checksum_drift_without_override() {
        let r = row("c", None);
        let e = check_guard(true, Some(&r), false, false)
            .err()
            .expect("refused");
        assert_eq!(e.reason, MigrationBlockReason::ChecksumMismatch);
        // Re-running an edited up over a schema it no longer describes is never right.
        assert!(!e.overridable);
    }

    #[test]
    fn guard_refuses_applied_up_on_drift_even_with_force() {
        let r = row("c", None);
        assert!(check_guard(true, Some(&r), false, true).is_err());
    }

    #[test]
    fn guard_down_on_drift_is_overridable() {
        let r = row("c", None);
        let e = check_guard(false, Some(&r), false, false)
            .err()
            .expect("refused");
        assert_eq!(e.reason, MigrationBlockReason::ChecksumMismatch);
        assert!(e.overridable);
        assert!(check_guard(false, Some(&r), false, true).is_ok());
    }

    #[test]
    fn guard_reapply_on_drift_is_overridable() {
        let r = row("c", Some("2026-01-02T00:00:00Z"));
        let e = check_guard(true, Some(&r), false, false)
            .err()
            .expect("refused");
        assert!(e.overridable);
        assert!(check_guard(true, Some(&r), false, true).is_ok());
    }

    #[test]
    fn guard_force_does_not_bypass_already_applied() {
        let r = row("c", None);
        let e = check_guard(true, Some(&r), true, true)
            .err()
            .expect("refused");
        assert_eq!(e.reason, MigrationBlockReason::AlreadyApplied);
    }

    #[test]
    fn guard_force_does_not_bypass_not_applied() {
        let e = check_guard(false, None, true, true).err().expect("refused");
        assert_eq!(e.reason, MigrationBlockReason::NotApplied);
    }

    #[test]
    fn guard_refuses_both_directions_on_a_failed_row() {
        let r = failed_row(&checksum_v2(FILE));
        for is_up in [true, false] {
            let e = check_guard(is_up, Some(&r), true, false)
                .err()
                .expect("refused");
            assert_eq!(e.reason, MigrationBlockReason::PartiallyApplied);
            assert!(e.overridable);
        }
    }

    #[test]
    fn guard_force_clears_a_failed_row_in_both_directions() {
        let r = failed_row(&checksum_v2(FILE));
        assert!(check_guard(true, Some(&r), true, true).is_ok());
        assert!(check_guard(false, Some(&r), true, true).is_ok());
    }

    #[test]
    fn mysql_transaction_safety_uses_a_positive_list() {
        assert!(mysql_statement_is_transaction_safe(
            QueryOperationType::Insert,
            "INSERT INTO t VALUES (1)"
        ));
        assert!(mysql_statement_is_transaction_safe(
            QueryOperationType::Other,
            "REPLACE INTO t VALUES (1)"
        ));
        assert!(!mysql_statement_is_transaction_safe(
            QueryOperationType::Other,
            "RENAME TABLE t TO old_t"
        ));
        assert!(!mysql_statement_is_transaction_safe(
            QueryOperationType::Other,
            "LOCK TABLES t WRITE"
        ));
    }
}
