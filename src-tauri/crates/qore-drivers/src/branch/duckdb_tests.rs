// SPDX-License-Identifier: Apache-2.0

use super::*;
use qore_core::branch::{ColumnMask, RowChangeKind};
use qore_core::substitution::{Substitution, carries_mask};
use qore_core::traits::DataEngine;
use qore_core::types::{ConnectionConfig, QueryId};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

struct Watcher(AtomicBool);

impl CopyObserver for Watcher {
    fn progress(&self, _: CopyProgress) {}
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    driver: DuckDbDriver,
}

impl Fixture {
    fn new(schema: &str) -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
            driver: DuckDbDriver::new(),
        };
        for folder in ["it's source", "copy", "work"] {
            std::fs::create_dir(fixture.dir.path().join(folder)).unwrap();
        }
        fixture.run("it's source", schema);
        fixture
    }

    fn path(&self, folder: &str) -> PathBuf {
        self.dir.path().join(folder).join("shop.duckdb")
    }

    fn run(&self, folder: &str, sql: &str) {
        let conn = Connection::open(self.path(folder)).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    fn texts(&self, folder: &str, sql: &str) -> Vec<String> {
        let conn = Connection::open(self.path(folder)).unwrap();
        rows(&conn, sql, |row| row.get(0)).unwrap()
    }

    async fn session(&self, folder: &str, read_only: bool) -> SessionId {
        let config = ConnectionConfig {
            driver: "duckdb".into(),
            host: self.path(folder).display().to_string(),
            read_only,
            ..Default::default()
        };
        self.driver.connect(&config).await.unwrap()
    }

    async fn copy_from(
        &self,
        session: SessionId,
        masks: Vec<ColumnMask>,
    ) -> EngineResult<CopyReport> {
        let request = CopyRequest {
            target: self.path("copy"),
            masks,
            substitution: Substitution::new([3; 32]),
        };
        let watcher = Arc::new(Watcher(AtomicBool::new(false)));
        self.driver.copy_database(session, request, watcher).await
    }

    async fn copy(&self, masks: Vec<ColumnMask>) -> EngineResult<CopyReport> {
        let session = self.session("it's source", true).await;
        let report = self.copy_from(session, masks).await;
        self.driver.disconnect(session).await.unwrap();
        report
    }
}

fn table(name: &str) -> TableRef {
    TableRef {
        schema: Some("main".into()),
        name: name.into(),
    }
}

fn mask(name: &str, column: &str, group: &str) -> ColumnMask {
    ColumnMask {
        table: table(name),
        column: column.into(),
        strategy: MaskStrategy::Substitute,
        group: group.into(),
        limit: Some(i32::MAX as u64),
    }
}

const SHOP: &str = "
    CREATE SCHEMA other; CREATE TYPE mood AS ENUM ('sad', 'happy'); CREATE SEQUENCE ids START 5;
    CREATE TABLE customers(id INTEGER PRIMARY KEY DEFAULT nextval('ids'), email VARCHAR UNIQUE NOT NULL,
        feeling mood, loud VARCHAR GENERATED ALWAYS AS (upper(feeling::VARCHAR)), boss INTEGER REFERENCES customers(id),
        CHECK (email LIKE '%@%'));
    CREATE TABLE a_orders(id INTEGER PRIMARY KEY, buyer VARCHAR REFERENCES customers(email), salary DECIMAL(12, 2),
        born DATE, seen TIMESTAMPTZ, token UUID, address STRUCT(city VARCHAR, zip VARCHAR), photo BLOB, tags VARCHAR[]);
    CREATE TABLE other.log(line VARCHAR);
    CREATE INDEX by_salary ON a_orders(salary);
    CREATE VIEW names AS SELECT id, email FROM shop.main.customers;
    CREATE MACRO twice(x) AS x * 2;
    INSERT INTO customers(email, feeling) VALUES ('alice@secret.io', 'happy');
    INSERT INTO customers(email, feeling, boss) VALUES ('bob@secret.io', 'sad', 5);
    INSERT INTO customers(email, boss) VALUES ('carol@secret.io', 6);
    INSERT INTO a_orders VALUES (1, 'bob@secret.io', 1234.50, '1990-02-03', '2026-01-02 03:04:05.5+02',
        '0f8fad5b-d9cb-469f-a165-70867728950e', {'city': 'secret town', 'zip': '1'}, '\\xAA'::BLOB, ['x', NULL]);
    INSERT INTO other.log VALUES ('b'), ('a');";

#[tokio::test]
async fn a_copy_holds_everything_but_the_original_values() {
    let fixture = Fixture::new(SHOP);
    let before = std::fs::read(fixture.path("it's source")).unwrap();
    let mut address = mask("a_orders", "address", "address");
    address.strategy = MaskStrategy::Null;
    let report = fixture
        .copy(vec![
            mask("customers", "email", "email"),
            mask("a_orders", "buyer", "email"),
            mask("a_orders", "salary", "salary"),
            mask("a_orders", "born", "born"),
            mask("a_orders", "seen", "seen"),
            mask("a_orders", "token", "token"),
            mask("a_orders", "photo", "photo"),
            address,
        ])
        .await
        .unwrap();
    assert_eq!((report.tables, report.rows), (3, 6));
    assert_eq!(std::fs::read(fixture.path("it's source")).unwrap(), before);
    assert_eq!(
        std::fs::read_dir(fixture.dir.path().join("copy"))
            .unwrap()
            .count(),
        1
    );

    let bytes = std::fs::read(fixture.path("copy")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("secret"));
    for sql in [
        "SELECT sql FROM duckdb_tables() ORDER BY 1",
        "SELECT sql FROM duckdb_indexes() ORDER BY 1",
        "SELECT sql FROM duckdb_views() WHERE NOT internal ORDER BY 1",
        "SELECT id || coalesce(loud, '') || coalesce(boss, 0) FROM customers ORDER BY id",
        "SELECT line FROM other.log",
        "SELECT tags::VARCHAR FROM a_orders",
        "SELECT twice(id)::VARCHAR FROM names ORDER BY id",
    ] {
        assert_eq!(
            fixture.texts("copy", sql),
            fixture.texts("it's source", sql),
            "{sql}"
        );
    }
    let joined = "SELECT c.id::VARCHAR FROM a_orders o JOIN customers c ON c.email = o.buyer";
    assert_eq!(fixture.texts("copy", joined), ["6"]);
    let masked = fixture.texts(
        "copy",
        "SELECT unnest([buyer, token::VARCHAR, decode(photo)]) FROM a_orders",
    );
    assert!(
        masked
            .iter()
            .all(|text| carries_mask(&Cell::Text(text.clone()))),
        "{masked:?}"
    );
    let kept = "SELECT (salary >= 1000 AND salary < 10000 AND salary <> 1234.50 AND born <> '1990-02-03' \
                AND seen <> '2026-01-02 03:04:05.5+02' AND address IS NULL)::VARCHAR FROM a_orders";
    assert_eq!(fixture.texts("copy", kept), ["true"]);
    fixture.run("copy", "INSERT INTO customers(email) VALUES ('d@x')");
    assert_eq!(
        fixture.texts("copy", "SELECT max(id)::VARCHAR FROM customers"),
        ["8"]
    );
}

#[tokio::test]
async fn an_open_session_can_be_copied_unless_a_transaction_is_pending() {
    let fixture = Fixture::new(SHOP);
    let session = fixture.session("it's source", false).await;
    fixture.driver.begin_transaction(session).await.unwrap();
    let refused = fixture.copy_from(session, Vec::new()).await.unwrap_err();
    assert!(refused.to_string().contains(TRANSACTION_OPEN));
    fixture.driver.rollback(session).await.unwrap();
    fixture.copy_from(session, Vec::new()).await.unwrap();
    let namespaces = fixture.driver.list_namespaces(session).await.unwrap();
    let names: Vec<_> = namespaces
        .iter()
        .map(|space| space.database.as_str())
        .collect();
    assert_eq!(names, ["main", "other"], "nothing stays attached");

    std::fs::remove_file(fixture.path("copy")).unwrap();
    let request = CopyRequest {
        target: fixture.path("copy"),
        masks: Vec::new(),
        substitution: Substitution::new([3; 32]),
    };
    let stopped = Arc::new(Watcher(AtomicBool::new(true)));
    let error = fixture
        .driver
        .copy_database(session, request, stopped)
        .await;
    assert!(error.unwrap_err().to_string().contains(CANCELLED));
    assert!(fixture.driver.ping(session).await.is_ok());
}

#[tokio::test]
async fn a_check_that_refuses_the_substitutes_empties_the_column_or_stops() {
    let schema = "CREATE TABLE t(id INTEGER PRIMARY KEY, zip VARCHAR CHECK (length(zip) = 5), phone VARCHAR);
                  INSERT INTO t VALUES (1, '75001', '06');";
    let fixture = Fixture::new(schema);
    let masks = vec![mask("t", "phone", "p"), mask("t", "zip", "z")];
    let report = fixture.copy(masks.clone()).await.unwrap();
    assert_eq!(report.nulled, [(table("t"), "zip".to_string())]);

    let fixture = Fixture::new(&schema.replace("zip VARCHAR", "zip VARCHAR NOT NULL"));
    let error = fixture.copy(masks).await.unwrap_err().to_string();
    assert!(
        error.contains(super::super::MASK_REFUSED) && !error.contains("75001"),
        "{error}"
    );
}

#[tokio::test]
async fn changes_and_literals_are_exact() {
    let fixture = Fixture::new(
        "CREATE TABLE t(id BIGINT PRIMARY KEY, name VARCHAR COLLATE NOCASE, x DOUBLE, d DECIMAL(38, 10),
             s STRUCT(a INTEGER, b VARCHAR), z TIMESTAMPTZ, b BLOB, l VARCHAR[], salary INTEGER);
         INSERT INTO t VALUES (1, 'Ann', 0.1, 1, NULL, NULL, NULL, NULL, 1500), (2, 'Bob', 0.2, 2, NULL, NULL, NULL, NULL, 2500),
             (3, 'Cid', 0.3, 3, NULL, NULL, NULL, NULL, 3500);
         CREATE TABLE plain(a INTEGER); INSERT INTO plain VALUES (1), (1), (2);",
    );
    fixture.copy(vec![mask("t", "salary", "s")]).await.unwrap();
    std::fs::copy(fixture.path("copy"), fixture.path("work")).unwrap();
    fixture.run(
        "work",
        "UPDATE t SET name = 'ANN' WHERE id = 1; DELETE FROM t WHERE id = 3;
         INSERT INTO t SELECT 9223372036854775807, 'it''s' || chr(0), 0.1 + 0.2::DOUBLE, 1234567890123456789012345678.0123456789,
             {'a': 1, 'b': 'x, '' }'}, '2026-01-02 03:04:05+02', '\\x00\\xFF'::BLOB, ['a', NULL, 'NULL'], salary FROM t WHERE id = 2;
         DELETE FROM plain WHERE a = 1; INSERT INTO plain VALUES (1), (2), (2);",
    );
    let session = fixture.session("work", false).await;
    let base = fixture.path("copy");
    let types = [
        ("id", "BIGINT"),
        ("name", "VARCHAR"),
        ("x", "DOUBLE"),
        ("d", "DECIMAL(38,10)"),
        ("s", "STRUCT(a INTEGER, b VARCHAR)"),
        ("z", "TIMESTAMP WITH TIME ZONE"),
        ("b", "BLOB"),
        ("l", "VARCHAR[]"),
        ("salary", "INTEGER"),
    ];
    let request = DiffRequest {
        table: table("t"),
        added: false,
        key: vec!["id".into()],
        columns: types
            .iter()
            .map(|(name, data_type)| DiffColumn {
                name: name.to_string(),
                data_type: data_type.to_string(),
                added: false,
                default_literal: None,
            })
            .collect(),
        masked: vec!["salary".into()],
    };
    let counts = fixture
        .driver
        .count_changes(session, &base, &request)
        .await
        .unwrap();
    assert_eq!((counts.inserted, counts.updated, counts.deleted), (1, 1, 1));
    let changes = fixture
        .driver
        .list_changes(session, &base, &request, 0, 10)
        .await
        .unwrap();
    let kinds: Vec<_> = changes.iter().map(|change| change.kind).collect();
    assert_eq!(
        kinds,
        [
            RowChangeKind::Inserted,
            RowChangeKind::Updated,
            RowChangeKind::Deleted
        ]
    );
    assert_eq!(changes[0].substitutes, [8]);
    let last = fixture
        .driver
        .list_changes(session, &base, &request, 2, 1)
        .await
        .unwrap();
    assert_eq!(last[0].key, [Cell::Number("3".into())]);

    let inserted = changes[0].after.as_ref().unwrap();
    let literals: Vec<String> = inserted
        .iter()
        .zip(types)
        .map(|(cell, (_, data_type))| literal(cell, data_type).unwrap())
        .collect();
    let read = fixture
        .driver
        .read_rows(
            session,
            &request.table,
            &request.key,
            &request.columns,
            &[vec![Cell::Number("4".into())], changes[0].key.clone()],
        )
        .await
        .unwrap();
    assert_eq!(read, [None, Some(inserted.clone())]);
    let columns = ["a".to_string()];
    let plain = table("plain");
    let differs = fixture
        .driver
        .content_differs(session, &base, &plain, &columns)
        .await;
    assert!(differs.unwrap());
    fixture.driver.disconnect(session).await.unwrap();

    // The script gives back the very same row.
    fixture.run(
        "copy",
        &format!("INSERT INTO t VALUES ({})", literals.join(", ")),
    );
    fixture.run(
        "copy",
        "UPDATE t SET name = 'ANN' WHERE id = 1; DELETE FROM t WHERE id = 3;",
    );
    let session = fixture.session("work", false).await;
    let counts = fixture
        .driver
        .count_changes(session, &base, &request)
        .await
        .unwrap();
    assert_eq!(counts, ChangeCounts::default());
    assert!(literal(&Cell::Text("1".into()), "UNION(n INTEGER, t VARCHAR)").is_none());
}

#[tokio::test]
async fn a_copy_leaves_the_settings_of_the_session() {
    let fixture = Fixture::new("CREATE TABLE t(id INTEGER PRIMARY KEY, email VARCHAR)");
    let session = fixture.session("it's source", false).await;
    let setting = async || {
        let sql = "SELECT current_setting('temp_directory')";
        let read = fixture.driver.execute(session, sql, QueryId::new()).await;
        format!("{:?}", read.unwrap().rows[0].values)
    };
    let before = setting().await;
    fixture
        .copy_from(session, vec![mask("t", "email", "email")])
        .await
        .unwrap();
    assert_eq!(setting().await, before);
    fixture.driver.disconnect(session).await.unwrap();
}
