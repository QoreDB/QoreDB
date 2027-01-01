// SPDX-License-Identifier: Apache-2.0

//! What the editor promises about transactions, scripts and read-only sessions,
//! on engines whose sessions have several connections.

use super::*;
use qore_core::traits::StreamEvent;
use qore_service::context::ServiceContext;
use qore_service::query::{ExecuteOutcome, execute, preflight};
use qore_service::script::Script;

struct Editor {
    ctx: ServiceContext,
    session: SessionId,
    namespace: Option<Namespace>,
}

impl Editor {
    /// `None` when the service is not running and not required.
    async fn open(
        config: &ConnectionConfig,
        service: Option<Service>,
    ) -> EngineResult<Option<Self>> {
        let ctx = ServiceContext::new();
        let session = ctx.session_manager.connect(config.clone()).await;
        let session = match (session, service) {
            (session, Some(service)) => connect_or_skip(session, service, "editor scripts")?,
            (session, None) => Some(session?),
        };
        Ok(session.map(|session| Self {
            ctx,
            session,
            namespace: None,
        }))
    }

    async fn driver(&self) -> Arc<dyn DataEngine> {
        self.ctx
            .session_manager
            .get_driver(self.session)
            .await
            .unwrap()
    }

    /// As the desktop command does.
    async fn send(&self, query: &str, timeout_ms: u64) -> (ExecuteOutcome, usize) {
        let ctx = &self.ctx;
        let id = self.session.0.to_string();
        let pf = preflight(
            &ctx.session_manager,
            &ctx.query_rate_limiter,
            &ctx.interceptor,
            &ctx.policy,
            self.session,
            &id,
            query,
            None,
            true,
        )
        .await
        .unwrap_or_else(|error| panic!("{query}: {error}"));
        let statements = qore_sql::script_split::script_statements(pf.driver.driver_id(), query);
        let query_id = ctx.query_manager.register(self.session).await;
        let (sender, mut receiver) = tokio::sync::mpsc::channel(64);
        let rows = tokio::spawn(async move {
            let mut rows = 0;
            while let Some(event) = receiver.recv().await {
                if let StreamEvent::RowBatch(batch) = event {
                    rows += batch.len();
                }
            }
            rows
        });
        let sender = (statements.is_none() && pf.driver.capabilities().streaming).then_some(sender);
        let outcome = execute(
            &ctx.query_manager,
            &ctx.query_cache,
            &ctx.interceptor,
            &ctx.policy,
            pf.driver,
            &pf.context,
            self.session,
            self.namespace.clone(),
            query,
            query_id,
            pf.is_mutation,
            None,
            None,
            Some(timeout_ms),
            false,
            statements,
            sender,
            None,
            |_, _| {},
        )
        .await;
        let mut rows = rows.await.unwrap();
        if let Some(result) = &outcome.result {
            rows += result.rows.len();
        }
        (outcome, rows)
    }

    async fn run(&self, query: &str) -> ExecuteOutcome {
        let (outcome, _) = self.send(query, 20_000).await;
        assert!(outcome.success, "{query}: {:?}", outcome.error);
        outcome
    }

    async fn fail(&self, query: &str) -> String {
        let (outcome, _) = self.send(query, 20_000).await;
        assert!(!outcome.success, "{query} should fail");
        outcome.error.unwrap()
    }

    async fn rows(&self, query: &str) -> usize {
        let (outcome, rows) = self.send(query, 20_000).await;
        assert!(outcome.success, "{query}: {:?}", outcome.error);
        rows
    }
}

/// `slow` runs for much longer than the time it is given.
async fn transactions_hold(editor: &Editor, slow: Option<&str>) {
    let table = unique_name("tx");
    let all = format!("SELECT * FROM {table}");
    let insert = |id: u32| format!("INSERT INTO {table} VALUES ({id})");
    editor
        .run(&format!("CREATE TABLE {table} (id INT PRIMARY KEY)"))
        .await;
    let begin = match editor.driver().await.driver_id() {
        "sqlserver" => "BEGIN TRANSACTION",
        _ => "BEGIN",
    };

    // Typed one by one.
    assert_eq!(editor.run(begin).await.transaction_active, Some(true));
    for id in 1..=4 {
        editor.run(&insert(id)).await;
    }
    assert_eq!(
        editor.rows(&all).await,
        4,
        "the stream is in the transaction"
    );
    assert_eq!(editor.run("ROLLBACK").await.transaction_active, Some(false));
    assert_eq!(editor.rows(&all).await, 0);
    editor.run(begin).await;
    editor.run(&insert(1)).await;
    editor.run("COMMIT").await;
    assert_eq!(editor.rows(&all).await, 1);
    editor.fail("COMMIT").await;

    // Opened with the button.
    let driver = editor.driver().await;
    driver.begin_transaction(editor.session).await.unwrap();
    editor.run(&format!("DELETE FROM {table}")).await;
    assert_eq!(editor.rows(&all).await, 0);
    // A script that ends it says so.
    let ended = editor.run(&format!("{}; ROLLBACK", insert(9))).await;
    assert_eq!(ended.transaction_active, Some(false));
    assert_eq!(editor.rows(&all).await, 1);

    // Within a script.
    let script = format!("{begin}; {}; {}; COMMIT", insert(2), insert(3));
    assert_eq!(editor.run(&script).await.transaction_active, Some(false));
    assert_eq!(editor.rows(&all).await, 3);
    let error = editor.fail(&format!("{begin}; DELETE FROM {table}")).await;
    assert!(error.contains("without COMMIT"), "{error}");
    let script = format!(
        "{begin}; DELETE FROM {table}; {}; {}; COMMIT",
        insert(5),
        insert(5)
    );
    let error = editor.fail(&script).await;
    assert!(error.contains("rolled back"), "{error}");
    assert_eq!(editor.rows(&all).await, 3);

    // A statement that runs out of time.
    if let Some(slow) = slow {
        editor.run(begin).await;
        // The transaction is still there while its `COMMIT` waits.
        let ((stuck, _), (late, _)) = tokio::join!(editor.send(slow, 2_000), async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            editor.send("COMMIT", 300).await
        });
        assert!(stuck.error.is_some() && late.error.is_some());
        assert_eq!(late.transaction_active, Some(true));
        editor.run("ROLLBACK").await;
        editor.run(begin).await;
        editor.run(&insert(6)).await;
        let (late, _) = editor.send(slow, 300).await;
        assert!(late.error.unwrap().contains("timed out"));
        editor.run("ROLLBACK").await;
        let (late, _) = editor
            .send(&format!("{begin}; {}; {slow}; COMMIT", insert(7)), 300)
            .await;
        assert!(late.error.unwrap().contains("timed out"));
        for _ in 0..12 {
            assert_eq!(editor.rows(&all).await, 3);
        }
    }
    editor.run(&format!("DROP TABLE {table}")).await;
}

/// What a script creates for its session is there until its end, and only then.
async fn a_script_has_its_session(editor: &Editor, script: &str, outside: &str) {
    for _ in 0..3 {
        editor.run(script).await;
    }
    editor.fail(outside).await;
}

async fn the_server_refuses_writes(config: ConnectionConfig, service: Option<Service>) {
    let Some(editor) = Editor::open(&config, service).await.unwrap() else {
        return;
    };
    let table = unique_name("ro");
    let insert = format!("INSERT INTO {table} VALUES (2)");
    let all = format!("SELECT * FROM {table}");
    editor.run(&format!("CREATE TABLE {table} (id INT)")).await;
    editor.run(&format!("INSERT INTO {table} VALUES (1)")).await;

    let read_only = ConnectionConfig {
        read_only: true,
        ..config
    };
    let reader = Editor::open(&read_only, service).await.unwrap().unwrap();
    let driver = reader.driver().await;
    let session = reader.session;
    let write = async || driver.execute(session, &insert, QueryId::new()).await;
    for _ in 0..12 {
        write().await.expect_err("the write must be refused");
        assert_eq!(reader.rows(&all).await, 1);
    }
    driver.begin_transaction(session).await.unwrap();
    assert_eq!(reader.rows(&all).await, 1);
    write().await.expect_err("in a transaction too");
    driver.rollback(session).await.unwrap();

    let begin = match driver.driver_id() {
        "sqlserver" => "BEGIN TRANSACTION",
        _ => "BEGIN",
    };
    for around in [("", ""), (begin, "COMMIT")] {
        let query_id = QueryId::new();
        let send = async |sql: &str| driver.execute(session, sql, query_id).await;
        assert!(
            driver
                .pin_connection(session, None, query_id)
                .await
                .unwrap()
        );
        if !around.0.is_empty() {
            send(around.0).await.unwrap();
        }
        send(&all).await.unwrap();
        send(&insert).await.expect_err("in a script too");
        if !around.1.is_empty() {
            let _ = send(around.1).await;
        }
        driver.release_connection(session, query_id).await.unwrap();
        assert_eq!(reader.rows(&all).await, 1);
    }

    // The setting of the connection can change while it is open.
    driver.set_read_only(session, false).await;
    for _ in 0..12 {
        write().await.unwrap();
    }
    driver.set_read_only(session, true).await;
    write().await.expect_err("read-only again");
    assert_eq!(reader.rows(&all).await, 13);
    editor.run(&format!("DROP TABLE {table}")).await;
}

/// On a session whose only connection runs the statement to cancel.
async fn cancel_does_not_wait(editor: &Editor, slow: &str) {
    let started = std::time::Instant::now();
    let (late, _) = editor.send(slow, 300).await;
    assert!(late.error.unwrap().contains("timed out"));
    assert!(started.elapsed().as_secs() < 4, "{:?}", started.elapsed());
}

fn single_connection(config: &ConnectionConfig) -> ConnectionConfig {
    ConnectionConfig {
        pool_max_connections: Some(1),
        pool_min_connections: Some(0),
        pool_acquire_timeout_secs: Some(5),
        ..config.clone()
    }
}

/// PostgreSQL then refuses everything, except what ends the transaction or goes
/// back to a savepoint.
async fn a_failed_transaction_can_go_back(editor: &Editor) {
    let table = unique_name("back");
    let insert = |value: i32| format!("INSERT INTO {table} VALUES ({value})");
    editor.run(&format!("CREATE TABLE {table} (a INT)")).await;
    editor.run("BEGIN").await;
    editor
        .run("/* first */ SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .await;
    editor.run(&insert(1)).await;
    editor.run("SAVEPOINT here").await;
    let error = editor.fail("SELECT absent").await;
    assert!(error.contains("absent"), "{error}");
    let error = editor.fail("SELECT 1").await;
    assert!(error.contains("aborted"), "{error}");
    editor.run("ROLLBACK TO SAVEPOINT here").await;
    editor.run(&insert(2)).await;
    editor.run("COMMIT").await;
    assert_eq!(editor.rows(&format!("SELECT * FROM {table}")).await, 2);

    // A script that goes on after an error, as an import can.
    let driver = editor.driver().await;
    let script = Script::start(driver, editor.session, None, QueryId::new())
        .await
        .unwrap();
    let blocks = [
        ("BEGIN", true),
        (&*insert(3), true),
        ("SELECT absent", false),
        ("COMMIT", false),
        ("BEGIN", true),
        (&*insert(4), true),
        ("SELECT absent", false),
        ("ROLLBACK", true),
        ("BEGIN", true),
        (&*insert(5), true),
        ("COMMIT", true),
    ];
    for (statement, is_ok) in blocks {
        let result = script.run(None, statement).await;
        assert_eq!(result.is_ok(), is_ok, "{statement}: {result:?}");
    }
    script.finish().await.unwrap();
    assert_eq!(editor.rows(&format!("SELECT * FROM {table}")).await, 3);
    editor.run(&format!("DROP TABLE {table}")).await;
}

#[tokio::test]
async fn postgres_editor_sessions() -> EngineResult<()> {
    let config = postgres_config();
    let Some(editor) = Editor::open(&config, Some(Service::Postgres)).await? else {
        return Ok(());
    };
    transactions_hold(&editor, Some("SELECT pg_sleep(20)")).await;
    let script = "CREATE TEMP TABLE kept(a int); SET statement_timeout = '7s'; \
        INSERT INTO kept VALUES (1); SELECT * FROM kept";
    a_script_has_its_session(&editor, script, "SELECT * FROM kept").await;

    let begun = editor.run("BEGIN ISOLATION LEVEL SERIALIZABLE").await;
    assert_eq!(begun.transaction_active, Some(true));
    let driver = editor.driver().await;
    let level = driver
        .execute(editor.session, "SHOW transaction_isolation", QueryId::new())
        .await?;
    assert!(matches!(&level.rows[0].values[0], Value::Text(level) if level == "serializable"));
    editor.run("ROLLBACK").await;
    a_failed_transaction_can_go_back(&editor).await;

    let single = single_connection(&config);
    let editor = Editor::open(&single, Some(Service::Postgres))
        .await?
        .unwrap();
    transactions_hold(&editor, None).await;

    the_server_refuses_writes(config.clone(), Some(Service::Postgres)).await;
    let read_only = ConnectionConfig {
        read_only: true,
        ..config.clone()
    };
    let reader = Editor::open(&read_only, Some(Service::Postgres))
        .await?
        .unwrap();
    let (kept, _) = reader
        .send("SET work_mem = '7MB'; SHOW work_mem", 20_000)
        .await;
    let shown = &kept.extra_results[0].rows[0].values[0];
    assert!(matches!(shown, Value::Text(value) if value == "7MB"));
    // A function that writes looks like any other read.
    let editor = Editor::open(&config, Some(Service::Postgres))
        .await?
        .unwrap();
    let name = unique_name("writer");
    editor.run(&format!("CREATE TABLE {name}(a int)")).await;
    editor
        .run(&format!(
            "CREATE FUNCTION f_{name}() RETURNS int LANGUAGE sql AS $$ INSERT INTO {name} VALUES (1) RETURNING a $$"
        ))
        .await;
    let read_only = ConnectionConfig {
        read_only: true,
        ..config
    };
    let reader = Editor::open(&read_only, Some(Service::Postgres))
        .await?
        .unwrap();
    let call = format!("SELECT f_{name}()");
    for sql in [
        call.clone(),
        format!("SELECT 1; {call}"),
        format!("BEGIN; {call}; COMMIT"),
        format!("SELECT set_config('default_transaction_read_only', 'off', false); {call}"),
    ] {
        let error = reader.fail(&sql).await;
        assert!(error.contains("read-only transaction"), "{sql}: {error}");
    }
    let single = Editor::open(&single_connection(&read_only), Some(Service::Postgres))
        .await?
        .unwrap();
    cancel_does_not_wait(&single, "SELECT pg_sleep(20)").await;
    editor
        .run(&format!("DROP TABLE {name}; DROP FUNCTION f_{name}()"))
        .await;
    Ok(())
}

#[tokio::test]
async fn mysql_editor_sessions() -> EngineResult<()> {
    for (config, service) in [
        (mysql_config(), Service::MySql),
        (mariadb_config(), Service::MariaDb),
    ] {
        let Some(mut editor) = Editor::open(&config, Some(service)).await? else {
            continue;
        };
        editor.namespace = config.database.as_deref().map(Namespace::new);
        transactions_hold(&editor, Some("SELECT SLEEP(20)")).await;
        let script = "SET @kept = 4; CREATE TEMPORARY TABLE kept(a int); \
            INSERT INTO kept VALUES (@kept); SELECT * FROM kept";
        a_script_has_its_session(&editor, script, "SELECT * FROM kept").await;
        let table = unique_name("own");
        let own = async |sql: &str| editor.send(&sql.replace("$t", &table), 20_000).await.0;
        assert!(own("CREATE TABLE $t(a int) ENGINE = InnoDB").await.success);
        let told =
            own("INSERT INTO $t VALUES (7), (8), (9); SELECT ROW_COUNT(); DELETE FROM $t").await;
        assert!(told.success, "{:?}", told.error);
        let written = &told.extra_results[0].rows[0].values[0];
        assert!(matches!(written, Value::Int(3)), "{written:?}");
        let lost = own("SET autocommit = 0; INSERT INTO $t VALUES (1)").await;
        assert!(lost.error.unwrap().contains("without COMMIT"));
        for kept in [
            "SET autocommit = 0; INSERT INTO $t VALUES (1); COMMIT",
            "START TRANSACTION; INSERT INTO $t VALUES (2); CREATE TABLE $t_2(a int)",
            "SET autocommit = 0; INSERT INTO $t VALUES (3); SET autocommit = 1",
        ] {
            let kept = own(kept).await;
            assert!(kept.success, "{:?}", kept.error);
        }
        assert_eq!(editor.rows(&format!("SELECT * FROM {table}")).await, 3);
        assert!(own("DROP TABLE $t; DROP TABLE $t_2").await.success);

        let single = single_connection(&config);
        let editor = Editor::open(&single, Some(service)).await?.unwrap();
        transactions_hold(&editor, None).await;
        cancel_does_not_wait(&editor, "SELECT SLEEP(20)").await;
        let read_only = ConnectionConfig {
            read_only: true,
            ..config.clone()
        };
        let reader = Editor::open(&read_only, Some(service)).await?.unwrap();
        let (kept, _) = reader.send("SET @kept = 5; SELECT @kept", 20_000).await;
        let shown = &kept.extra_results[0].rows[0].values[0];
        assert!(matches!(shown, Value::Int(5)), "{shown:?}");
        the_server_refuses_writes(config, Some(service)).await;
    }
    Ok(())
}

#[tokio::test]
async fn sqlserver_editor_sessions() -> EngineResult<()> {
    let Some(editor) = Editor::open(&sqlserver_config(), Some(Service::SqlServer)).await? else {
        return Ok(());
    };
    transactions_hold(&editor, Some("WAITFOR DELAY '00:00:20'")).await;
    let script = "CREATE TABLE #kept(a int); INSERT INTO #kept VALUES (1)\nGO\nSELECT * FROM #kept";
    a_script_has_its_session(&editor, script, "SELECT * FROM #kept").await;
    let (_, rows) = editor
        .send("DECLARE @n INT = 3; SELECT @n AS n;\nGO\n", 20_000)
        .await;
    assert_eq!(rows, 1);
    // The parser of the client does not see this transaction.
    let error = editor
        .fail("BEGIN TRY BEGIN TRAN; END TRY BEGIN CATCH END CATCH\nGO\nSELECT 1")
        .await;
    assert!(error.contains("without COMMIT"), "{error}");

    // Nor the end of the one of the session.
    let table = unique_name("tran");
    editor.run(&format!("CREATE TABLE {table}(a int)")).await;
    editor.run("BEGIN TRANSACTION").await;
    let insert = format!("INSERT INTO {table} VALUES (1)");
    editor.run(&insert).await;
    let ended = editor.run("IF 1 = 1 ROLLBACK TRAN").await;
    assert_eq!(ended.transaction_active, Some(false));
    editor.run(&insert).await;
    // A batch in one piece, on a connection that others use.
    let error = editor.fail(&format!("IF 1 = 1 BEGIN TRAN\n{insert}")).await;
    assert!(error.contains("without COMMIT"), "{error}");
    for _ in 0..4 {
        let rows = editor.rows(&format!("SELECT * FROM {table}")).await;
        assert_eq!(rows, 1);
    }
    editor.run(&format!("DROP TABLE {table}")).await;
    let single = single_connection(&sqlserver_config());
    let editor = Editor::open(&single, Some(Service::SqlServer))
        .await?
        .unwrap();
    cancel_does_not_wait(&editor, "WAITFOR DELAY '00:00:20'").await;
    Ok(())
}

#[tokio::test]
async fn sqlite_editor_sessions() -> EngineResult<()> {
    let path = embedded_path("editor", "db");
    let config = embedded_config("sqlite", &path);
    let editor = Editor::open(&config, None).await?.unwrap();
    transactions_hold(&editor, None).await;
    let script = "CREATE TEMP TABLE kept(a int); INSERT INTO kept VALUES (1); SELECT * FROM kept";
    a_script_has_its_session(&editor, script, "SELECT * FROM kept").await;
    let single = Editor::open(&single_connection(&config), None)
        .await?
        .unwrap();
    transactions_hold(&single, None).await;
    the_server_refuses_writes(config, None).await;
    let _ = std::fs::remove_file(path);
    Ok(())
}

#[tokio::test]
async fn duckdb_editor_sessions() -> EngineResult<()> {
    let path = embedded_path("editor", "duckdb");
    let editor = Editor::open(&embedded_config("duckdb", &path), None)
        .await?
        .unwrap();
    transactions_hold(&editor, None).await;
    let _ = std::fs::remove_file(path);
    Ok(())
}
