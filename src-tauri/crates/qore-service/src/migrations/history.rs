// SPDX-License-Identifier: Apache-2.0

//! The `qoredb_migrations` table: where a target database records which
//! migrations ran. Rows are matched to files by numeric version, so a history
//! written before a file was renamed from `0001_x.sql` to `1_x.sql` still
//! applies. The recorded text is never rewritten: older QoreDB versions look
//! rows up by that exact text.

use std::sync::Arc;

use qore_core::types::QueryId;
use qore_core::{
    CollectionListOptions, DataEngine, EngineResult, Namespace, QueryResult, SessionId,
};
use sha2::{Digest, Sha256};

use super::drivers::{is_sqlserver, quotes_schema_target};
use super::files::{parse_version, split_up_down};

pub const HISTORY_TABLE: &str = "qoredb_migrations";

/// Marks a checksum computed over the `up` script alone. Rows written before
/// this format hashed the whole file; the prefix lets both be verified on their
/// own terms instead of reporting every pre-existing row as drifted.
const CHECKSUM_V2_PREFIX: &str = "v2:";

pub(crate) fn checksum(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Checksum stored on new rows: SHA-256 of the `up` script only, so editing the
/// rollback section never reports as drift.
pub(crate) fn checksum_v2(file_content: &str) -> String {
    format!(
        "{CHECKSUM_V2_PREFIX}{}",
        checksum(&split_up_down(file_content).0)
    )
}

/// Whether `stored` still matches `file_content`, in either checksum format.
///
/// Git checks the same file out with CRLF on Windows and LF elsewhere, so a
/// migration applied from one system must not look edited from another.
pub(crate) fn checksum_matches(stored: &str, file_content: &str) -> bool {
    let unix = file_content.replace("\r\n", "\n");
    let windows = unix.replace('\n', "\r\n");
    [file_content, &unix, &windows].into_iter().any(|content| {
        match stored.strip_prefix(CHECKSUM_V2_PREFIX) {
            Some(hash) => hash == checksum(&split_up_down(content).0),
            // Legacy row: hashed the whole file. Judge it on its own terms.
            None => stored == checksum(content),
        }
    })
}

/// Escapes a value as a single-quoted SQL string literal.
pub(crate) fn sql_str(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Where a run reads and writes: the session, the database, and the schema that
/// unqualified names resolve to.
#[derive(Clone)]
pub(crate) struct MigrationTarget {
    pub driver: Arc<dyn DataEngine>,
    pub session: SessionId,
    pub database: String,
    /// The schema chosen by the caller, set for every statement.
    pub schema: Option<String>,
    /// Without a chosen schema, the one the role creates objects in. Statements
    /// are left to the engine, whose `search_path` may hold more than that.
    pub default_schema: Option<String>,
}

impl MigrationTarget {
    pub(crate) fn new(
        driver: Arc<dyn DataEngine>,
        session: SessionId,
        database: &str,
        schema: Option<&str>,
    ) -> Self {
        Self {
            driver,
            session,
            database: database.trim().to_string(),
            schema: schema
                .map(str::trim)
                .filter(|schema| !schema.is_empty())
                .map(str::to_string),
            default_schema: None,
        }
    }

    /// The schema unqualified names land in, as far as it is known.
    pub(crate) fn effective_schema(&self) -> Option<&str> {
        self.schema.as_deref().or(self.default_schema.as_deref())
    }

    pub(crate) fn driver_id(&self) -> &'static str {
        self.driver.driver_id()
    }

    pub(crate) fn namespace(&self) -> Option<Namespace> {
        (!self.database.is_empty() || self.schema.is_some()).then(|| Namespace {
            database: self.database.clone(),
            schema: self.schema.clone(),
        })
    }

    /// Qualified as soon as the schema is known: the driver keeps `public` in
    /// the search path, so a bare name could reach another schema's history.
    pub(crate) fn history_table(&self) -> String {
        match self.effective_schema() {
            Some(schema) if quotes_schema_target(self.driver_id()) => {
                format!("\"{}\".{HISTORY_TABLE}", schema.replace('"', "\"\""))
            }
            _ => HISTORY_TABLE.to_string(),
        }
    }

    pub(crate) async fn execute(&self, sql: &str) -> EngineResult<QueryResult> {
        self.driver
            .execute_in_namespace(self.session, self.namespace(), sql, QueryId::new())
            .await
    }
}

/// A migration's recorded state in the target database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryRow {
    /// As recorded, which may be padded differently from today's filename.
    pub version: String,
    pub name: String,
    pub checksum: String,
    pub applied_at: Option<String>,
    pub rolled_back_at: Option<String>,
    /// Set when a run failed and the driver could not roll it back, so the
    /// schema is in an unknown half-migrated state.
    pub failed_at: Option<String>,
}

/// The three states a recorded migration can be in. `failed` wins over
/// `rolled_back`: a rollback that died part-way sets both, and the unknown
/// schema state is what matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryState {
    Applied,
    RolledBack,
    Failed,
}

impl HistoryRow {
    pub(crate) fn state(&self) -> HistoryState {
        if self.failed_at.is_some() {
            HistoryState::Failed
        } else if self.rolled_back_at.is_some() {
            HistoryState::RolledBack
        } else {
            HistoryState::Applied
        }
    }

    pub(crate) fn failed_direction(&self) -> Option<&'static str> {
        (self.state() == HistoryState::Failed).then_some(if self.rolled_back_at.is_some() {
            "down"
        } else {
            "up"
        })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct History {
    pub rows: Vec<HistoryRow>,
}

impl History {
    /// The row recording `version`. Two rows can share a number when a file was
    /// renumbered and applied again before versions were compared numerically:
    /// the exact text wins, then a row that still has an effect on the schema.
    pub(crate) fn find(&self, version: &str) -> Option<&HistoryRow> {
        if let Some(row) = self.rows.iter().find(|row| row.version == version) {
            return Some(row);
        }
        let number = parse_version(version).ok()?;
        let mut same = self
            .rows
            .iter()
            .filter(|row| parse_version(&row.version).is_ok_and(|v| v == number));
        let first = same.clone().next()?;
        Some(
            same.find(|row| row.state() != HistoryState::RolledBack)
                .unwrap_or(first),
        )
    }

    fn from_result(result: &QueryResult, has_failed_at: bool) -> Self {
        let rows = result
            .rows
            .iter()
            .filter_map(|row| {
                let cell = |i: usize| {
                    row.values
                        .get(i)
                        .and_then(|value| value.as_text())
                        .map(String::from)
                };
                Some(HistoryRow {
                    version: cell(0)?,
                    name: cell(1).unwrap_or_default(),
                    checksum: cell(2).unwrap_or_default(),
                    applied_at: cell(3),
                    rolled_back_at: cell(4),
                    failed_at: has_failed_at.then(|| cell(5)).flatten(),
                })
            })
            .collect();
        Self { rows }
    }
}

fn select_history(table: &str, with_failed_at: bool) -> String {
    let failed_at = if with_failed_at { ", failed_at" } else { "" };
    format!("SELECT version, name, checksum, applied_at, rolled_back_at{failed_at} FROM {table}")
}

/// Reads the history of a table [`prepare_history`] created or upgraded. Any
/// error fails closed rather than pretending nothing was applied.
pub(crate) async fn read_history(target: &MigrationTarget) -> Result<History, String> {
    let result = target
        .execute(&select_history(&target.history_table(), true))
        .await
        .map_err(|e| {
            format!(
                "Failed to read migration history: {}",
                e.sanitized_message()
            )
        })?;
    Ok(History::from_result(&result, true))
}

/// Reads the history without creating or upgrading anything, for sessions that
/// may be read-only. Tables created before `failed_at` existed stay readable.
pub(crate) async fn inspect_history(target: &MigrationTarget) -> Result<History, String> {
    let table = target.history_table();
    let error = match target.execute(&select_history(&table, true)).await {
        Ok(result) => return Ok(History::from_result(&result, true)),
        Err(error) => error,
    };
    if let Ok(result) = target.execute(&select_history(&table, false)).await {
        return Ok(History::from_result(&result, false));
    }

    // "No such table" is worded differently by every engine and server locale.
    // Ask the catalog instead: only a missing table means nothing was applied.
    let namespace = target.namespace().unwrap_or_else(|| Namespace {
        database: String::new(),
        schema: None,
    });
    let tables = target
        .driver
        .list_collections(
            target.session,
            &namespace,
            CollectionListOptions {
                search: Some(HISTORY_TABLE.to_string()),
                page: None,
                page_size: None,
            },
        )
        .await;
    match tables {
        Ok(list) if list.collections.iter().all(|c| c.name != HISTORY_TABLE) => {
            Ok(History::default())
        }
        _ => Err(format!(
            "Failed to read migration history: {}",
            error.sanitized_message()
        )),
    }
}

/// DDL to create the history table if absent. Portable across the SQL drivers
/// except SQL Server, which lacks `CREATE TABLE IF NOT EXISTS`.
fn history_table_ddl(driver_id: &str, table: &str) -> String {
    if is_sqlserver(driver_id) {
        format!(
            "IF NOT EXISTS (SELECT * FROM sys.tables WHERE name = '{HISTORY_TABLE}') \
             CREATE TABLE {table} (version NVARCHAR(255) PRIMARY KEY, name NVARCHAR(MAX) NOT NULL, \
             checksum NVARCHAR(255) NOT NULL, applied_at NVARCHAR(64) NOT NULL, applied_by NVARCHAR(255), \
             execution_ms BIGINT, rolled_back_at NVARCHAR(64), failed_at NVARCHAR(64))"
        )
    } else {
        format!(
            "CREATE TABLE IF NOT EXISTS {table} (version VARCHAR(255) PRIMARY KEY, name TEXT NOT NULL, \
             checksum TEXT NOT NULL, applied_at VARCHAR(64) NOT NULL, applied_by TEXT, \
             execution_ms BIGINT, rolled_back_at VARCHAR(64), failed_at VARCHAR(64))"
        )
    }
}

fn history_failed_column_probe(table: &str) -> String {
    format!("SELECT failed_at FROM {table} WHERE 1 = 0")
}

fn history_add_failed_column_ddl(driver_id: &str, table: &str) -> String {
    if is_sqlserver(driver_id) {
        format!("ALTER TABLE {table} ADD failed_at NVARCHAR(64) NULL")
    } else {
        format!("ALTER TABLE {table} ADD COLUMN failed_at VARCHAR(64)")
    }
}

/// Creates the history table on first use and upgrades the pre-`failed_at`
/// schema in place. The probe decides, not the DDL: another process may win
/// either race between our statement and its own.
pub(crate) async fn prepare_history(target: &MigrationTarget) -> Result<(), String> {
    let table = target.history_table();
    let probe = history_failed_column_probe(&table);

    let created = target
        .execute(&history_table_ddl(target.driver_id(), &table))
        .await;
    if target.execute(&probe).await.is_ok() {
        return Ok(());
    }
    created.map_err(|e| {
        format!(
            "Failed to prepare migration history: {}",
            e.sanitized_message()
        )
    })?;

    let upgraded = target
        .execute(&history_add_failed_column_ddl(target.driver_id(), &table))
        .await;
    if let Err(error) = upgraded {
        if target.execute(&probe).await.is_err() {
            return Err(format!(
                "Failed to upgrade migration history with `failed_at`: {}",
                error.sanitized_message()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qore_core::testing::{MockDriver, empty_result};

    const FILE: &str =
        "-- migrate:up\nCREATE TABLE t (id int);\n\n-- migrate:down\nDROP TABLE t;\n";

    fn row(version: &str, rolled_back: bool) -> HistoryRow {
        HistoryRow {
            version: version.to_string(),
            name: "n".to_string(),
            checksum: "c".to_string(),
            applied_at: Some("2026-01-01T00:00:00Z".to_string()),
            rolled_back_at: rolled_back.then(|| "2026-01-02T00:00:00Z".to_string()),
            failed_at: None,
        }
    }

    #[test]
    fn a_row_is_found_whatever_the_padding() {
        let history = History {
            rows: vec![row("0001", false), row("20260716120000", false)],
        };
        for version in ["0001", "1", "001"] {
            assert_eq!(history.find(version).expect(version).version, "0001");
        }
        assert!(history.find("20260716120000").is_some());
        assert!(history.find("2").is_none());
    }

    #[test]
    fn the_exact_text_wins_then_the_row_still_in_effect() {
        let history = History {
            rows: vec![row("1", true), row("0001", false)],
        };
        assert_eq!(history.find("1").expect("exact").version, "1");
        assert_eq!(history.find("01").expect("in effect").version, "0001");
    }

    #[test]
    fn failed_wins_over_rolled_back() {
        // A rollback that died part-way sets both; the unknown schema state is
        // what the user needs to hear about.
        let failed = |rolled_back| HistoryRow {
            failed_at: Some("2026-01-03T00:00:00Z".to_string()),
            ..row("1", rolled_back)
        };
        assert_eq!(failed(true).state(), HistoryState::Failed);
        assert_eq!(failed(true).failed_direction(), Some("down"));
        assert_eq!(failed(false).failed_direction(), Some("up"));
        assert_eq!(row("1", false).failed_direction(), None);
    }

    #[test]
    fn a_known_schema_qualifies_the_history_table() {
        let target = |driver, schema| {
            MigrationTarget::new(
                Arc::new(MockDriver::new(driver)),
                SessionId::new(),
                " app ",
                schema,
            )
        };
        assert_eq!(
            target("postgres", Some("ten\"ant")).history_table(),
            "\"ten\"\"ant\".qoredb_migrations"
        );
        assert_eq!(
            target("postgres", Some("  ")).history_table(),
            "qoredb_migrations"
        );
        let namespace = target("postgres", None).namespace().expect("database");
        assert_eq!(namespace.database, "app");
        let blank = MigrationTarget::new(
            Arc::new(MockDriver::new("postgres")),
            SessionId::new(),
            "  ",
            None,
        );
        assert_eq!(blank.namespace(), None);
    }

    #[tokio::test]
    async fn an_unreadable_history_is_empty_only_when_the_table_is_missing() {
        // The mock lists no table, so the read error means "not created yet".
        let driver = Arc::new(MockDriver::new("postgres"));
        driver.add_err("FROM qoredb_migrations", "la relation n'existe pas");
        let target = MigrationTarget::new(driver.clone(), SessionId::new(), "app", None);
        assert!(
            inspect_history(&target)
                .await
                .expect("empty")
                .rows
                .is_empty()
        );

        driver.set_tables(&[HISTORY_TABLE]);
        let error = inspect_history(&target).await.expect_err("table exists");
        assert!(error.contains("Failed to read migration history"));
    }

    #[tokio::test]
    async fn losing_the_table_creation_race_is_not_an_error() {
        let driver = Arc::new(MockDriver::new("postgres"));
        driver.add_err("CREATE TABLE IF NOT EXISTS", "duplicate key value");
        driver.set_default(empty_result());
        let target = MigrationTarget::new(driver, SessionId::new(), "app", None);
        assert!(prepare_history(&target).await.is_ok());
    }

    #[test]
    fn checksum_covers_up_script_only() {
        let edited_down =
            "-- migrate:up\nCREATE TABLE t (id int);\n\n-- migrate:down\nDROP TABLE t CASCADE;\n";
        assert_eq!(checksum_v2(FILE), checksum_v2(edited_down));
    }

    #[test]
    fn checksum_changes_when_up_edited() {
        let edited_up =
            "-- migrate:up\nCREATE TABLE t (id bigint);\n\n-- migrate:down\nDROP TABLE t;\n";
        assert_ne!(checksum_v2(FILE), checksum_v2(edited_up));
    }

    #[test]
    fn checksum_matches_accepts_legacy_whole_file_row() {
        // Rows written before the v2 format hashed the whole file.
        assert!(checksum_matches(&checksum(FILE), FILE));
    }

    #[test]
    fn checksum_matches_rejects_drifted_legacy_row() {
        assert!(!checksum_matches(&checksum("something else"), FILE));
    }

    #[test]
    fn checksum_matches_accepts_v2_row() {
        assert!(checksum_matches(&checksum_v2(FILE), FILE));
    }

    #[test]
    fn a_checkout_with_other_line_endings_is_not_an_edit() {
        let unix =
            "-- migrate:up\nCREATE TABLE t (id int);\nSELECT 1;\n-- migrate:down\nDROP TABLE t;\n";
        let windows = unix.replace('\n', "\r\n");
        for (applied, checked_out) in [(unix, windows.as_str()), (&windows, unix)] {
            assert!(checksum_matches(&checksum_v2(applied), checked_out));
            assert!(checksum_matches(&checksum(applied), checked_out));
        }
        let edited = windows.replace("SELECT 1", "SELECT 2");
        assert!(!checksum_matches(&checksum_v2(unix), &edited));
    }

    #[test]
    fn legacy_row_tolerates_down_edit_only_via_v2() {
        // A legacy row still reports a down-only edit as drift; that's expected
        // and self-heals once the row is rewritten in v2 form.
        let edited_down =
            "-- migrate:up\nCREATE TABLE t (id int);\n\n-- migrate:down\nDROP TABLE t CASCADE;\n";
        assert!(!checksum_matches(&checksum(FILE), edited_down));
        assert!(checksum_matches(&checksum_v2(FILE), edited_down));
    }

    #[test]
    fn history_ddl_differs_for_sqlserver() {
        assert!(history_table_ddl("sqlserver", HISTORY_TABLE).contains("sys.tables"));
        assert!(history_table_ddl("postgres", HISTORY_TABLE).contains("IF NOT EXISTS"));
        assert_eq!(
            history_add_failed_column_ddl("sqlserver", HISTORY_TABLE),
            "ALTER TABLE qoredb_migrations ADD failed_at NVARCHAR(64) NULL"
        );
    }

    #[test]
    fn sql_str_escapes_quotes() {
        assert_eq!(sql_str("a'b"), "'a''b'");
    }
}
