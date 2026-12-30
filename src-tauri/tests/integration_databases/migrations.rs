// SPDX-License-Identifier: Apache-2.0

//! The migration runner against real engines. Unit tests cover the order of the
//! statements it sends; only a server shows whether the locks actually exclude.

use std::path::Path;

use qore_core::DriverRegistry;
use qore_drivers::session_manager::SessionManager;
use qore_service::interceptor::{InterceptorPipeline, QuerySource};
use qore_service::migrations::{
    self, ApplyMigrationResponse, ApplyPendingReport, ApplyRequest, MigrationBlockReason,
    MigrationDirection, MigrationOverrides, MigrationServices, MigrationStatusReport,
    TargetSelection,
};
use qore_service::policy::SafetyPolicy;

use super::*;

struct Fixture {
    dir: tempfile::TempDir,
    manager: SessionManager,
    interceptor: InterceptorPipeline,
    policy: SafetyPolicy,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("migrations")).unwrap();
        let mut registry = DriverRegistry::new();
        registry.register(Arc::new(PostgresDriver::new()));
        registry.register(Arc::new(MySqlDriver::new()));
        registry.register(Arc::new(SqliteDriver::new()));
        registry.register(Arc::new(DuckDbDriver::new()));
        Self {
            manager: SessionManager::new(Arc::new(registry)),
            interceptor: InterceptorPipeline::new(dir.path().join("interceptor")),
            policy: SafetyPolicy {
                prod_require_confirmation: true,
                prod_block_dangerous_sql: false,
                max_query_duration_ms: None,
                max_result_rows: None,
                max_concurrent_queries: None,
                query_rate_limit_enabled: false,
            },
            dir,
        }
    }

    fn workspace(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, filename: &str, up: &str, down: &str) {
        std::fs::write(
            self.dir.path().join("migrations").join(filename),
            format!("-- migrate:up\n{up}\n\n-- migrate:down\n{down}\n"),
        )
        .unwrap();
    }

    fn services(&self) -> MigrationServices<'_> {
        MigrationServices {
            session_manager: &self.manager,
            interceptor: &self.interceptor,
            policy: &self.policy,
            source: QuerySource::User,
        }
    }

    async fn run(
        &self,
        session: SessionId,
        selection: TargetSelection<'_>,
        filename: &str,
        direction: MigrationDirection,
    ) -> ApplyMigrationResponse {
        self.run_with(
            session,
            selection,
            filename,
            direction,
            MigrationOverrides::default(),
        )
        .await
    }

    async fn run_with(
        &self,
        session: SessionId,
        selection: TargetSelection<'_>,
        filename: &str,
        direction: MigrationDirection,
        overrides: MigrationOverrides,
    ) -> ApplyMigrationResponse {
        migrations::apply(
            &self.services(),
            session,
            self.workspace(),
            selection,
            ApplyRequest {
                filename,
                direction,
                acknowledged: false,
                overrides,
            },
        )
        .await
        .unwrap()
    }

    async fn apply_all(
        &self,
        session: SessionId,
        selection: TargetSelection<'_>,
    ) -> ApplyPendingReport {
        migrations::apply_pending(
            &self.services(),
            session,
            self.workspace(),
            selection,
            None,
            false,
            false,
        )
        .await
        .unwrap()
    }

    async fn status(
        &self,
        session: SessionId,
        selection: TargetSelection<'_>,
    ) -> MigrationStatusReport {
        migrations::status(&self.manager, session, self.workspace(), selection)
            .await
            .unwrap()
    }

    async fn sql(&self, session: SessionId, namespace: Option<Namespace>, sql: &str) {
        self.manager
            .get_driver(session)
            .await
            .unwrap()
            .execute_in_namespace(session, namespace, sql, QueryId::new())
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    async fn count(&self, session: SessionId, namespace: Option<Namespace>, table: &str) -> i64 {
        let result = self
            .manager
            .get_driver(session)
            .await
            .unwrap()
            .execute_in_namespace(
                session,
                namespace,
                &format!("SELECT COUNT(*) FROM {table}"),
                QueryId::new(),
            )
            .await
            .unwrap();
        match result.rows[0].values[0] {
            Value::Int(n) => n,
            ref other => panic!("count is not an integer: {other:?}"),
        }
    }
}

fn statuses(report: &MigrationStatusReport) -> Vec<(&str, &str)> {
    report
        .migrations
        .iter()
        .map(|m| (m.version.as_str(), m.status.as_str()))
        .collect()
}

/// Everything that must hold on every engine: order, drift, rollback, orphans.
async fn exercise_lifecycle(
    fixture: &Fixture,
    session: SessionId,
    selection: TargetSelection<'_>,
    namespace: Option<Namespace>,
) {
    fixture.write(
        "9_users.sql",
        "CREATE TABLE mig_users (id INT PRIMARY KEY);\nINSERT INTO mig_users VALUES (1);",
        "DROP TABLE mig_users;",
    );
    // Lexicographic order would run this one first.
    fixture.write(
        "10_more.sql",
        "INSERT INTO mig_users VALUES (2);",
        "DELETE FROM mig_users WHERE id = 2;",
    );
    let before = fixture.status(session, selection).await;
    assert_eq!(statuses(&before), [("10", "pending"), ("9", "pending")]);

    let early = fixture
        .run(session, selection, "10_more.sql", MigrationDirection::Up)
        .await;
    assert_eq!(early.blocked_reason, Some(MigrationBlockReason::OutOfOrder));
    assert!(early.overridable);

    let applied = fixture.apply_all(session, selection).await;
    assert!(applied.success, "{:?}", applied.failure);
    let order: Vec<_> = applied.applied.iter().map(|m| m.version.as_str()).collect();
    assert_eq!(order, ["9", "10"]);
    assert_eq!(
        fixture.count(session, namespace.clone(), "mig_users").await,
        2
    );

    let again = fixture
        .run(session, selection, "10_more.sql", MigrationDirection::Up)
        .await;
    assert_eq!(
        again.blocked_reason,
        Some(MigrationBlockReason::AlreadyApplied)
    );

    let buried = fixture
        .run(session, selection, "9_users.sql", MigrationDirection::Down)
        .await;
    assert_eq!(
        buried.blocked_reason,
        Some(MigrationBlockReason::OutOfOrder)
    );
    for filename in ["10_more.sql", "9_users.sql"] {
        let down = fixture
            .run(session, selection, filename, MigrationDirection::Down)
            .await;
        assert!(down.success, "{filename}: {:?}", down.error);
    }
    let after = fixture.status(session, selection).await;
    assert_eq!(
        statuses(&after),
        [("10", "rolled_back"), ("9", "rolled_back")]
    );

    let applied = fixture.apply_all(session, selection).await;
    assert!(applied.success, "{:?}", applied.failure);
    std::fs::remove_file(fixture.workspace().join("migrations/10_more.sql")).unwrap();
    let orphaned = fixture.status(session, selection).await;
    assert_eq!(statuses(&orphaned), [("9", "applied")]);
    assert_eq!(orphaned.orphans.len(), 1);
    assert_eq!(orphaned.orphans[0].version, "10");
    assert_eq!(orphaned.orphans[0].name, "more");
}

/// A database whose history v0.1.42 or older wrote: padded text, no `failed_at`.
async fn exercise_older_history(
    fixture: &Fixture,
    session: SessionId,
    selection: TargetSelection<'_>,
    namespace: Option<Namespace>,
) {
    for statement in [
        "CREATE TABLE qoredb_migrations (version VARCHAR(255) PRIMARY KEY, name TEXT NOT NULL, \
         checksum TEXT NOT NULL, applied_at VARCHAR(64) NOT NULL, applied_by TEXT, \
         execution_ms BIGINT, rolled_back_at VARCHAR(64))",
        // SHA-256 of the whole file, as written before the `v2:` format.
        "INSERT INTO qoredb_migrations (version, name, checksum, applied_at) VALUES \
         ('0001', 'old', '0b1d4a53e1a6e6d2ea9a1b7d3e0d0c55', '2026-01-01T00:00:00Z')",
        "CREATE TABLE mig_old (id INT PRIMARY KEY)",
    ] {
        fixture.sql(session, namespace.clone(), statement).await;
    }
    fixture.write(
        "1_old.sql",
        "CREATE TABLE mig_old (id INT PRIMARY KEY);",
        "DROP TABLE mig_old;",
    );
    fixture.write(
        "2_new.sql",
        "CREATE TABLE mig_new (id INT PRIMARY KEY);",
        "DROP TABLE mig_new;",
    );

    // Reading must not need the upgrade that applying performs.
    let status = fixture.status(session, selection).await;
    assert_eq!(statuses(&status), [("1", "applied"), ("2", "pending")]);
    assert!(status.migrations[0].checksum_mismatch);
    assert!(status.orphans.is_empty());

    let second = fixture
        .run(session, selection, "2_new.sql", MigrationDirection::Up)
        .await;
    assert!(second.success, "{:?}", second.error);
    for (filename, force) in [("2_new.sql", false), ("1_old.sql", true)] {
        let down = fixture
            .run_with(
                session,
                selection,
                filename,
                MigrationDirection::Down,
                MigrationOverrides {
                    force,
                    allow_out_of_order: false,
                },
            )
            .await;
        assert!(down.success, "{filename}: {:?}", down.error);
    }
    assert_eq!(
        fixture.count(session, namespace, "qoredb_migrations").await,
        2,
        "rolling back updates the recorded row instead of adding one"
    );
}

/// Two sessions, two different versions, at the same time: the primary key of
/// the history cannot arbitrate that, only the lock can.
async fn exercise_concurrency(
    fixture: &Fixture,
    first: SessionId,
    second: SessionId,
    selection: TargetSelection<'_>,
    slow_statement: &str,
) {
    fixture.write(
        "1_slow.sql",
        &format!("{slow_statement};\nCREATE TABLE mig_slow (id INT PRIMARY KEY);"),
        "DROP TABLE mig_slow;",
    );
    fixture.write(
        "2_fast.sql",
        "CREATE TABLE mig_fast (id INT PRIMARY KEY);",
        "DROP TABLE mig_fast;",
    );
    // The history table exists beforehand: the race is on the run itself.
    let warmup = fixture
        .run(first, selection, "2_fast.sql", MigrationDirection::Down)
        .await;
    assert_eq!(
        warmup.blocked_reason,
        Some(MigrationBlockReason::NotApplied)
    );

    let slow = fixture.run(first, selection, "1_slow.sql", MigrationDirection::Up);
    let fast = async {
        sleep(Duration::from_millis(500)).await;
        fixture
            .run_with(
                second,
                selection,
                "2_fast.sql",
                MigrationDirection::Up,
                MigrationOverrides {
                    force: false,
                    allow_out_of_order: true,
                },
            )
            .await
    };
    let (slow, fast) = tokio::join!(slow, fast);
    assert!(slow.success, "{:?}", slow.error);
    assert_eq!(
        fast.blocked_reason,
        Some(MigrationBlockReason::ConcurrentApply),
        "{:?}",
        fast.error
    );
    // The refusal and the success both let go of the lock.
    let retried = fixture
        .run(second, selection, "2_fast.sql", MigrationDirection::Up)
        .await;
    assert!(retried.success, "{:?}", retried.error);
}

async fn postgres_schema(
    fixture: &Fixture,
    test_name: &str,
) -> EngineResult<Option<(SessionId, String)>> {
    let Some(session) = connect_or_skip(
        fixture.manager.connect(postgres_config()).await,
        Service::Postgres,
        test_name,
    )?
    else {
        return Ok(None);
    };
    let schema = unique_name("mig");
    fixture
        .sql(session, None, &format!("CREATE SCHEMA {schema}"))
        .await;
    Ok(Some((session, schema)))
}

#[tokio::test]
async fn postgres_migrations_stay_in_the_chosen_schema() -> EngineResult<()> {
    let fixture = Fixture::new();
    let Some((session, schema)) = postgres_schema(&fixture, "postgres_migrations").await? else {
        return Ok(());
    };
    let namespace = Namespace::with_schema(DEFAULT_DB, schema.as_str());
    let selection = TargetSelection {
        database: Some(DEFAULT_DB),
        schema: Some(&schema),
    };
    exercise_lifecycle(&fixture, session, selection, Some(namespace)).await;

    // Pooled connections remember the last search_path. Without a schema, the
    // history must come from the role's own default, not from `schema`.
    let default = fixture
        .status(
            session,
            TargetSelection {
                database: Some(DEFAULT_DB),
                schema: None,
            },
        )
        .await;
    assert_eq!(default.schema.as_deref(), Some("public"));
    assert_eq!(statuses(&default), [("9", "pending")]);

    // A missing schema would silently send the tables to `public`.
    let missing = fixture
        .run(
            session,
            TargetSelection {
                database: Some(DEFAULT_DB),
                schema: Some("no_such_schema"),
            },
            "9_users.sql",
            MigrationDirection::Up,
        )
        .await;
    assert!(!missing.success);

    fixture
        .sql(session, None, &format!("DROP SCHEMA {schema} CASCADE"))
        .await;
    fixture.manager.disconnect(session).await
}

/// A script runs with the whole `search_path` of its role, and keeps the one it
/// sets itself. Neither may follow the connection into the pool.
#[tokio::test]
async fn postgres_scripts_keep_their_search_path() -> EngineResult<()> {
    let fixture = Fixture::new();
    let Some((admin, app)) = postgres_schema(&fixture, "postgres_search_path").await? else {
        return Ok(());
    };
    let (extras, role) = (unique_name("extras"), unique_name("role"));
    let password = unique_name("secret");
    for sql in [
        format!("CREATE SCHEMA {extras}"),
        format!("CREATE DOMAIN {extras}.label AS text"),
        format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"),
        format!("ALTER ROLE {role} SET search_path TO {app}, {extras}, public"),
        format!("GRANT ALL ON SCHEMA {app}, {extras} TO {role}"),
    ] {
        fixture.sql(admin, None, &sql).await;
    }
    let config = ConnectionConfig {
        username: role.clone(),
        password,
        pool_max_connections: Some(1),
        pool_min_connections: Some(0),
        ..postgres_config()
    };
    let session = fixture.manager.connect(config).await?;

    fixture.write("1_own.sql", "CREATE TABLE own (v label);", "");
    let moves =
        |table: &str| format!("SET search_path TO {extras};\nCREATE TABLE {table} (id int);");
    fixture.write("2_moved.sql", &moves("moved"), "");
    fixture.write("3_moved.sql", &moves("moved_too"), "");
    let chosen = |schema| TargetSelection {
        database: Some(DEFAULT_DB),
        schema,
    };
    let runs = [
        ("1_own.sql", None),
        ("2_moved.sql", None),
        ("3_moved.sql", Some(app.as_str())),
    ];
    for (filename, schema) in runs {
        let up = MigrationDirection::Up;
        let response = fixture.run(session, chosen(schema), filename, up).await;
        assert!(response.success, "{filename}: {:?}", response.error);
        let left = format!("pg_namespace WHERE nspname = '{app}' AND nspname = current_schema()");
        assert_eq!(fixture.count(session, None, &left).await, 1, "{filename}");
    }
    let status = fixture.status(session, chosen(None)).await;
    assert_eq!(status.schema.as_deref(), Some(app.as_str()));
    for (schema, table) in [(&app, "own"), (&extras, "moved"), (&extras, "moved_too")] {
        let table = format!("{schema}.{table}");
        assert_eq!(fixture.count(session, None, &table).await, 0, "{table}");
    }

    fixture.manager.disconnect(session).await?;
    for sql in [
        format!("DROP SCHEMA {app}, {extras} CASCADE"),
        format!("DROP ROLE {role}"),
    ] {
        fixture.sql(admin, None, &sql).await;
    }
    fixture.manager.disconnect(admin).await
}

#[tokio::test]
async fn postgres_migrations_continue_an_older_history() -> EngineResult<()> {
    let fixture = Fixture::new();
    let Some((session, schema)) = postgres_schema(&fixture, "postgres_older_history").await? else {
        return Ok(());
    };
    let namespace = Namespace::with_schema(DEFAULT_DB, schema.as_str());
    let selection = TargetSelection {
        database: Some(DEFAULT_DB),
        schema: Some(&schema),
    };
    exercise_older_history(&fixture, session, selection, Some(namespace)).await;
    fixture
        .sql(session, None, &format!("DROP SCHEMA {schema} CASCADE"))
        .await;
    fixture.manager.disconnect(session).await
}

#[tokio::test]
async fn postgres_migrations_exclude_each_other() -> EngineResult<()> {
    let fixture = Fixture::new();
    let Some((first, schema)) = postgres_schema(&fixture, "postgres_concurrency").await? else {
        return Ok(());
    };
    let second = fixture.manager.connect(postgres_config()).await?;
    // Same connection identity in one process would be caught by the in-memory
    // claim; distinct identities leave only the database to arbitrate.
    name_sessions_apart(&fixture, first, second).await;
    let selection = TargetSelection {
        database: Some(DEFAULT_DB),
        schema: Some(&schema),
    };
    exercise_concurrency(&fixture, first, second, selection, "SELECT pg_sleep(2)").await;
    fixture
        .sql(first, None, &format!("DROP SCHEMA {schema} CASCADE"))
        .await;
    fixture.manager.disconnect(second).await?;
    fixture.manager.disconnect(first).await
}

async fn name_sessions_apart(fixture: &Fixture, first: SessionId, second: SessionId) {
    for (session, id) in [(first, "first"), (second, "second")] {
        fixture
            .manager
            .set_saved_connection_identity(session, id.to_string(), id.to_string())
            .await;
    }
}

async fn mysql_database(
    fixture: &Fixture,
    test_name: &str,
) -> EngineResult<Option<(SessionId, String)>> {
    let Some(session) = connect_or_skip(
        fixture.manager.connect(mysql_config()).await,
        Service::MySql,
        test_name,
    )?
    else {
        return Ok(None);
    };
    let database = unique_name("mig");
    match fixture
        .manager
        .get_driver(session)
        .await?
        .execute(
            session,
            &format!("CREATE DATABASE {database}"),
            QueryId::new(),
        )
        .await
    {
        Ok(_) => Ok(Some((session, database))),
        // The compose user only owns `testdb`.
        Err(_) => {
            for table in [
                "qoredb_migrations",
                "mig_users",
                "mig_old",
                "mig_new",
                "mig_slow",
                "mig_fast",
            ] {
                let namespace = Some(Namespace::new(DEFAULT_DB));
                fixture
                    .sql(session, namespace, &format!("DROP TABLE IF EXISTS {table}"))
                    .await;
            }
            Ok(Some((session, DEFAULT_DB.to_string())))
        }
    }
}

/// One test: the compose user cannot create databases, so the three scenarios
/// share `testdb` there and cannot run in parallel.
#[tokio::test]
async fn mysql_migrations_lock_order_and_resume() -> EngineResult<()> {
    for scenario in ["lifecycle", "older history", "concurrency"] {
        let fixture = Fixture::new();
        let Some((session, database)) = mysql_database(&fixture, "mysql_migrations").await? else {
            return Ok(());
        };
        let namespace = Some(Namespace::new(database.as_str()));
        let selection = TargetSelection {
            database: Some(&database),
            schema: None,
        };
        match scenario {
            "lifecycle" => {
                exercise_lifecycle(&fixture, session, selection, namespace.clone()).await;
                exercise_mysql_partial_failure(&fixture, session, selection).await;
            }
            "older history" => {
                exercise_older_history(&fixture, session, selection, namespace.clone()).await;
            }
            _ => {
                let second = fixture.manager.connect(mysql_config()).await?;
                name_sessions_apart(&fixture, session, second).await;
                exercise_concurrency(&fixture, session, second, selection, "DO SLEEP(2)").await;
                fixture.manager.disconnect(second).await?;
            }
        }
        if database != DEFAULT_DB {
            fixture
                .sql(session, None, &format!("DROP DATABASE {database}"))
                .await;
        }
        fixture.manager.disconnect(session).await?;
    }
    Ok(())
}

/// MySQL keeps what ran before the failure: the history must say so, and the
/// lock must be free for the repair.
async fn exercise_mysql_partial_failure(
    fixture: &Fixture,
    session: SessionId,
    selection: TargetSelection<'_>,
) {
    fixture.write(
        "20_broken.sql",
        "CREATE TABLE IF NOT EXISTS mig_part (id INT PRIMARY KEY);\nINSERT INTO mig_missing VALUES (1);",
        "DROP TABLE mig_part;",
    );
    let broken = fixture
        .run(session, selection, "20_broken.sql", MigrationDirection::Up)
        .await;
    assert!(!broken.success);
    assert_eq!(broken.failed_statement, Some(1));
    let status = fixture.status(session, selection).await;
    assert_eq!(statuses(&status), [("20", "failed"), ("9", "applied")]);

    let refused = fixture
        .run(
            session,
            selection,
            "20_broken.sql",
            MigrationDirection::Down,
        )
        .await;
    assert_eq!(
        refused.blocked_reason,
        Some(MigrationBlockReason::PartiallyApplied)
    );
    let undone = fixture
        .run_with(
            session,
            selection,
            "20_broken.sql",
            MigrationDirection::Down,
            MigrationOverrides {
                force: true,
                allow_out_of_order: false,
            },
        )
        .await;
    assert!(undone.success, "{:?}", undone.error);
}

#[tokio::test]
async fn sqlite_migrations_lock_order_and_resume() -> EngineResult<()> {
    let selection = TargetSelection {
        database: Some("main"),
        schema: None,
    };

    let fixture = Fixture::new();
    let config = embedded_config("sqlite", &fixture.workspace().join("lifecycle.db"));
    let session = fixture.manager.connect(config).await?;
    exercise_lifecycle(&fixture, session, selection, None).await;
    fixture.manager.disconnect(session).await?;

    let fixture = Fixture::new();
    let config = embedded_config("sqlite", &fixture.workspace().join("older.db"));
    let session = fixture.manager.connect(config).await?;
    exercise_older_history(&fixture, session, selection, None).await;
    fixture.manager.disconnect(session).await
}

#[tokio::test]
async fn sqlite_rebuilds_a_table_without_losing_what_refers_to_it() -> EngineResult<()> {
    let selection = TargetSelection {
        database: Some("main"),
        schema: None,
    };
    let fixture = Fixture::new();
    let config = embedded_config("sqlite", &fixture.workspace().join("rebuild.db"));
    let session = fixture.manager.connect(config).await?;
    for sql in [
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)",
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, \
         owner INT REFERENCES users ON DELETE CASCADE)",
        "INSERT INTO users VALUES (1, 'a'), (2, 'b')",
        "INSERT INTO orders VALUES (1, 1), (2, 2)",
    ] {
        fixture.sql(session, None, sql).await;
    }
    let rebuild = |copied: &str| {
        format!(
            "CREATE TABLE new_users (id INTEGER PRIMARY KEY, name TEXT NOT NULL);\n\
             INSERT INTO new_users SELECT * FROM users{copied};\n\
             DROP TABLE users;\nALTER TABLE new_users RENAME TO users;"
        )
    };
    let without = |script: String| {
        format!("PRAGMA foreign_keys=OFF;\nBEGIN;\n{script}\nCOMMIT;\nPRAGMA foreign_keys=ON;")
    };
    let up = MigrationDirection::Up;

    fixture.write("0001_rebuild.sql", &rebuild(""), "");
    let refused = fixture
        .run(session, selection, "0001_rebuild.sql", up)
        .await;
    assert!(refused.error.unwrap().contains("rows of `orders`"));
    assert_eq!(refused.failed_statement, Some(2));

    fixture.write("0001_rebuild.sql", &without(rebuild(" WHERE id = 1")), "");
    let refused = fixture
        .run(session, selection, "0001_rebuild.sql", up)
        .await;
    assert!(refused.error.unwrap().contains("Foreign key check failed"));
    assert_eq!(fixture.count(session, None, "users").await, 2);

    fixture.write("0001_rebuild.sql", &without(rebuild("")), "");
    let applied = fixture
        .run(session, selection, "0001_rebuild.sql", up)
        .await;
    assert!(applied.success, "{:?}", applied.error);
    assert_eq!(fixture.count(session, None, "orders").await, 2);

    // SQLite cannot check a reference to a column that is not unique.
    for sql in [
        "CREATE TABLE codes (code TEXT)",
        "CREATE TABLE uses (code TEXT REFERENCES codes(code))",
    ] {
        fixture.sql(session, None, sql).await;
    }
    fixture.write("0002_again.sql", &without(rebuild("")), "");
    let applied = fixture.run(session, selection, "0002_again.sql", up).await;
    assert!(applied.success, "{:?}", applied.error);

    // The connections enforce them again, all of them.
    for _ in 0..5 {
        let pragma = "pragma_foreign_keys WHERE foreign_keys = 1";
        assert_eq!(fixture.count(session, None, pragma).await, 1);
    }
    fixture.manager.disconnect(session).await
}

#[tokio::test]
async fn postgres_migrations_keep_their_own_transaction() -> EngineResult<()> {
    let fixture = Fixture::new();
    let Some((session, schema)) = postgres_schema(&fixture, "own_transaction").await? else {
        return Ok(());
    };
    let selection = TargetSelection {
        database: Some(DEFAULT_DB),
        schema: Some(&schema),
    };
    let up = MigrationDirection::Up;
    fixture.write(
        "0001_t.sql",
        "CREATE TABLE t (id int); COMMIT; SELECT 1/0;",
        "",
    );
    let refused = fixture.run(session, selection, "0001_t.sql", up).await;
    assert_eq!(
        refused.blocked_reason,
        Some(MigrationBlockReason::UnsplittableScript)
    );
    let report = fixture.status(session, selection).await;
    assert_eq!(statuses(&report), [("0001", "pending")]);

    // Wrapped, a failure still undoes everything.
    fixture.write(
        "0001_t.sql",
        "BEGIN; CREATE TABLE t (id int); SELECT 1/0; COMMIT;",
        "",
    );
    let failed = fixture.run(session, selection, "0001_t.sql", up).await;
    assert_eq!(failed.failed_statement, Some(2));
    fixture.write("0001_t.sql", "BEGIN; CREATE TABLE t (id int); COMMIT;", "");
    let applied = fixture.run(session, selection, "0001_t.sql", up).await;
    assert!(applied.success, "{:?}", applied.error);

    fixture
        .sql(session, None, &format!("DROP SCHEMA {schema} CASCADE"))
        .await;
    fixture.manager.disconnect(session).await
}

#[tokio::test]
async fn duckdb_migrations_order_and_resume() -> EngineResult<()> {
    let selection = TargetSelection {
        database: Some("main"),
        schema: Some("main"),
    };

    let fixture = Fixture::new();
    let config = embedded_config("duckdb", &fixture.workspace().join("lifecycle.duckdb"));
    let session = fixture.manager.connect(config).await?;
    exercise_lifecycle(&fixture, session, selection, None).await;
    fixture.manager.disconnect(session).await?;

    let fixture = Fixture::new();
    let config = embedded_config("duckdb", &fixture.workspace().join("older.duckdb"));
    let session = fixture.manager.connect(config).await?;
    exercise_older_history(&fixture, session, selection, None).await;
    fixture.manager.disconnect(session).await
}
