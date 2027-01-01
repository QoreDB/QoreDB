// SPDX-License-Identifier: Apache-2.0

//! Versioned schema migrations: files on disk, history in the target database,
//! and the runner every surface shares (desktop, `qore migrate`).

mod access;
mod drivers;
pub mod files;
mod history;
mod runner;
mod script;
mod service;
mod sqlite;

pub use access::{MigrationAccess, open_session};
pub use drivers::{SCHEMA_MIGRATION_DRIVERS, SCHEMA_TARGET_DRIVERS};
pub use history::HISTORY_TABLE;
pub use runner::{
    ApplyMigrationResponse, MigrationBlockReason, MigrationDirection, MigrationOverrides,
};
pub use service::{
    AppliedMigration, ApplyPendingReport, ApplyRequest, MigrationPlan, MigrationProblem,
    MigrationServices, MigrationStatusEntry, MigrationStatusReport, OrphanedMigration,
    PlannedMigration, TargetSelection, apply, apply_pending, plan, status,
};
