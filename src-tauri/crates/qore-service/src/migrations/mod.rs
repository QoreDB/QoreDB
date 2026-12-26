// SPDX-License-Identifier: Apache-2.0

//! Versioned schema migrations: files on disk, history in the target database,
//! and the runner every surface shares (desktop, `qore migrate`).

mod drivers;
pub mod files;
mod history;
mod runner;
mod service;

pub use drivers::{SCHEMA_MIGRATION_DRIVERS, SCHEMA_TARGET_DRIVERS};
pub use runner::{
    ApplyMigrationResponse, MigrationBlockReason, MigrationDirection, MigrationOverrides,
};
pub use service::{
    AppliedMigration, ApplyPendingReport, ApplyRequest, MigrationPlan, MigrationProblem,
    MigrationServices, MigrationStatusEntry, MigrationStatusReport, OrphanedMigration,
    PlannedMigration, TargetSelection, apply, apply_pending, plan, status,
};
