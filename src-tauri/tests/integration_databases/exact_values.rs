// SPDX-License-Identifier: Apache-2.0

//! A value is shown as the server holds it, and finds its row again when it is
//! sent back.

use super::row_writes::{count, row, run, through_the_interface};
use super::*;
use qore_core::types::{ColumnFilter, CountMode, FilterOperator};
use std::time::Instant;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// `literal` has to mean the same whatever the settings of the session.
async fn values_survive(
    driver: &dyn DataEngine,
    session: SessionId,
    namespace: &Namespace,
    cases: &[(&str, &str, Value)],
) {
    for (data_type, literal, expected) in cases {
        let case = format!("{} {data_type} {literal}", driver.driver_id());
        let table = unique_name("exact");
        let create = format!("CREATE TABLE {table} (id INT PRIMARY KEY, v {data_type})");
        run(driver, session, &create).await;
        let insert = format!("INSERT INTO {table} VALUES (1, {literal}), (2, NULL)");
        run(driver, session, &insert).await;

        let options = |filters| TableQueryOptions {
            page_size: Some(10),
            sort_column: Some("id".into()),
            filters,
            ..Default::default()
        };
        let page = driver
            .query_table(session, namespace, &table, options(None))
            .await
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        let shown = page.result.rows[0].values[1].clone();
        assert_eq!(format!("{shown:?}"), format!("{expected:?}"), "{case}");
        assert!(matches!(page.result.rows[1].values[1], Value::Null));

        let shown = through_the_interface(&shown);
        let filter = ColumnFilter {
            column: "v".into(),
            operator: FilterOperator::Eq,
            value: shown.clone(),
            options: Default::default(),
        };
        let found = driver
            .query_table(session, namespace, &table, options(Some(vec![filter])))
            .await
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(found.result.rows.len(), 1, "{case}");

        let (key, data) = (row(&[("id", Value::Int(2))]), row(&[("v", shown)]));
        driver
            .update_row(session, namespace, &table, &key, &data)
            .await
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        let same = format!("{table} a JOIN {table} b ON a.v = b.v WHERE a.id = 1 AND b.id = 2");
        assert_eq!(count(driver, session, &same).await, 1, "{case}");
        run(driver, session, &format!("DROP TABLE {table}")).await;
    }
}

#[tokio::test]
async fn mysql_values_are_exact() -> EngineResult<()> {
    let connected = connect_mysql().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::MySql, "exact values")?
    {
        mysql_values(driver.as_ref(), session, config).await?;
    }
    let connected = connect_mariadb().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::MariaDb, "exact values")?
    {
        mysql_values(driver.as_ref(), session, config).await?;
    }
    Ok(())
}

async fn mysql_values(
    driver: &dyn DataEngine,
    session: SessionId,
    config: ConnectionConfig,
) -> EngineResult<()> {
    let namespace = Namespace::new(config.database.unwrap());
    let long = "-12345678901234567890123456789012345.123456789012345678901234567890";
    let cases = [
        ("DECIMAL(65,30)", long, text(long)),
        ("DECIMAL(10,2)", "12.50", Value::Float(12.5)),
        (
            "BIGINT UNSIGNED",
            "18446744073709551615",
            text("18446744073709551615"),
        ),
        (
            "BIT(64)",
            "18446744073709551615",
            text("18446744073709551615"),
        ),
        ("TIME", "'-12:34:56'", text("-12:34:56")),
        ("TIME", "'838:59:59'", text("838:59:59")),
        ("TIME(6)", "'-00:00:00.000100'", text("-00:00:00.000100")),
        ("TINYINT(1)", "5", Value::Int(5)),
        ("TINYINT(1)", "-1", Value::Int(-1)),
        ("TINYINT(1)", "1", Value::Bool(true)),
        ("VARCHAR(20) COLLATE utf8mb4_bin", "'é'", text("é")),
        (
            "CHAR(3) CHARACTER SET ascii COLLATE ascii_bin",
            "'abc'",
            text("abc"),
        ),
        ("ENUM('a', 'b') COLLATE utf8mb4_bin", "'b'", text("b")),
        ("VARBINARY(3)", "X'00FF10'", Value::Bytes(vec![0, 255, 16])),
    ];
    values_survive(driver, session, &namespace, &cases).await;

    let table = unique_name("exact");
    run(
        driver,
        session,
        &format!("CREATE TABLE {table} (v TEXT COLLATE utf8mb4_bin)"),
    )
    .await;
    run(
        driver,
        session,
        &format!("INSERT INTO {table} VALUES ('a')"),
    )
    .await;
    let read = format!("SELECT v FROM {table}");
    let read = driver.execute(session, &read, QueryId::new()).await?;
    assert_eq!(read.columns[0].data_type, "TEXT");
    let shown = driver
        .execute(session, "SHOW TABLES", QueryId::new())
        .await?;
    assert!(matches!(
        shown.rows.first().unwrap().values[0],
        Value::Text(_)
    ));
    run(driver, session, &format!("DROP TABLE {table}")).await;
    driver.disconnect(session).await
}

async fn login(
    driver: &SqlServerDriver,
    admin: SessionId,
    language: &str,
    grant: &str,
) -> (ConnectionConfig, String) {
    let name = unique_name("login");
    for sql in [
        format!(
            "CREATE LOGIN {name} WITH PASSWORD = 'Qore_{name}!1', DEFAULT_LANGUAGE = {language}, \
             CHECK_POLICY = OFF"
        ),
        format!("CREATE USER {name} FOR LOGIN {name}"),
        grant.replace("$name", &name),
    ] {
        run(driver, admin, &sql).await;
    }
    let config = ConnectionConfig {
        username: name.clone(),
        password: format!("Qore_{name}!1"),
        ..sqlserver_config()
    };
    (config, name)
}

async fn drop_login(driver: &SqlServerDriver, admin: SessionId, name: &str) {
    run(driver, admin, &format!("DROP USER {name}")).await;
    // Refused for a moment after its last connection.
    for _ in 0..20 {
        let drop = format!("DROP LOGIN {name}");
        if driver.execute(admin, &drop, QueryId::new()).await.is_ok() {
            return;
        }
        sleep(Duration::from_millis(250)).await;
    }
}

/// Its logins write the day before the month.
#[tokio::test]
async fn sqlserver_values_are_exact() -> EngineResult<()> {
    let Some((driver, admin, _)) = connect_or_skip(
        connect_sqlserver().await,
        Service::SqlServer,
        "exact values",
    )?
    else {
        return Ok(());
    };
    let grant = "ALTER SERVER ROLE sysadmin ADD MEMBER $name";
    let (config, name) = login(&driver, admin, "French", grant).await;
    let session = driver.connect(&config).await?;
    let namespace = Namespace::with_schema(config.database.unwrap(), "dbo");
    let engine: &dyn DataEngine = driver.as_ref();
    let digits = "-9007199254740993.1234";
    let cases = [
        ("DECIMAL(20,4)", digits, text(digits)),
        (
            "DECIMAL(38,0)",
            "99999999999999999999999999999999999999",
            text("99999999999999999999999999999999999999"),
        ),
        ("DECIMAL(5,3)", "-0.125", Value::Float(-0.125)),
        (
            "MONEY",
            "922337203685477.5807",
            text("922337203685477.5807"),
        ),
        (
            "DATETIME",
            "'20240305 10:20:30.997'",
            text("2024-03-05 10:20:30.997"),
        ),
        ("DATETIME", "'20240325'", text("2024-03-25 00:00:00")),
        (
            "SMALLDATETIME",
            "'20240305 10:20:00'",
            text("2024-03-05 10:20:00"),
        ),
        ("DATE", "'20240305'", text("2024-03-05")),
        (
            "DATETIME2",
            "'2024-03-05T10:20:30.1234567'",
            text("2024-03-05 10:20:30.1234567"),
        ),
        ("TIME", "'10:20:30.0000001'", text("10:20:30.0000001")),
        (
            "DATETIMEOFFSET",
            "'2024-07-01T12:00:00.1234567-04:00'",
            text("2024-07-01T12:00:00.1234567-04:00"),
        ),
        ("HIERARCHYID", "'/1/2/'", text("/1/2/")),
        ("SQL_VARIANT", "CAST(N'é' AS NVARCHAR(9))", text("é")),
        ("NVARCHAR(20)", "N'2024-03-05'", text("2024-03-05")),
        ("NVARCHAR(20)", "N'日本'", text("日本")),
    ];
    values_survive(engine, session, &namespace, &cases).await;

    // Neither can be compared.
    let table = unique_name("exact");
    let place = "geography::STGeomFromText('POINT(2.35 48.85)', 4326)";
    for sql in [
        format!("CREATE TABLE {table} (id INT PRIMARY KEY, g GEOGRAPHY, v SQL_VARIANT)"),
        format!("INSERT INTO {table} VALUES (1, {place}, 0x00FF)"),
        format!("INSERT INTO {table} VALUES (2, NULL, CAST('20240305 10:20:30.5' AS DATETIME))"),
        format!("INSERT INTO {table} VALUES (3, NULL, 12.5)"),
    ] {
        run(engine, session, &sql).await;
    }
    let mut options = TableQueryOptions {
        page_size: Some(10),
        sort_column: Some("id".into()),
        search: Some("日本".into()),
        ..Default::default()
    };
    let found = engine
        .query_table(session, &namespace, &table, options.clone())
        .await?;
    assert!(found.result.rows.is_empty());
    options.search = None;
    let page = engine
        .query_table(session, &namespace, &table, options)
        .await?;
    let shown = |row: usize, column: usize| page.result.rows[row].values[column].as_text();
    assert_eq!(shown(0, 1), Some("POINT (2.35 48.85)"));
    assert_eq!(shown(0, 2), Some("0x00FF"));
    assert_eq!(shown(1, 2), Some("2024-03-05 10:20:30.500"));
    assert_eq!(shown(2, 2), Some("12.5"));

    // In the editor, an error rather than no answer, and the session goes on.
    for sql in [
        "SELECT SERVERPROPERTY('ProductVersion')".to_string(),
        format!("SELECT g FROM {table}"),
    ] {
        let error = engine
            .execute(session, &sql, QueryId::new())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("CAST"), "{error}");
    }
    assert_eq!(count(engine, session, &table).await, 3);
    run(engine, session, &format!("DROP TABLE {table}")).await;
    driver.disconnect(session).await?;
    drop_login(&driver, admin, &name).await;
    driver.disconnect(admin).await
}

/// A login without the right to `KILL`, and statements that do not wait for
/// their client.
#[tokio::test]
async fn sqlserver_stops_what_nobody_waits_for() -> EngineResult<()> {
    let Some((driver, admin, _)) = connect_or_skip(
        connect_sqlserver().await,
        Service::SqlServer,
        "statements stop",
    )?
    else {
        return Ok(());
    };
    let table = unique_name("late");
    run(
        driver.as_ref(),
        admin,
        &format!("CREATE TABLE {table} (n INT)"),
    )
    .await;
    let grant = format!("GRANT SELECT, INSERT ON {table} TO $name");
    let (config, name) = login(&driver, admin, "English", &grant).await;
    let session = driver.connect(&config).await?;
    let insert = format!("INSERT INTO {table} VALUES (1)");
    let busy = format!("DECLARE @i BIGINT = 0; WHILE @i < 40000000 SET @i += 1; {insert}");
    let crossed =
        "SELECT COUNT_BIG(*) FROM sys.all_columns a, sys.all_columns b, sys.all_columns c";
    let running = format!(
        "sys.dm_exec_requests r JOIN sys.dm_exec_sessions s ON s.session_id = r.session_id \
         WHERE s.login_name = '{name}'"
    );
    for sql in [
        format!("WAITFOR DELAY '00:00:04'; {insert}"),
        busy,
        crossed.to_string(),
    ] {
        for is_cancelled in [false, true] {
            let started = Instant::now();
            let query_id = QueryId::new();
            let statement = driver.execute(session, &sql, query_id);
            if is_cancelled {
                let cancel = async {
                    sleep(Duration::from_millis(500)).await;
                    driver.cancel(session, Some(query_id)).await
                };
                let (result, cancelled) = tokio::join!(statement, cancel);
                cancelled?;
                result.expect_err("it was cancelled");
            } else {
                timeout(Duration::from_millis(500), statement)
                    .await
                    .expect_err("it is slow");
            }
            // The next one does not wait for it.
            run(driver.as_ref(), session, "SELECT 1").await;
            assert!(started.elapsed() < Duration::from_secs(3), "{sql}");
            let is_stopped = async {
                while count(driver.as_ref(), admin, &running).await > 0 {
                    sleep(Duration::from_millis(100)).await;
                }
            };
            timeout(Duration::from_secs(3), is_stopped)
                .await
                .unwrap_or_else(|_| panic!("still running: {sql}"));
        }
    }
    sleep(Duration::from_secs(4)).await;
    assert_eq!(count(driver.as_ref(), admin, &table).await, 0);

    driver.disconnect(session).await?;
    drop_login(&driver, admin, &name).await;
    run(driver.as_ref(), admin, &format!("DROP TABLE {table}")).await;
    driver.disconnect(admin).await
}

#[tokio::test]
async fn sqlserver_says_at_once_that_it_cannot_connect() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let config = ConnectionConfig {
        port,
        ..sqlserver_config()
    };
    let started = Instant::now();
    let connected = SqlServerDriver::new().connect(&config).await;
    let error = connected.expect_err("nothing listens there").to_string();
    assert!(error.contains(&format!(":{port} - ")), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// Neither a filter that does not fit its column nor a cancelled count may cost
/// the user what is not committed yet.
#[tokio::test]
async fn sqlserver_merge_returns_its_rows() -> EngineResult<()> {
    let Some((driver, session, _)) =
        connect_or_skip(connect_sqlserver().await, Service::SqlServer, "merge")?
    else {
        return Ok(());
    };
    let table = unique_name("merged");
    run(
        driver.as_ref(),
        session,
        &format!("CREATE TABLE {table} (id INT)"),
    )
    .await;
    // The split of a script leaves the semicolon out.
    let merge = format!(
        "MERGE {table} AS t USING (SELECT 1 AS id) AS s ON t.id = s.id \
         WHEN NOT MATCHED THEN INSERT VALUES (s.id) OUTPUT $action, inserted.id"
    );
    let result = driver.execute(session, &merge, QueryId::new()).await?;
    let [Value::Text(action), Value::Int(1)] = result.rows[0].values.as_slice() else {
        panic!("{:?}", result.rows[0].values);
    };
    assert_eq!(action, "INSERT");
    let update = format!("UPDATE {table} SET id = 2 OUTPUT deleted.id, inserted.id");
    let result = driver.execute(session, &update, QueryId::new()).await?;
    assert_eq!(result.rows[0].values, [Value::Int(1), Value::Int(2)]);
    assert_eq!(result.affected_rows, Some(1));
    run(driver.as_ref(), session, &format!("DROP TABLE {table}")).await;
    driver.disconnect(session).await
}

#[tokio::test]
async fn sqlserver_grid_spares_the_transaction() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_sqlserver().await,
        Service::SqlServer,
        "grid transaction",
    )?
    else {
        return Ok(());
    };
    let driver: &dyn DataEngine = driver.as_ref();
    let namespace = Namespace::with_schema(config.database.unwrap(), "dbo");
    let (table, new, wide) = (unique_name("grid"), unique_name("new"), unique_name("wide"));
    for sql in [
        format!("CREATE TABLE {table} (id INT PRIMARY KEY, code VARCHAR(10))"),
        format!(
            "CREATE VIEW {wide} AS SELECT 1 AS id \
             FROM sys.all_columns a, sys.all_columns b, sys.all_columns c"
        ),
    ] {
        run(driver, session, &sql).await;
    }
    driver.begin_transaction(session).await?;
    run(
        driver,
        session,
        &format!("INSERT INTO {table} VALUES (1, 'a'), (2, '7')"),
    )
    .await;
    run(
        driver,
        session,
        &format!("CREATE TABLE {new} (id INT PRIMARY KEY)"),
    )
    .await;
    run(driver, session, &format!("INSERT INTO {new} VALUES (1)")).await;

    let options = |column: &str, value| TableQueryOptions {
        page_size: Some(10),
        filters: Some(vec![ColumnFilter {
            column: column.into(),
            operator: FilterOperator::Eq,
            value,
            options: Default::default(),
        }]),
        count_mode: Some(CountMode::Exact),
        ..Default::default()
    };
    for (name, value, found) in [(&table, 2, 1), (&table, 3, 0), (&new, 1, 1)] {
        let page = driver
            .query_table(session, &namespace, name, options("id", Value::Int(value)))
            .await?;
        assert_eq!(page.result.rows.len(), found);
        assert_eq!(page.total_rows, Some(found as u64));
    }
    for (column, value) in [("id", text("abc")), ("code", Value::Int(7))] {
        for count_mode in [CountMode::Exact, CountMode::None] {
            let mut wrong = options(column, value.clone());
            wrong.count_mode = Some(count_mode);
            let error = driver.query_table(session, &namespace, &table, wrong).await;
            assert!(!error.unwrap_err().to_string().contains("no longer open"));
        }
    }

    let query_id = QueryId::new();
    let count_all = TableQueryOptions {
        page_size: Some(1),
        count_mode: Some(CountMode::Exact),
        query_id: Some(query_id),
        ..Default::default()
    };
    let (counted, cancelled) = tokio::join!(
        driver.query_table(session, &namespace, &wide, count_all),
        async {
            sleep(Duration::from_millis(500)).await;
            driver.cancel(session, Some(query_id)).await
        }
    );
    cancelled?;
    counted.expect_err("it was cancelled");

    assert_eq!(count(driver, session, &table).await, 2);
    let settings = "SELECT CAST(transaction_isolation_level AS INT), lock_timeout \
                    FROM sys.dm_exec_sessions WHERE session_id = @@SPID";
    driver.rollback(session).await?;
    for _ in 0..3 {
        let kept = driver.execute(session, settings, QueryId::new()).await?;
        assert_eq!(format!("{:?}", kept.rows[0].values), "[Int(2), Int(-1)]");
    }
    assert_eq!(count(driver, session, &table).await, 0);

    // What ends the transaction says so.
    driver.begin_transaction(session).await?;
    let unreadable = "SELECT SERVERPROPERTY('ProductVersion')";
    let error = driver.execute(session, unreadable, QueryId::new()).await;
    assert!(error.unwrap_err().to_string().contains("no longer open"));
    let insert = format!("INSERT INTO {table} VALUES (9, 'z')");
    assert!(
        driver
            .execute(session, &insert, QueryId::new())
            .await
            .is_err()
    );
    driver.rollback(session).await?;
    assert_eq!(count(driver, session, &table).await, 0);

    // A table of the transaction can only be counted inside it.
    driver.begin_transaction(session).await?;
    run(driver, session, &format!("CREATE TABLE {new} (id INT)")).await;
    run(driver, session, &format!("INSERT INTO {new} VALUES (1)")).await;
    let wrong = options("id", text("abc"));
    let error = driver.query_table(session, &namespace, &new, wrong).await;
    assert!(error.unwrap_err().to_string().contains("no longer open"));
    driver.rollback(session).await.ok();

    run(driver, session, &format!("DROP VIEW {wide}")).await;
    run(driver, session, &format!("DROP TABLE {table}")).await;
    driver.disconnect(session).await
}

/// `TWFu` is a text, and what the bytes of `Man` are shown as.
#[tokio::test]
async fn sqlite_tells_a_text_from_the_bytes_it_could_stand_for() -> EngineResult<()> {
    let file = tempfile::NamedTempFile::new().unwrap();
    let driver = SqliteDriver::new();
    let config = ConnectionConfig {
        driver: "sqlite".into(),
        host: file.path().to_str().unwrap().into(),
        ..Default::default()
    };
    let session = driver.connect(&config).await?;
    let namespace = Namespace::new("main");
    for (table, column) in [
        ("texts", "TEXT"),
        ("bytes", "BLOB"),
        ("fixed", "BINARY(16)"),
    ] {
        run(
            &driver,
            session,
            &format!("CREATE TABLE {table} (id {column} PRIMARY KEY)"),
        )
        .await;
        run(
            &driver,
            session,
            &format!("INSERT INTO {table} VALUES ('TWFu'), ('Man')"),
        )
        .await;
        let key = row(&[("id", text("TWFu"))]);
        let deleted = driver.delete_row(session, &namespace, table, &key).await?;
        assert_eq!(deleted.affected_rows, Some(1), "{table}");
    }
    for table in ["texts", "fixed"] {
        let kept = format!("{table} WHERE id = 'Man'");
        assert_eq!(count(&driver, session, &kept).await, 1, "{table}");
    }
    let uuid = "0123456789abcdef0123456789abcdef";
    let new = row(&[("id", text(uuid))]);
    driver
        .insert_row(session, &namespace, "fixed", &new)
        .await?;
    let kept = format!("fixed WHERE id = '{uuid}'");
    assert_eq!(count(&driver, session, &kept).await, 1);
    assert_eq!(count(&driver, session, "bytes WHERE id = 'TWFu'").await, 1);
    driver.disconnect(session).await
}
