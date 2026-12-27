// SPDX-License-Identifier: Apache-2.0

//! What each engine means for a migration: whether it is supported, where
//! unqualified names land, and how to hold a lock while a run is in progress.

/// Must stay aligned with `src/lib/migrations/drivers.ts`. These engines expose
/// raw SQL DDL with semantics understood by the migration splitter/runner.
pub const SCHEMA_MIGRATION_DRIVERS: &[&str] = &[
    "postgres",
    "cockroachdb",
    "yugabytedb",
    "mysql",
    "mariadb",
    "planetscale",
    "tidb",
    "starrocks",
    "doris",
    "singlestore",
    "sqlite",
    "duckdb",
    "motherduck",
    "sqlserver",
    "azuresql",
    "synapse",
    "timescaledb",
    "supabase",
    "neon",
];

pub fn schema_migration_driver_supported(driver_id: &str) -> bool {
    SCHEMA_MIGRATION_DRIVERS.contains(&driver_id)
}

pub(crate) fn is_sqlserver(driver_id: &str) -> bool {
    matches!(driver_id, "sqlserver" | "mssql" | "azuresql" | "synapse")
}

pub(crate) fn is_mysql_family(driver_id: &str) -> bool {
    matches!(
        driver_id,
        "mysql" | "mariadb" | "planetscale" | "tidb" | "starrocks" | "doris" | "singlestore"
    )
}

/// Engines whose driver switches the session to a schema per statement. The
/// others would accept a schema and silently ignore it.
/// Must stay aligned with `src/lib/migrations/drivers.ts`.
pub const SCHEMA_TARGET_DRIVERS: &[&str] = &[
    "postgres",
    "cockroachdb",
    "yugabytedb",
    "timescaledb",
    "supabase",
    "neon",
    "duckdb",
    "motherduck",
];

pub(crate) fn quotes_schema_target(driver_id: &str) -> bool {
    SCHEMA_TARGET_DRIVERS.contains(&driver_id)
}

/// Engines where unqualified names follow a `search_path`.
pub(crate) fn has_search_path(driver_id: &str) -> bool {
    matches!(
        driver_id,
        "postgres" | "cockroachdb" | "yugabytedb" | "timescaledb" | "supabase" | "neon"
    )
}

/// The schema a fresh session would create objects in. Read from the setting's
/// reset value because pooled connections keep the `search_path` of whatever
/// ran on them before, which `current_schema()` would report.
pub(crate) fn default_schema_query(driver_id: &str) -> Option<&'static str> {
    matches!(
        driver_id,
        "postgres" | "yugabytedb" | "timescaledb" | "supabase" | "neon"
    )
    .then_some(
        "SELECT n.nspname::text FROM pg_catalog.pg_settings s \
         CROSS JOIN LATERAL unnest(string_to_array(s.reset_val, ',')) WITH ORDINALITY AS p(item, position) \
         JOIN pg_catalog.pg_namespace n ON n.nspname = CASE btrim(p.item, ' \"') \
         WHEN '$user' THEN current_user::text ELSE btrim(p.item, ' \"') END \
         WHERE s.name = 'search_path' AND has_schema_privilege(n.oid, 'USAGE') \
         ORDER BY p.position LIMIT 1",
    )
}

/// How a run excludes the others on the same target. Every variant is released
/// by the engine itself if QoreDB dies, so no stale lock is ever left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunLock {
    /// Held by the surrounding transaction until it ends.
    Transaction(String),
    /// `GET_LOCK`, tied to the connection: it survives the implicit commits of
    /// MySQL DDL, which would end a transaction-scoped lock.
    MySqlNamed(String),
    /// The engine offers nothing usable: CockroachDB is serializable, DuckDB is
    /// single-process, the others only have the primary-key claim.
    None,
}

pub(crate) fn run_lock(driver_id: &str, history_table: &str, database: &str) -> RunLock {
    match driver_id {
        "postgres" | "timescaledb" | "supabase" | "neon" => RunLock::Transaction(format!(
            "LOCK TABLE {history_table} IN SHARE ROW EXCLUSIVE MODE NOWAIT"
        )),
        // Readers only need shared locks, so the status stays readable meanwhile.
        "sqlserver" | "azuresql" => RunLock::Transaction(format!(
            "SELECT TOP 1 version FROM {history_table} WITH (TABLOCK, UPDLOCK, HOLDLOCK, NOWAIT)"
        )),
        // `BEGIN` is deferred: an empty write takes the write lock before the
        // guard reads the history, instead of when the first statement writes.
        "sqlite" => RunLock::Transaction(format!(
            "UPDATE {history_table} SET version = version WHERE 1 = 0"
        )),
        // The name is server-wide and capped at 64 characters.
        "mysql" | "mariadb" | "tidb" => RunLock::MySqlNamed(format!(
            "qoredb_migrations_{}",
            &super::history::checksum(database)[..32]
        )),
        _ => RunLock::None,
    }
}

/// Whether taking the lock failed because someone else holds it.
pub(crate) fn is_lock_contention(message: &str) -> bool {
    let message = message.to_lowercase();
    [
        "could not obtain lock",
        "55p03",
        "lock request time out",
        "database is locked",
        "database table is locked",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_migration_driver_allowlist_matches_the_frontend_contract() {
        assert_eq!(
            SCHEMA_MIGRATION_DRIVERS,
            &[
                "postgres",
                "cockroachdb",
                "yugabytedb",
                "mysql",
                "mariadb",
                "planetscale",
                "tidb",
                "starrocks",
                "doris",
                "singlestore",
                "sqlite",
                "duckdb",
                "motherduck",
                "sqlserver",
                "azuresql",
                "synapse",
                "timescaledb",
                "supabase",
                "neon",
            ]
        );
        for unsupported in [
            "clickhouse",
            "mongodb",
            "documentdb",
            "redis",
            "valkey",
            "dragonfly",
            "keydb",
            "garnet",
            "elasticsearch",
            "opensearch",
        ] {
            assert!(!schema_migration_driver_supported(unsupported));
        }
    }

    #[test]
    fn every_schema_target_is_a_supported_migration_driver() {
        for driver in SCHEMA_TARGET_DRIVERS {
            assert!(schema_migration_driver_supported(driver));
        }
        assert!(!quotes_schema_target("sqlserver"));
        assert!(!quotes_schema_target("mysql"));
    }

    #[test]
    fn named_locks_fit_mysql_and_differ_per_database() {
        let RunLock::MySqlNamed(app) = run_lock("mysql", "h", "app") else {
            panic!("named lock expected");
        };
        assert!(app.len() <= 64);
        assert_ne!(
            run_lock("mysql", "h", "app"),
            run_lock("mysql", "h", "other")
        );
    }

    #[test]
    fn only_contention_reads_as_a_concurrent_run() {
        assert!(is_lock_contention(
            "error returned from database: could not obtain lock on relation \"qoredb_migrations\""
        ));
        assert!(is_lock_contention("(code: 5) database is locked"));
        assert!(!is_lock_contention("permission denied for table"));
    }
}
