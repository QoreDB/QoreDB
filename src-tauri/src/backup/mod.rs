// SPDX-License-Identifier: Apache-2.0

//! Backup / Restore Helpers
//!
//! Wrappers around the official database CLI tools (`pg_dump`, `pg_restore`,
//! `mysqldump`, `mariadb-dump`, `mongodump`, `mongorestore`, `sqlite3`).
//! QoreDB does not reimplement the dump format — it orchestrates the
//! upstream binaries, exposes their progress, and surfaces a coherent UI
//! across drivers.
//!
//! # Threat model
//!
//! Arguments are passed via `Command::arg` (no shell interpolation), and
//! identifier-style fields (database, table names) are validated against a
//! conservative regex before reaching the child. Output paths come from a
//! file picker, so they are inherently trusted as user intent.

pub mod args;
pub mod duckdb_native;
#[cfg(test)]
mod live_tests;
pub mod runner;
pub mod tools;

/// Refusals the interface translates (`backup.errors.*`). A detail may follow,
/// after a colon.
pub const READ_ONLY: &str = "backup_read_only";
pub const CONFIRMATION_REQUIRED: &str = "backup_confirmation_required";
pub const BLOCKED_BY_POLICY: &str = "backup_blocked_by_policy";
pub const DATABASE_REQUIRED: &str = "backup_database_required";
pub const IN_MEMORY_DATABASE: &str = "backup_in_memory";
pub const TLS_UNSUPPORTED: &str = "backup_tls_unsupported";
pub const TLS_NOT_OFFERED: &str = "backup_tls_not_offered";
pub const TOOL_MISSING: &str = "backup_tool_missing";
pub const FILE_UNREADABLE: &str = "backup_file_unreadable";
pub const INCOMPLETE: &str = "backup_incomplete";
pub const TRUNCATED: &str = "backup_truncated";
pub const SECRET_OPTION: &str = "backup_secret_option";
pub const OTHER_DATABASES: &str = "backup_other_databases";

pub use args::{BackupFormat, BackupMode, BackupOptions, RestoreOptions};
pub use duckdb_native::{run_duckdb_backup, run_duckdb_restore};
pub use runner::{BackupEvent, BackupJob, BackupJobOutcome, run_backup, run_restore};
pub use tools::{BackupTool, BackupToolInfo, BackupToolPaths, detect_tool};

pub(crate) fn path_to_string(path: &std::path::Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| format!("Path {:?} is not valid UTF-8", path))
}
