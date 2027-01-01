// SPDX-License-Identifier: Apache-2.0

use super::*;
use qore_core::branch::{ColumnMask, RowChangeKind};
use qore_core::substitution::{Substitution, carries_mask};
use qore_core::traits::DataEngine;
use qore_core::types::ConnectionConfig;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct Watcher(AtomicBool);

impl CopyObserver for Watcher {
    fn progress(&self, _: CopyProgress) {}
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    driver: SqliteDriver,
}

impl Fixture {
    async fn new(schema: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Characters that a URI gives a meaning to.
        let folder = dir.path().join("été #1 50%?");
        #[cfg(windows)]
        let folder = dir.path().join("été #1 50%");
        std::fs::create_dir(&folder).unwrap();
        let fixture = Self {
            dir,
            driver: SqliteDriver::new(),
        };
        let mut conn = open(&folder.join("shop.db"), true).await.unwrap();
        run(&mut conn, schema).await.unwrap();
        conn.close().await.unwrap();
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        let folder = std::fs::read_dir(self.dir.path()).unwrap().next();
        folder.unwrap().unwrap().path().join(name)
    }

    async fn session(&self, name: &str) -> SessionId {
        let config = ConnectionConfig {
            driver: "sqlite".into(),
            host: self.path(name).display().to_string(),
            options: [("qoredb_untouched_file".to_string(), "1".to_string())].into(),
            ..Default::default()
        };
        self.driver.connect(&config).await.unwrap()
    }

    async fn copy(&self, masks: Vec<ColumnMask>) -> EngineResult<CopyReport> {
        let request = CopyRequest {
            target: self.path("copy.db"),
            masks,
            substitution: Substitution::new([3; 32]),
        };
        let session = self.session("shop.db").await;
        let report = self
            .driver
            .copy_database(session, request, Arc::new(Watcher::default()))
            .await;
        self.driver.disconnect(session).await.unwrap();
        report
    }

    async fn run(&self, name: &str, sql: &str) {
        let mut conn = open(&self.path(name), true).await.unwrap();
        run(&mut conn, sql).await.unwrap();
        conn.close().await.unwrap();
    }

    async fn cells(&self, name: &str, sql: &str) -> Vec<Vec<Cell>> {
        let mut conn = open(&self.path(name), false).await.unwrap();
        let rows = fetch(&mut conn, sql).await.unwrap();
        let cells = rows
            .iter()
            .map(|row| read_cells(row, 0, row.len()).unwrap())
            .collect();
        conn.close().await.unwrap();
        cells
    }

    async fn numbers(&self, name: &str, sql: &str) -> Vec<i64> {
        let mut conn = open(&self.path(name), false).await.unwrap();
        let rows = fetch(&mut conn, sql).await.unwrap();
        let numbers = rows.iter().map(|row| get(row, 0).unwrap()).collect();
        conn.close().await.unwrap();
        numbers
    }
}

fn mask(table: &str, column: &str, group: &str) -> ColumnMask {
    ColumnMask {
        table: TableRef {
            schema: None,
            name: table.into(),
        },
        column: column.into(),
        strategy: MaskStrategy::Substitute,
        group: group.into(),
        limit: Some(i64::MAX as u64),
    }
}

fn column(name: &str) -> DiffColumn {
    DiffColumn {
        name: name.into(),
        data_type: String::new(),
        added: false,
        default_literal: None,
    }
}

fn request(table: &str, key: &[&str], columns: &[&str]) -> DiffRequest {
    DiffRequest {
        table: TableRef {
            schema: None,
            name: table.into(),
        },
        added: false,
        key: key.iter().map(|name| name.to_string()).collect(),
        columns: columns.iter().map(|name| column(name)).collect(),
        masked: Vec::new(),
    }
}

const SHOP: &str = "
    PRAGMA journal_mode = DELETE;
    PRAGMA user_version = 42;
    CREATE TABLE \"my orders\"(id INTEGER PRIMARY KEY AUTOINCREMENT, buyer TEXT REFERENCES customers(email),
        salary INTEGER, note TEXT);
    CREATE TABLE customers(email TEXT PRIMARY KEY COLLATE NOCASE, salary INTEGER UNIQUE, name TEXT,
        shout TEXT GENERATED ALWAYS AS (upper(name)) STORED,
        CHECK (email LIKE '%@%')) WITHOUT ROWID;
    CREATE TABLE logs(message TEXT);
    CREATE TABLE audit(what TEXT);
    CREATE INDEX by_salary ON customers(salary DESC);
    CREATE VIEW rich AS SELECT * FROM customers WHERE salary > 100;
    CREATE TRIGGER watch AFTER INSERT ON customers BEGIN INSERT INTO audit VALUES (new.email); END;
    INSERT INTO customers(email, salary, name) VALUES
        ('alice@secret.io', 4000, 'Alice'), ('bob@secret.io', 5000, 'Bob'), ('eve@secret.io', NULL, 'Eve');
    DELETE FROM audit;
    INSERT INTO \"my orders\"(id, buyer, salary, note) VALUES
        (7, 'alice@secret.io', 4000, 'first'), (9, NULL, 1, x'00ff');
    INSERT INTO logs(rowid, message) VALUES (3, 'c'), (900, 'zz');
    ANALYZE;";

#[tokio::test]
async fn a_copy_holds_everything_but_the_original_values() {
    let fixture = Fixture::new(SHOP).await;
    let before = std::fs::read(fixture.path("shop.db")).unwrap();
    let report = fixture
        .copy(vec![
            mask("customers", "email", "email"),
            mask("my orders", "buyer", "email"),
            mask("customers", "salary", "salary"),
        ])
        .await
        .unwrap();
    assert_eq!((report.tables, report.rows), (4, 7));
    assert!(
        report.skipped.is_empty() && report.nulled.is_empty(),
        "{report:?}"
    );
    assert_eq!(std::fs::read(fixture.path("shop.db")).unwrap(), before);
    assert!(!fixture.path("shop.db-wal").exists());

    let schema = "SELECT 'T' || type || name || coalesce(sql, '') FROM sqlite_schema \
                  WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name";
    assert_eq!(
        fixture.cells("copy.db", schema).await,
        fixture.cells("shop.db", schema).await
    );
    for check in ["PRAGMA foreign_key_check", "SELECT 1 FROM audit"] {
        assert!(
            fixture.numbers("copy.db", check).await.is_empty(),
            "{check}"
        );
    }
    let joined = "SELECT count(*) FROM \"my orders\" o JOIN customers c ON c.email = o.buyer";
    assert_eq!(fixture.numbers("copy.db", joined).await, [1]);
    assert_eq!(
        fixture.numbers("copy.db", "SELECT rowid FROM logs").await,
        [3, 900]
    );
    assert_eq!(
        fixture.numbers("copy.db", "PRAGMA user_version").await,
        [42]
    );
    assert_eq!(
        fixture
            .numbers("copy.db", "SELECT seq FROM sqlite_sequence")
            .await,
        [9]
    );
    let orders = format!("SELECT {} FROM \"my orders\"", cell_sql("note"));
    assert_eq!(
        fixture.cells("copy.db", &orders).await,
        [[Cell::Text("first".into())], [Cell::Blob("00ff".into())]]
    );
    let salaries = fixture
        .numbers(
            "copy.db",
            "SELECT salary FROM customers WHERE salary NOT NULL",
        )
        .await;
    assert!(salaries.len() == 2 && salaries.iter().all(|salary| (1000..10000).contains(salary)));

    let bytes = std::fs::read(fixture.path("copy.db")).unwrap();
    let written = String::from_utf8_lossy(&bytes);
    assert!(
        !written.contains("secret.io"),
        "an original value was written"
    );
    assert!(written.contains("Alice"), "the other columns are kept");
}

#[tokio::test]
async fn every_kind_of_value_is_substituted() {
    let fixture = Fixture::new(
        "CREATE TABLE t(id INTEGER PRIMARY KEY, secret UNIQUE COLLATE NOCASE);
         INSERT INTO t(secret) VALUES (1), (2.5), ('1'), ('ab'), (x'6162'), (NULL),
             ('a' || char(0) || 'b'), (CAST(x'ff41' AS TEXT)), ('');",
    )
    .await;
    fixture.copy(vec![mask("t", "secret", "s")]).await.unwrap();
    let sql = format!("SELECT {} FROM t ORDER BY id", cell_sql("secret"));
    let source = fixture.cells("shop.db", &sql).await;
    let copy = fixture.cells("copy.db", &sql).await;
    assert_eq!(source[6][0], Cell::RawText("610062".into()));
    assert_eq!(source[7][0], Cell::RawText("ff41".into()));
    for rank in [2, 3, 4, 6, 7] {
        assert!(carries_mask(&copy[rank][0]), "{:?}", source[rank]);
        assert!(!carries_mask(&source[rank][0]));
    }
    assert!(matches!(&copy[0][0], Cell::Number(n) if n.parse::<u8>().is_ok()));
    assert!(matches!(&copy[1][0], Cell::Number(n) if n.contains('.')));
    assert_eq!(copy[5][0], Cell::Null);
    assert_eq!(copy[8][0], Cell::Text(String::new()));
}

#[tokio::test]
async fn permuted_integers_never_collide_with_a_value_still_to_come() {
    let fixture = Fixture::new(
        "CREATE TABLE t(id INTEGER PRIMARY KEY, salary INTEGER NOT NULL UNIQUE);
         WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 9999)
         INSERT INTO t(salary) SELECT i FROM n;",
    )
    .await;
    fixture.copy(vec![mask("t", "salary", "s")]).await.unwrap();
    let sql = "SELECT count(DISTINCT salary) FROM t WHERE salary BETWEEN 1000 AND 9999";
    assert_eq!(fixture.numbers("copy.db", sql).await, [9000]);
    let moved = fixture
        .numbers("copy.db", "SELECT salary <> id + 999 FROM t")
        .await;
    assert!(moved.iter().sum::<i64>() > 8900);
}

#[tokio::test]
async fn a_check_that_refuses_the_substitutes_empties_the_column_or_stops() {
    let optional = "CREATE TABLE t(id INTEGER PRIMARY KEY, zip TEXT CHECK (length(zip) = 5),
                        email TEXT CHECK (email LIKE '%@%'));
                    INSERT INTO t(zip, email) VALUES ('75001', 'a@b.fr');";
    let fixture = Fixture::new(optional).await;
    let masks = vec![mask("t", "zip", "zip"), mask("t", "email", "email")];
    let report = fixture.copy(masks.clone()).await.unwrap();
    assert_eq!(report.nulled.len(), 1);
    assert_eq!(report.nulled[0].1, "zip");
    assert_eq!(
        fixture
            .numbers("copy.db", "SELECT email LIKE '%@%' FROM t")
            .await,
        [1]
    );

    let fixture = Fixture::new(&optional.replace("zip TEXT", "zip TEXT NOT NULL")).await;
    let error = fixture.copy(masks).await.unwrap_err().to_string();
    assert!(
        error.contains(super::super::MASK_REFUSED) && error.contains("zip"),
        "{error}"
    );
    assert!(!error.contains("75001"));
}

#[tokio::test]
async fn full_text_indexes_follow_the_masked_table() {
    let fixture = Fixture::new(
        "CREATE TABLE people(id INTEGER PRIMARY KEY, email TEXT, bio TEXT);
         INSERT INTO people VALUES (1, 'alice@secret.io', 'likes rust'), (2, 'bob@secret.io', 'likes go');
         CREATE VIRTUAL TABLE people_idx USING fts5(email, bio, content='people', content_rowid='id');
         INSERT INTO people_idx(people_idx) VALUES ('rebuild');
         CREATE VIRTUAL TABLE first_idx USING fts5(content=[people], content_rowid='id', email);
         INSERT INTO first_idx(first_idx) VALUES ('rebuild');
         CREATE VIRTUAL TABLE notes USING fts5(email, body);
         INSERT INTO notes VALUES ('carol@secret.io', 'hello');
         CREATE VIRTUAL TABLE boxes USING rtree(id, x0, x1);
         INSERT INTO boxes VALUES (4, 1, 2);",
    )
    .await;
    let report = fixture
        .copy(vec![
            mask("people", "email", "e"),
            mask("notes", "email", "e"),
        ])
        .await
        .unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
    let find = |word: &str| format!("SELECT rowid FROM people_idx WHERE people_idx MATCH '{word}'");
    assert_eq!(fixture.numbers("copy.db", &find("rust")).await, [1]);
    for index in ["people_idx", "first_idx"] {
        let sql = find("alice").replace("people_idx", index);
        assert!(fixture.numbers("copy.db", &sql).await.is_empty(), "{index}");
    }
    assert_eq!(
        fixture.numbers("copy.db", "SELECT id FROM boxes").await,
        [4]
    );
    let bytes = std::fs::read(fixture.path("copy.db")).unwrap();
    for word in ["alice", "carol", "secret"] {
        assert!(!String::from_utf8_lossy(&bytes).contains(word), "{word}");
    }
}

#[tokio::test]
async fn a_copy_can_be_stopped_and_other_encodings_are_kept() {
    let fixture = Fixture::new(
        "PRAGMA encoding = 'UTF-16le';
         CREATE TABLE t(id INTEGER PRIMARY KEY, email TEXT);
         INSERT INTO t(email) VALUES ('zoé@secret.io');",
    )
    .await;
    fixture.copy(vec![mask("t", "email", "e")]).await.unwrap();
    let sql = "SELECT 'T' || encoding FROM pragma_encoding";
    assert_eq!(
        fixture.cells("copy.db", sql).await,
        [[Cell::Text("UTF-16le".into())]]
    );
    let sql = format!("SELECT {} FROM t", cell_sql("email"));
    assert_eq!(
        fixture.cells("shop.db", &sql).await,
        [[Cell::Text("zoé@secret.io".into())]]
    );
    assert!(carries_mask(&fixture.cells("copy.db", &sql).await[0][0]));

    fixture
        .run(
            "shop.db",
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200000)
             INSERT INTO t(email) SELECT i || '@x.io' FROM n;",
        )
        .await;
    std::fs::remove_file(fixture.path("copy.db")).unwrap();
    let request = CopyRequest {
        target: fixture.path("copy.db"),
        masks: Vec::new(),
        substitution: Substitution::new([3; 32]),
    };
    let watcher = Arc::new(Watcher(AtomicBool::new(true)));
    let session = fixture.session("shop.db").await;
    let error = fixture
        .driver
        .copy_database(session, request, watcher)
        .await;
    assert!(is_cancelled(&error.unwrap_err()));
}

#[tokio::test]
async fn changes_are_listed_by_key_with_exact_values() {
    let fixture = Fixture::new(
        "CREATE TABLE t(a TEXT COLLATE NOCASE, b INTEGER, v, PRIMARY KEY (a, b)) WITHOUT ROWID;
         INSERT INTO t VALUES ('x', 1, 1), ('x', 2, 'same'), ('x', 3, 'Case'), ('y', 1, NULL), ('z', 1, 0.1);",
    )
    .await;
    fixture.copy(Vec::new()).await.unwrap();
    std::fs::copy(fixture.path("copy.db"), fixture.path("work.db")).unwrap();
    fixture
        .run(
            "work.db",
            "UPDATE t SET v = 1.0 WHERE a = 'x' AND b = 1; UPDATE t SET v = 'case' WHERE b = 3;
             UPDATE t SET a = 'Y' WHERE a = 'y'; DELETE FROM t WHERE a = 'z';
             INSERT INTO t VALUES ('it''s', 9007199254740993, x'00'), ('new', 1, NULL);",
        )
        .await;
    let session = fixture.session("work.db").await;
    let base = fixture.path("copy.db");
    let request = request("t", &["a", "b"], &["a", "b", "v"]);
    let counts = fixture
        .driver
        .count_changes(session, &base, &request)
        .await
        .unwrap();
    assert_eq!((counts.inserted, counts.updated, counts.deleted), (2, 3, 1));

    let list = async |offset, limit| {
        fixture
            .driver
            .list_changes(session, &base, &request, offset, limit)
            .await
            .unwrap()
    };
    let all = list(0, 100).await;
    assert_eq!(all.len(), 6);
    assert_eq!(
        all[0].after.as_ref().unwrap()[1..],
        [
            Cell::Number("9007199254740993".into()),
            Cell::Blob("00".into())
        ]
    );
    assert_eq!(all[2].before.as_ref().unwrap()[2], Cell::Number("1".into()));
    assert_eq!(
        all[2].after.as_ref().unwrap()[2],
        Cell::Number("1.0".into())
    );
    assert_eq!(all[4].before.as_ref().unwrap()[0], Cell::Text("y".into()));
    assert_eq!(all[4].after.as_ref().unwrap()[0], Cell::Text("Y".into()));
    assert_eq!(all[5].kind, RowChangeKind::Deleted);
    assert_eq!(
        all[5].before.as_ref().unwrap()[2],
        Cell::Number("0.1".into())
    );
    // Pages follow one another across the three kinds.
    let mut paged = Vec::new();
    for offset in 0..7 {
        paged.extend(list(offset, 1).await.into_iter().map(|change| change.key));
    }
    let keys: Vec<_> = all.iter().map(|change| change.key.clone()).collect();
    assert_eq!(paged, keys);

    let rows = fixture
        .driver
        .read_rows(
            session,
            &request.table,
            &request.key,
            &request.columns,
            &[keys[5].clone(), keys[0].clone()],
        )
        .await
        .unwrap();
    assert_eq!(rows, [None, all[0].after.clone()]);
}

#[tokio::test]
async fn substitutes_and_added_columns_are_recognised() {
    let fixture = Fixture::new(
        "CREATE TABLE t(id INTEGER PRIMARY KEY, salary INTEGER, city TEXT);
         INSERT INTO t VALUES (1, 4100, 'Paris'), (2, 5200, 'Rome');
         CREATE TABLE plain(a); INSERT INTO plain VALUES (1), (1), (2);",
    )
    .await;
    fixture.copy(vec![mask("t", "salary", "s")]).await.unwrap();
    std::fs::copy(fixture.path("copy.db"), fixture.path("work.db")).unwrap();
    let session = fixture.session("work.db").await;
    let base = fixture.path("copy.db");
    let plain = TableRef {
        schema: None,
        name: "plain".into(),
    };
    let differs = async || {
        let columns = ["a".to_string()];
        fixture
            .driver
            .content_differs(session, &base, &plain, &columns)
            .await
            .unwrap()
    };
    assert!(!differs().await);
    fixture
        .run(
            "work.db",
            "ALTER TABLE t ADD COLUMN rank INTEGER DEFAULT 3;
             ALTER TABLE t ADD COLUMN tag TEXT;
             UPDATE t SET tag = 'vip' WHERE id = 2;
             INSERT INTO t(id, salary) SELECT 3, salary FROM t WHERE id = 1;
             INSERT INTO t(id, salary) VALUES (4, 77);
             DELETE FROM plain WHERE rowid = 1; INSERT INTO plain VALUES (2);
             CREATE TABLE fresh(id INTEGER PRIMARY KEY); INSERT INTO fresh VALUES (1);",
        )
        .await;
    assert!(differs().await);

    let plain_request = request;
    let mut request = plain_request("t", &["id"], &["id", "salary", "city", "rank", "tag"]);
    request.masked = vec!["salary".into()];
    request.columns[3].added = true;
    request.columns[3].default_literal = Some("3".into());
    request.columns[4].added = true;
    let changes = fixture
        .driver
        .list_changes(session, &base, &request, 0, 10)
        .await
        .unwrap();
    let seen: Vec<_> = changes
        .iter()
        .map(|change| {
            (
                change.kind,
                change.key[0].clone(),
                change.substitutes.clone(),
            )
        })
        .collect();
    let number = |value: &str| Cell::Number(value.into());
    assert_eq!(
        seen,
        [
            (RowChangeKind::Inserted, number("3"), vec![1]),
            (RowChangeKind::Inserted, number("4"), vec![]),
            (RowChangeKind::Updated, number("2"), vec![1]),
        ]
    );

    let mut fresh = plain_request("fresh", &["id"], &["id"]);
    fresh.added = true;
    let counts = fixture
        .driver
        .count_changes(session, &base, &fresh)
        .await
        .unwrap();
    assert_eq!((counts.inserted, counts.total()), (1, 1));
}

#[tokio::test]
async fn a_reference_that_sqlite_cannot_check_does_not_prevent_a_copy() {
    let fixture = Fixture::new(
        "CREATE TABLE people(id INTEGER PRIMARY KEY, email TEXT);
         CREATE TABLE users(email TEXT PRIMARY KEY);
         CREATE TABLE \"some \"\"notes\"(email TEXT REFERENCES people(email));
         CREATE TABLE logins(email TEXT REFERENCES users(email));
         INSERT INTO people VALUES (1, 'ann@secret.io');
         INSERT INTO users VALUES ('ann@secret.io');
         INSERT INTO \"some \"\"notes\" VALUES ('ann@secret.io');
         INSERT INTO logins VALUES ('ann@secret.io')",
    )
    .await;
    let masks = ["people", "users", "some \"notes", "logins"];
    let masks = masks.map(|table| mask(table, "email", "email"));
    fixture.copy(masks.into()).await.unwrap();
    let matching = "SELECT count(*) FROM people JOIN \"some \"\"notes\" USING (email) \
         JOIN logins USING (email) JOIN users USING (email)";
    assert_eq!(fixture.numbers("copy.db", matching).await, [1]);
}
