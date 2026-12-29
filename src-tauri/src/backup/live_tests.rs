// SPDX-License-Identifier: Apache-2.0

//! Round trips with the real tools on real servers. They need servers and
//! clients of matching versions, so they only run on request:
//! `QOREDB_TEST_BACKUP_REQUIRED=true`, with the `QOREDB_TEST_PG_*` and
//! `QOREDB_TEST_MYSQL_*` and `QOREDB_TEST_MONGO_*` variables of `tests/integration_databases.rs`.

use std::path::Path;
use std::sync::Arc;

use qore_core::DriverRegistry;
use qore_core::types::{ConnectionConfig, ProxyConfig, ProxyType, QueryId};
use qore_drivers::SessionManager;
use qore_drivers::drivers::{
    mongodb::MongoDriver, mysql::MySqlDriver, postgres::PostgresDriver, sqlite::SqliteDriver,
};
use qore_drivers::session_manager::open_network_path;

use super::runner::{ActiveBackups, EventSink};
use super::*;

struct PrintSink;

impl EventSink for PrintSink {
    fn emit(&self, _: &str, event: BackupEvent) {
        if let BackupEvent::Log { stream, line } = event {
            eprintln!("[{stream}] {line}");
        }
    }
}

fn requested() -> bool {
    let requested = std::env::var("QOREDB_TEST_BACKUP_REQUIRED").is_ok_and(|v| v == "true");
    if !requested {
        eprintln!("skipped: set QOREDB_TEST_BACKUP_REQUIRED=true to run it");
    }
    requested
}

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn server(driver: &str) -> ConnectionConfig {
    let (prefix, port) = match driver {
        "postgres" => ("QOREDB_TEST_PG", "54321"),
        "mongodb" => ("QOREDB_TEST_MONGO", "27017"),
        _ => ("QOREDB_TEST_MYSQL", "3306"),
    };
    ConnectionConfig {
        driver: driver.into(),
        host: env(&format!("{prefix}_HOST"), "127.0.0.1"),
        port: env(&format!("{prefix}_PORT"), port).parse().unwrap(),
        username: env(&format!("{prefix}_USER"), "qoredb"),
        password: env(&format!("{prefix}_PASSWORD"), "qoredb_test"),
        database: Some(env(&format!("{prefix}_DB"), "testdb")),
        ..Default::default()
    }
}

async fn query(config: &ConnectionConfig, statements: &[&str]) -> String {
    let mut registry = DriverRegistry::new();
    registry.register(Arc::new(MongoDriver::new()));
    registry.register(Arc::new(MySqlDriver::new()));
    registry.register(Arc::new(PostgresDriver::new()));
    registry.register(Arc::new(SqliteDriver::new()));
    let sessions = SessionManager::new(Arc::new(registry));
    let session = sessions.connect(config.clone()).await.unwrap();
    let driver = sessions.get_driver(session).await.unwrap();
    let mut last = String::new();
    for sql in statements {
        let result = driver.execute(session, sql, QueryId::new()).await;
        last = serde_json::to_string(&result.unwrap().rows).unwrap();
    }
    sessions.disconnect(session).await.unwrap();
    last
}

async fn backup(
    config: &ConnectionConfig,
    tool: BackupTool,
    format: BackupFormat,
    output: &Path,
) -> Result<BackupJobOutcome, String> {
    let (config, _network) = open_network_path(config).await.unwrap();
    let opts = BackupOptions {
        config,
        mode: BackupMode::Full,
        format,
        tables: Vec::new(),
        stored_code: Vec::new(),
        output_path: output.to_path_buf(),
    };
    let binary = detect_tool(tool, &BackupToolPaths::new()).path.unwrap();
    let active = Arc::new(ActiveBackups::new());
    run_backup(binary, tool, opts, Arc::new(PrintSink), active).await
}

async fn restore(
    config: &ConnectionConfig,
    tool: BackupTool,
    format: BackupFormat,
    input: &Path,
) -> Result<BackupJobOutcome, String> {
    let (config, _network) = open_network_path(config).await.unwrap();
    let opts = RestoreOptions {
        config,
        input_path: input.to_path_buf(),
        format,
    };
    let binary = detect_tool(tool, &BackupToolPaths::new()).path.unwrap();
    let active = Arc::new(ActiveBackups::new());
    run_restore(binary, tool, opts, Arc::new(PrintSink), active).await
}

/// An HTTP CONNECT proxy that reaches `config` whatever host it is asked for:
/// a tool that ignored it would look for a host that does not exist.
async fn behind_proxy(config: &ConnectionConfig) -> ConnectionConfig {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let target = (config.host.clone(), config.port);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let target = target.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(client.read_u8().await?);
                }
                let mut server = tokio::net::TcpStream::connect(target).await?;
                client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
                tokio::io::copy_bidirectional(&mut client, &mut server).await
            });
        }
    });
    ConnectionConfig {
        host: "database.invalid".into(),
        port: 1,
        proxy: Some(ProxyConfig {
            proxy_type: ProxyType::HttpConnect,
            host: "127.0.0.1".into(),
            port,
            username: None,
            password: None,
            connect_timeout_secs: 5,
        }),
        ..config.clone()
    }
}

const SEED: [&str; 2] = [
    "CREATE TABLE people (id INT PRIMARY KEY, name VARCHAR(50))",
    "INSERT INTO people VALUES (1, 'Élodie'), (2, 'it''s; -- fine')",
];
const READ: &str = "SELECT name FROM people ORDER BY id";

async fn round_trip(driver: &str, dump: BackupTool, load: BackupTool, format: BackupFormat) {
    let server = server(driver);
    let name = format!("qoredb_backup_{}", uuid::Uuid::new_v4().simple());
    query(&server, &[&format!("CREATE DATABASE {name}")]).await;
    let config = ConnectionConfig {
        database: Some(name.clone()),
        ..server.clone()
    };
    let expected = query(&config, &[SEED[0], SEED[1], READ]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("dump");

    for config in [config.clone(), behind_proxy(&config).await] {
        let made = backup(&config, dump, format, &output).await.unwrap();
        assert!(made.success);
        query(&config, &["DROP TABLE people"]).await;
        let restored = restore(&config, load, format, &output).await.unwrap();
        assert!(restored.success);
        assert_eq!(query(&config, &[READ]).await, expected);
        // The table exists now: a restore that fails must say so.
        let again = restore(&config, load, format, &output).await.unwrap();
        // mysqldump drops the tables it recreates, pg_dump does not.
        assert_eq!(again.success, driver == "mysql");
    }

    let previous = std::fs::read(&output).unwrap();
    let wrong = ConnectionConfig {
        database: Some(format!("{name}_missing")),
        ..config.clone()
    };
    assert!(!backup(&wrong, dump, format, &output).await.unwrap().success);
    assert_eq!(std::fs::read(&output).unwrap(), previous);

    if format == BackupFormat::Sql {
        let broken = dir.path().join("broken.sql");
        std::fs::write(
            &broken,
            "DROP TABLE people;\nSELECT * FROM nowhere;\nCREATE TABLE after_error (id INT);\n",
        )
        .unwrap();
        let outcome = restore(&config, load, format, &broken).await.unwrap();
        assert!(!outcome.success);
        let after = "SELECT count(*) FROM information_schema.tables \
                     WHERE table_name = 'after_error'";
        let never = "SELECT count(*) FROM information_schema.tables WHERE 1 = 0";
        assert_eq!(
            query(&config, &[after]).await,
            query(&config, &[never]).await
        );
    }
    query(&server, &[&format!("DROP DATABASE {name}")]).await;
}

#[tokio::test]
async fn mysql_round_trip() {
    if requested() {
        round_trip(
            "mysql",
            BackupTool::MysqlDump,
            BackupTool::Mysql,
            BackupFormat::Sql,
        )
        .await;
    }
}

/// The account that makes the backup may read the tables alone.
#[tokio::test]
async fn mysql_backup_has_its_routines_and_events() {
    if !requested() {
        return;
    }
    let server = server("mysql");
    let name = format!("qoredb_backup_{}", uuid::Uuid::new_v4().simple());
    query(&server, &[&format!("CREATE DATABASE {name}")]).await;
    let config = ConnectionConfig {
        database: Some(name.clone()),
        ..server.clone()
    };
    let drops = [
        "DROP PROCEDURE one".to_string(),
        "DROP EVENT nightly".to_string(),
    ];
    query(
        &config,
        &[
            SEED[0],
            "CREATE PROCEDURE one() BEGIN SELECT 1; SELECT 2; END",
            "CREATE EVENT nightly ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM people",
        ],
    )
    .await;
    let stored = format!(
        "SELECT (SELECT COUNT(*) FROM information_schema.routines WHERE routine_schema = '{name}') \
         + 10 * (SELECT COUNT(*) FROM information_schema.events WHERE event_schema = '{name}')"
    );
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("dump.sql");
    let (dump, format) = (BackupTool::MysqlDump, BackupFormat::Sql);

    let made = backup(&config, dump, format, &output).await.unwrap();
    assert!(made.success && made.left_out.is_empty(), "{made:?}");
    query(&config, &[&drops[0], &drops[1]]).await;
    let restored = restore(&config, BackupTool::Mysql, format, &output).await;
    assert!(restored.unwrap().success);
    assert!(query(&config, &[&stored]).await.contains("11"));

    // `root` of the test server creates the account.
    let account = ConnectionConfig {
        username: name[name.len() - 20..].to_string(),
        password: "Reader_1!".into(),
        ..config.clone()
    };
    let admin = ConnectionConfig {
        username: env("QOREDB_TEST_MYSQL_ADMIN_USER", &server.username),
        password: env("QOREDB_TEST_MYSQL_ADMIN_PASSWORD", &server.password),
        ..server.clone()
    };
    let user = format!("'{}'@'%'", account.username);
    let grant = format!("GRANT SELECT, LOCK TABLES, SHOW VIEW, TRIGGER ON {name}.* TO {user}");
    let create = format!("CREATE USER {user} IDENTIFIED BY '{}'", account.password);
    query(&admin, &[&create, &grant]).await;
    let made = backup(&account, dump, format, &output).await.unwrap();
    assert!(made.success, "{made:?}");
    assert!(made.left_out.contains(&"events"), "{made:?}");
    query(&admin, &[&format!("DROP USER {user}")]).await;
    query(&server, &[&format!("DROP DATABASE {name}")]).await;
}

#[tokio::test]
async fn postgres_sql_round_trip() {
    if requested() {
        round_trip(
            "postgres",
            BackupTool::PgDump,
            BackupTool::Psql,
            BackupFormat::Sql,
        )
        .await;
    }
}

#[tokio::test]
async fn postgres_custom_round_trip() {
    if requested() {
        round_trip(
            "postgres",
            BackupTool::PgDump,
            BackupTool::PgRestore,
            BackupFormat::PostgresCustom,
        )
        .await;
    }
}

#[tokio::test]
async fn mongodb_round_trip() {
    if !requested() {
        return;
    }
    let name = format!("qoredb_backup_{}", uuid::Uuid::new_v4().simple());
    let config = ConnectionConfig {
        database: Some(name.clone()),
        ..server("mongodb")
    };
    let command = |operation: &str, rest: serde_json::Value| {
        let mut command = serde_json::json!({
            "database": name, "collection": "people", "operation": operation,
        });
        let fields = rest.as_object().unwrap().clone();
        command.as_object_mut().unwrap().extend(fields);
        command.to_string()
    };
    let documents = serde_json::json!([{ "_id": 1, "name": "Élodie" }, { "_id": 2, "n": null }]);
    let seed = command("insertMany", serde_json::json!({ "documents": documents }));
    let read = command("find", serde_json::json!({ "query": {} }));
    let drop = command("drop", serde_json::json!({}));
    let (dump, load) = (BackupTool::MongoDump, BackupTool::MongoRestore);
    let format = BackupFormat::MongoArchive;
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("dump.archive");

    let expected = query(&config, &[&seed, &read]).await;
    assert!(expected.contains("Élodie"));
    for config in [config.clone(), behind_proxy(&config).await] {
        let made = backup(&config, dump, format, &output).await.unwrap();
        assert!(made.success);
        let emptied = query(&config, &[&drop, &read]).await;
        assert_ne!(emptied, expected);
        let restored = restore(&config, load, format, &output).await.unwrap();
        assert!(restored.success);
        assert_eq!(query(&config, &[&read]).await, expected);
        // Every document is there already.
        let again = restore(&config, load, format, &output).await.unwrap();
        assert!(!again.success);
    }

    let other = ConnectionConfig {
        database: Some(format!("{name}_copy")),
        ..config.clone()
    };
    let there = |command: &str| command.replace(&name, &format!("{name}_copy"));
    let restored = restore(&other, load, format, &output).await.unwrap();
    assert!(restored.success);
    assert_eq!(query(&other, &[&there(&read)]).await, expected);
    query(&other, &[&there(&drop)]).await;

    let refused = ConnectionConfig {
        password: "wrong".into(),
        ..config.clone()
    };
    let previous = std::fs::read(&output).unwrap();
    let outcome = backup(&refused, dump, format, &output).await.unwrap();
    assert!(!outcome.success);
    assert_eq!(std::fs::read(&output).unwrap(), previous);
    query(&config, &[&drop]).await;
}

#[tokio::test]
async fn sqlite_round_trip() {
    if !requested() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // As the connection form saves it: the file is in `host`.
    let config = |name: &str| ConnectionConfig {
        driver: "sqlite".into(),
        host: dir.path().join(name).to_string_lossy().into_owned(),
        ..Default::default()
    };
    let (source, target) = (config("source.db"), config("target.db"));
    std::fs::write(&source.host, "").unwrap();
    std::fs::write(&target.host, "").unwrap();
    let expected = query(&source, &[SEED[0], SEED[1], READ]).await;
    let output = dir.path().join("dump.sql");
    let (tool, format) = (BackupTool::Sqlite3, BackupFormat::Sql);

    let made = backup(&source, tool, format, &output).await.unwrap();
    assert!(made.success);
    let restored = restore(&target, tool, format, &output).await.unwrap();
    assert!(restored.success);
    assert_eq!(query(&target, &[READ]).await, expected);
    let again = restore(&target, tool, format, &output).await.unwrap();
    assert!(!again.success);
    assert_eq!(query(&target, &[READ]).await, expected);
}
