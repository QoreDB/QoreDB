// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::vault::backend::{CredentialError, CredentialProvider, MockProvider};
use qore_core::DriverRegistry;
use qore_core::branch::{Cell, CopyProgress, RowChangeKind, TableRef};
use qore_core::error::{EngineError, EngineResult};
use qore_core::masking::{MaskMode, MaskingRule};
use qore_core::types::QueryId;
use qore_drivers::drivers::duckdb::DuckDbDriver;
use qore_drivers::drivers::sqlite::SqliteDriver;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const WORKSPACE: &str = "default";
const DRIVERS: [&str; 2] = ["sqlite", "duckdb"];

#[derive(Default)]
struct Watcher(AtomicBool);

impl CopyObserver for Watcher {
    fn progress(&self, _: CopyProgress) {}
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Refuses everything, as a Linux session without a secret service does.
struct NoKeychain;

impl CredentialProvider for NoKeychain {
    fn set_password(&self, _: &str, _: &str, _: &str) -> EngineResult<()> {
        Err(EngineError::internal("no keychain"))
    }
    fn get_password(&self, _: &str, _: &str) -> EngineResult<String> {
        Err(EngineError::internal("no keychain"))
    }
    fn delete_password(&self, _: &str, _: &str) -> EngineResult<()> {
        Err(EngineError::internal("no keychain"))
    }
    fn has_credential(&self, _: &str, _: &str) -> Result<bool, CredentialError> {
        Err(CredentialError::Other("no keychain".into()))
    }
    fn delete_credential(&self, _: &str, _: &str) -> Result<(), CredentialError> {
        Err(CredentialError::Other("no keychain".into()))
    }
}

struct Bench {
    dir: tempfile::TempDir,
    driver: &'static str,
    keys: MockProvider,
    store: Arc<BranchStore>,
    sessions: SessionManager,
}

impl Bench {
    async fn new(driver: &'static str, schema: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = DriverRegistry::new();
        registry.register(Arc::new(SqliteDriver::new()));
        registry.register(Arc::new(DuckDbDriver::new()));
        let keys = MockProvider::new();
        let bench = Self {
            store: Arc::new(BranchStore::new(
                dir.path().join("branches"),
                Box::new(keys.clone()),
            )),
            dir,
            driver,
            keys,
            sessions: SessionManager::new(Arc::new(registry)),
        };
        std::fs::File::create(bench.source_path()).unwrap();
        if driver == "duckdb" {
            std::fs::remove_file(bench.source_path()).unwrap();
        }
        bench.run(&bench.source_path(), schema).await;
        bench
    }

    fn source_path(&self) -> PathBuf {
        self.dir.path().join("shop.db")
    }

    fn source(&self) -> SourceDatabase {
        SourceDatabase {
            config: file_config(self.driver, &self.source_path()),
            masking: ConnectionMasking::default(),
        }
    }

    async fn run(&self, path: &Path, sql: &str) {
        let file = self
            .sessions
            .open_file(&file_config(self.driver, path))
            .await
            .unwrap();
        for statement in sql.split(';').filter(|sql| !sql.trim().is_empty()) {
            file.driver
                .execute(file.session, statement, QueryId::new())
                .await
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
        file.close().await;
    }

    fn new_branch(&self, name: &str) -> NewBranch {
        NewBranch {
            name: name.into(),
            origin: BranchSource {
                workspace_id: WORKSPACE.into(),
                connection_id: "shop".into(),
                connection_name: "Shop".into(),
            },
            source: self.source(),
            choices: MaskChoices::default(),
            expires_at: None,
            limit: None,
        }
    }

    async fn create_with(&self, new: NewBranch) -> Result<BranchRecord, String> {
        create(
            &self.store,
            &self.sessions,
            new,
            Arc::new(Watcher::default()),
        )
        .await
        .map_err(|error| error.sanitized())
    }

    async fn create(&self, name: &str) -> BranchRecord {
        self.create_with(self.new_branch(name)).await.unwrap()
    }

    /// One statement that contains others.
    async fn run_whole(&self, path: &Path, sql: &str) {
        let config = file_config(self.driver, path);
        let file = self.sessions.open_file(&config).await.unwrap();
        let result = file.driver.execute(file.session, sql, QueryId::new());
        result
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        file.close().await;
    }

    /// The single value of a query, as text.
    async fn read(&self, path: &Path, sql: &str) -> String {
        let config = file_config(self.driver, path);
        let file = self.sessions.open_file(&config).await.unwrap();
        let result = file.driver.execute(file.session, sql, QueryId::new());
        let rows = result.await.unwrap().rows;
        file.close().await;
        match serde_json::to_value(&rows[0].values[0]).unwrap() {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        }
    }

    async fn change(&self, branch: &BranchRecord, sql: &str) {
        self.run(&self.store.work_path(branch), sql).await;
    }

    async fn changes(&self, branch: &BranchRecord) -> BranchChanges {
        summarize_changes(&self.store, &self.sessions, branch)
            .await
            .unwrap_or_else(|error| panic!("{}: {}", self.driver, error.sanitized()))
    }

    async fn rows(&self, branch: &BranchRecord, table: &str) -> RowsPage {
        list_table_changes(
            &self.store,
            &self.sessions,
            branch,
            Some(&self.source()),
            &self.table(table),
            0,
            100,
        )
        .await
        .unwrap_or_else(|error| panic!("{}: {}", self.driver, error.sanitized()))
    }

    fn table(&self, name: &str) -> TableRef {
        TableRef {
            schema: (self.driver == "duckdb").then(|| "main".into()),
            name: name.into(),
        }
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.store.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != ".lock")
            .collect();
        names.sort();
        names
    }

    fn has_key(&self, id: &str) -> bool {
        self.keys.has_credential("qoredb_branches", id).unwrap()
    }
}

fn kinds(page: &RowsPage) -> Vec<(RowChangeKind, Option<Conflict>)> {
    page.rows
        .iter()
        .map(|row| (row.kind, row.conflict))
        .collect()
}

const SHOP: &str = "
    CREATE TABLE customers(id INTEGER PRIMARY KEY, email VARCHAR UNIQUE NOT NULL, city VARCHAR, address_id INTEGER);
    CREATE TABLE orders(id INTEGER PRIMARY KEY, buyer VARCHAR REFERENCES customers(email), total INTEGER);
    CREATE TABLE notes(line VARCHAR);
    CREATE VIEW emails AS SELECT email FROM customers;
    INSERT INTO customers VALUES (1, 'alice@secret.io', 'Lyon', 4), (2, 'bob@secret.io', 'Lille', 5), (3, 'carol@secret.io', NULL, 6), (4, 'dan@secret.io', 'Metz', 7);
    INSERT INTO orders VALUES (1, 'bob@secret.io', 10);
    INSERT INTO notes VALUES ('a'), ('a');";

#[tokio::test]
async fn two_branches_of_a_database_live_apart() {
    for driver in DRIVERS {
        let bench = Bench::new(driver, SHOP).await;
        let before = std::fs::read(bench.source_path()).unwrap();
        let first = bench.create("First").await;
        let second = bench.create("Second").await;
        assert_eq!(
            std::fs::read(bench.source_path()).unwrap(),
            before,
            "{driver}"
        );
        assert_eq!(bench.store.list().unwrap().len(), 2);
        assert_eq!(
            first
                .masks
                .iter()
                .map(|mask| (mask.table.name.as_str(), mask.column.as_str()))
                .collect::<Vec<_>>(),
            [
                ("customers", "address_id"),
                ("customers", "email"),
                ("orders", "buyer")
            ]
        );
        for path in [
            bench.store.work_path(&first),
            bench.store.witness_path(&first),
        ] {
            assert!(!String::from_utf8_lossy(&std::fs::read(path).unwrap()).contains("secret"));
        }

        bench
            .change(
                &first,
                "DELETE FROM customers WHERE id = 3; INSERT INTO notes VALUES ('b')",
            )
            .await;
        bench
            .change(&second, "UPDATE customers SET city = 'Nice' WHERE id = 1")
            .await;
        let changes = bench.changes(&first).await;
        assert_eq!(changes.total.deleted, 1);
        assert_eq!(changes.tables.len(), 2);
        assert_eq!(changes.tables[1].keyless, Some(KeylessReason::NoKey));
        assert_eq!(changes.tables[1].content_differs, Some(true));
        bench
            .change(
                &second,
                "CREATE TABLE empty (id INTEGER PRIMARY KEY); CREATE TABLE filled (id INTEGER PRIMARY KEY); INSERT INTO filled VALUES (1)",
            )
            .await;
        let changes = bench.changes(&second).await;
        assert_eq!((changes.total.updated, changes.total.inserted), (1, 1));
        let listed: Vec<_> = changes
            .tables
            .iter()
            .map(|t| t.table.name.as_str())
            .collect();
        assert_eq!(listed, ["customers", "filled"]);

        reset(&bench.store, &bench.sessions, &first.id, WORKSPACE)
            .await
            .unwrap();
        assert!(bench.changes(&first).await.tables.is_empty());
        delete(&bench.store, &bench.sessions, &first.id, WORKSPACE)
            .await
            .unwrap();
        assert_eq!(bench.entries(), [second.id.clone()]);
        assert!(!bench.has_key(&first.id) && bench.has_key(&second.id));
        assert_eq!(bench.changes(&second).await.total.total(), 2);
    }
}

#[tokio::test]
async fn a_row_changed_on_both_sides_is_a_conflict() {
    for driver in DRIVERS {
        let bench = Bench::new(driver, SHOP).await;
        let branch = bench.create("Work").await;
        bench
            .change(
                &branch,
                "UPDATE customers SET city = 'Nice' WHERE id = 1;
                 UPDATE customers SET city = 'Brest' WHERE id = 2;
                 UPDATE customers SET city = 'Dax' WHERE id = 3;
                 DELETE FROM customers WHERE id = 4;
                 INSERT INTO customers VALUES (9, 'new@example.com', 'Pau', 1);
                 INSERT INTO customers VALUES (10, 'other@example.com', 'Pau', 1)",
            )
            .await;
        let page = bench.rows(&branch, "customers").await;
        assert_eq!(page.source, SourceState::Compared);
        use Conflict::*;
        use RowChangeKind::*;
        assert_eq!(
            kinds(&page),
            [
                (Inserted, None),
                (Inserted, None),
                (Updated, None),
                (Updated, None),
                (Updated, None),
                (Deleted, None),
            ],
            "{driver}"
        );
        assert_eq!(page.rows[2].changed, [2]);
        assert_eq!(
            page.rows[2].after.as_ref().unwrap()[2],
            Cell::Text("Nice".into())
        );

        bench
            .run(
                &bench.source_path(),
                "UPDATE customers SET email = 'alice@moved.io' WHERE id = 1;
                 UPDATE customers SET city = 'Brest' WHERE id = 2;
                 DELETE FROM customers WHERE id = 3;
                 UPDATE customers SET city = 'Metz' WHERE id = 4;
                 INSERT INTO customers VALUES (9, 'taken@secret.io', 'Pau', 1)",
            )
            .await;
        let page = bench.rows(&branch, "customers").await;
        assert_eq!(
            kinds(&page),
            [
                (Inserted, Some(KeyTaken)),
                (Inserted, None),
                (Updated, Some(ChangedInSource)),
                (Updated, Some(AlreadyApplied)),
                (Updated, Some(DeletedInSource)),
                (Deleted, None),
            ],
            "{driver}"
        );
        // The source is not needed to see the changes of a branch.
        std::fs::remove_file(bench.source_path()).unwrap();
        let page = bench.rows(&branch, "customers").await;
        assert_eq!(
            (page.source, page.rows.len()),
            (SourceState::Unreachable, 6)
        );
    }
}

/// Every type is masked the same way in the copy and in the comparison.
#[tokio::test]
async fn an_unchanged_source_is_never_a_conflict() {
    let types = [
        "email VARCHAR",
        "salary_a INTEGER",
        "salary_b DECIMAL(12,3)",
        "salary_c DOUBLE",
        "salary_d REAL",
        "dob_a DATE",
        "dob_b TIMESTAMP",
        "dob_c TIMESTAMPTZ",
        "token_a UUID",
        "address BLOB",
        "secret_a JSON",
        "salary_e HUGEINT",
        "salary_f UTINYINT",
        "dob_d TIMESTAMP_NS",
        "secret_b VARCHAR[]",
        "income BOOLEAN",
    ];
    let rows = [
        "'a@b.c', 12, 1234.500, 0.1, 0.1, '2020-02-03', '2020-02-03 04:05:06.5', '2020-02-03 04:05:06.5+02', '0f8fad5b-d9cb-469f-a165-70867728950e', 'ab', '{\"a\": 1}', 170141183460469231731687303715884105727, 255, '2020-02-03 04:05:06.123456789', NULL, true",
        "'Ann Lee', -5, -0.001, 1e300, 3.4e38, '1999-12-31', '2020-02-03 00:00:00', '2020-02-03 04:05:06+00', NULL, '', '[]', -1, 0, '2020-02-03 04:05:06', NULL, false",
        "'', 0, 0, 0, -0.0, '0044-03-15', '2020-02-03 04:05:00', '1969-12-31 23:59:59.999999+00', NULL, NULL, '\"x\"', 0, 7, NULL, NULL, NULL",
        "'x', 2147483647, 999999999.999, 123456.789, 16777216, '9999-12-31', '9999-12-31 23:59:59.999999', NULL, NULL, NULL, 'null', 1, 99, NULL, NULL, NULL",
    ];
    for driver in DRIVERS {
        let columns = types.join(", ");
        let columns = match driver {
            "sqlite" => columns.replace("VARCHAR[]", "TEXT"),
            _ => columns,
        };
        let mut schema = format!("CREATE TABLE t(id INTEGER PRIMARY KEY, x INTEGER, {columns});");
        for (id, row) in rows.iter().enumerate() {
            schema.push_str(&format!("INSERT INTO t VALUES ({id}, 0, {row});"));
        }
        let bench = Bench::new(driver, &schema).await;
        let branch = bench.create("Types").await;
        // `address` holds text in SQLite: any value fits any column there.
        let masked = branch.masks.len();
        assert_eq!(masked, types.len() - 1, "{driver}: {:?}", branch.masks);
        bench.change(&branch, "UPDATE t SET x = 1").await;
        let page = bench.rows(&branch, "t").await;
        assert_eq!(page.source, SourceState::Compared);
        for row in &page.rows {
            assert_eq!(row.conflict, None, "{driver}: {:?}", row.before);
            assert_eq!(row.changed, [1]);
        }
        assert_eq!(page.rows.len(), rows.len());
    }
}

#[tokio::test]
async fn the_free_limit_and_the_names_are_checked() {
    let bench = Bench::new("sqlite", SHOP).await;
    let limited = |name: &str| {
        let mut new = bench.new_branch(name);
        new.limit = Some(FREE_BRANCHES);
        new
    };
    bench.create_with(limited("One")).await.unwrap();
    // Counted over every connection.
    let mut other = limited("Two");
    other.origin.connection_id = "other".into();
    assert_eq!(
        bench.create_with(other).await.unwrap_err(),
        "branch_limit_reached"
    );
    let new = bench.new_branch(" one ");
    assert_eq!(
        bench.create_with(new).await.unwrap_err(),
        "branch_name_taken"
    );
    for name in ["  ", "a\nb", &"x".repeat(81)] {
        let new = bench.new_branch(name);
        assert_eq!(
            bench.create_with(new).await.unwrap_err(),
            "branch_name_invalid"
        );
    }
    assert_eq!(bench.entries().len(), 1);
}

#[tokio::test]
async fn a_creation_that_fails_leaves_nothing() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE t(id INTEGER PRIMARY KEY, zip VARCHAR NOT NULL CHECK (length(zip) = 5));
             INSERT INTO t VALUES (1, '75001')",
        )
        .await;
        let error = bench.create_with(bench.new_branch("A")).await.unwrap_err();
        assert!(error.contains("branch_mask_refused"), "{driver}: {error}");
        let stopped = Arc::new(Watcher(AtomicBool::new(true)));
        let result = create(
            &bench.store,
            &bench.sessions,
            bench.new_branch("B"),
            stopped,
        )
        .await;
        assert!(result.unwrap_err().sanitized().contains("branch_cancelled"));
        std::fs::remove_file(bench.source_path()).unwrap();
        let error = bench.create_with(bench.new_branch("C")).await.unwrap_err();
        assert_eq!(error, "branch_source_missing");
        assert!(
            !bench.source_path().exists(),
            "a missing source is not created"
        );
        assert!(bench.entries().is_empty(), "{driver}");
    }
}

#[tokio::test]
async fn an_abrupt_stop_leaves_neither_a_branch_nor_a_file() {
    let bench = Bench::new("sqlite", SHOP).await;
    let kept = bench.create("Kept").await;
    let staging = bench.store.stage("shop.db").unwrap().unwrap();
    let abandoned = staging.id.clone();
    staging.set_key(&Substitution::new([1; 32])).unwrap();
    std::fs::write(staging.target(), b"half").unwrap();
    // Another creation waits, and a list does not remove the one that runs.
    assert!(bench.store.stage("shop.db").unwrap().is_none());
    assert_eq!(bench.store.list().unwrap().len(), 1);
    assert_eq!(bench.entries().len(), 2);

    // What a crash leaves: the directory and the key, without the lock.
    let left = bench.store.root().join(format!(".creating-{abandoned}"));
    let copy = bench.dir.path().join("left");
    std::fs::rename(&left, &copy).unwrap();
    drop(staging);
    std::fs::rename(&copy, &left).unwrap();
    bench
        .keys
        .set_password("qoredb_branches", &abandoned, "00")
        .unwrap();
    assert_eq!(bench.store.list().unwrap().len(), 1);
    assert_eq!(bench.entries(), [kept.id.clone()]);
    assert!(!bench.has_key(&abandoned) && bench.has_key(&kept.id));

    // A reset stopped half-way is finished, whichever half it was.
    bench.change(&kept, "DELETE FROM notes").await;
    let dir = bench.store.root().join(&kept.id);
    for has_work in [true, false] {
        std::fs::create_dir_all(dir.join("next")).unwrap();
        std::fs::copy(bench.store.witness_path(&kept), dir.join("next/shop.db")).unwrap();
        if !has_work {
            std::fs::rename(dir.join("work"), dir.join("previous")).unwrap();
        }
        bench.store.get(&kept.id).unwrap();
        assert!(!dir.join("next").exists() && !dir.join("previous").exists());
        assert!(bench.changes(&kept).await.tables.is_empty());
    }
}

#[tokio::test]
async fn identifiers_never_leave_the_directory() {
    let bench = Bench::new("sqlite", SHOP).await;
    let branch = bench.create("A").await;
    for id in ["", "..", "../shop.db", ".lock", &branch.id.to_uppercase()] {
        assert!(bench.store.get(id).is_err());
        assert!(bench.store.delete(id).is_err());
    }
    assert!(resolve(&bench.store, &branch.id, "another workspace").is_err());
    assert!(
        delete(&bench.store, &bench.sessions, &branch.id, "another")
            .await
            .is_err()
    );
    assert_eq!(
        branch_of_connection(&connection_id(&branch.id)),
        Some(branch.id.as_str())
    );
    assert_eq!(branch_of_connection("branch_office"), None);
}

#[tokio::test]
async fn an_open_session_is_shared_then_closed() {
    for driver in DRIVERS {
        let bench = Bench::new(driver, SHOP).await;
        // The user works on both files while the branch is created and compared.
        let source = bench.sessions.connect(bench.source().config).await.unwrap();
        let branch = bench.create("Open").await;
        let (_, config) = resolve(&bench.store, &branch.id, WORKSPACE).unwrap();
        let work = bench.sessions.connect(config).await.unwrap();
        bench
            .sessions
            .set_saved_connection_identity(work, connection_id(&branch.id), "Open".into())
            .await;
        let session_driver = bench.sessions.get_driver(work).await.unwrap();
        session_driver
            .execute(
                work,
                "UPDATE customers SET city = 'X' WHERE id = 1",
                QueryId::new(),
            )
            .await
            .unwrap();
        assert_eq!(bench.changes(&branch).await.total.updated, 1, "{driver}");
        assert_eq!(
            bench.rows(&branch, "customers").await.source,
            SourceState::Compared
        );
        reset(&bench.store, &bench.sessions, &branch.id, WORKSPACE)
            .await
            .unwrap();
        assert!(!bench.sessions.session_exists(work).await);
        assert!(bench.sessions.ping(source).await.is_ok());
        assert_eq!(bench.changes(&branch).await.total.total(), 0);
    }
}

fn ids(plan: &BranchPlan) -> Vec<&str> {
    plan.groups.iter().map(|group| group.id.as_str()).collect()
}

#[tokio::test]
async fn masks_follow_references_rules_and_choices() {
    let schema = "
        CREATE TABLE addresses(address_id INTEGER PRIMARY KEY, zip_ok BOOLEAN, street VARCHAR);
        CREATE TABLE people(id INTEGER PRIMARY KEY, address_id INTEGER REFERENCES addresses(address_id), first_name VARCHAR, last_name VARCHAR, code VARCHAR UNIQUE,
            full_name VARCHAR GENERATED ALWAYS AS (first_name || last_name), email_code VARCHAR GENERATED ALWAYS AS (code || '@x'));
        CREATE TABLE badges(id INTEGER PRIMARY KEY, holder VARCHAR REFERENCES people(code));";
    let bench = Bench::new("sqlite", schema).await;
    let planned = async |masking: ConnectionMasking, choices: MaskChoices| {
        let source = SourceDatabase {
            masking,
            ..bench.source()
        };
        preview(&bench.sessions, &source, &choices)
            .await
            .map_err(|error| error.sanitized())
    };
    let none = ConnectionMasking::default;
    let plan = planned(none(), MaskChoices::default()).await.unwrap();
    // Identifiers and booleans keep their value, a computed column follows its
    // operands, and one that is computed from a clear column is a problem.
    let computed = r#""people"."email_code""#;
    assert_eq!(
        ids(&plan),
        [
            computed,
            r#""people"."first_name""#,
            r#""people"."last_name""#
        ]
    );
    assert_eq!(plan.groups[0].problem, Some(MaskProblem::Computed));
    assert!(plan.is_blocked());
    let mut new = bench.new_branch("Blocked");
    assert_eq!(
        bench.create_with(new).await.unwrap_err(),
        "branch_plan_blocked"
    );

    let lifted = vec![computed.to_string()];
    let choices = MaskChoices {
        lifted: lifted.clone(),
        rules: Vec::new(),
    };
    assert!(!planned(none(), choices.clone()).await.unwrap().is_blocked());
    new = bench.new_branch("Lifted");
    new.choices = choices;
    let branch = bench.create_with(new).await.unwrap();
    assert_eq!(branch.lifted[0].column, "email_code");

    // A rule on a referenced column reaches those that reference it.
    let rule = MaskRule {
        table: bench.table("badges"),
        column: "holder".into(),
        strategy: MaskStrategy::Substitute,
    };
    let choices = MaskChoices {
        lifted: Vec::new(),
        rules: vec![rule],
    };
    let plan = planned(none(), choices).await.unwrap();
    let group = &plan.groups[0];
    assert_eq!(
        (group.id.as_str(), group.reason),
        (r#""badges"."holder""#, MaskReason::Rule)
    );
    assert_eq!(group.columns.len(), 2);
    assert!(
        !plan.is_blocked(),
        "the computed column is now masked through its operand"
    );

    // What the connection masks cannot be left in a branch.
    let masking = ConnectionMasking {
        rules: vec![MaskingRule {
            table: "people".into(),
            column: "code".into(),
            mode: MaskMode::Hidden,
        }],
        mask_detected_columns: false,
    };
    let plan = planned(masking.clone(), MaskChoices::default())
        .await
        .unwrap();
    assert_eq!(plan.groups[0].reason, MaskReason::Connection);
    let choices = MaskChoices {
        lifted: vec![plan.groups[0].id.clone()],
        rules: Vec::new(),
    };
    assert_eq!(
        planned(masking, choices).await.unwrap_err(),
        "branch_mask_required"
    );
    let choices = MaskChoices {
        lifted: vec!["gone".into()],
        rules: Vec::new(),
    };
    assert_eq!(
        planned(none(), choices).await.unwrap_err(),
        "branch_plan_changed"
    );
}

#[tokio::test]
async fn schema_changes_do_not_hide_those_of_the_rows() {
    for driver in DRIVERS {
        let bench = Bench::new(driver, SHOP).await;
        let branch = bench.create("Schema").await;
        bench
            .change(
                &branch,
                "ALTER TABLE customers ADD COLUMN level INTEGER DEFAULT 3;
                 UPDATE customers SET level = 4 WHERE id = 2;
                 CREATE TABLE tags(id INTEGER PRIMARY KEY, label VARCHAR);
                 INSERT INTO tags VALUES (1, 'x');
                 DROP TABLE notes",
            )
            .await;
        let changes = bench.changes(&branch).await;
        let found: Vec<_> = changes
            .tables
            .iter()
            .map(|table| {
                (
                    table.table.name.as_str(),
                    table.status,
                    table.counts.map(|c| c.total()),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("customers", TableStatus::Kept, Some(1)),
                ("notes", TableStatus::Removed, None),
                ("tags", TableStatus::Added, Some(1)),
            ],
            "{driver}"
        );
        let page = bench.rows(&branch, "customers").await;
        assert_eq!(page.source, SourceState::Compared);
        assert_eq!(kinds(&page), [(RowChangeKind::Updated, None)]);
        assert!(page.columns[4].is_added);
        assert_eq!(
            bench.rows(&branch, "tags").await.source,
            SourceState::NewTable
        );
    }
}

async fn returned(bench: &Bench, branch: &BranchRecord) -> BranchReturn {
    write_return(&bench.store, &bench.sessions, branch, &bench.source())
        .await
        .unwrap_or_else(|error| panic!("{}: {}", bench.driver, error.sanitized()))
}

#[tokio::test]
async fn a_return_brings_back_the_changes_and_no_masked_value() {
    let schema = "
        CREATE TABLE customers(id INTEGER PRIMARY KEY, email VARCHAR, city VARCHAR, salary INTEGER, note VARCHAR, score INTEGER);
        CREATE TABLE orders(id INTEGER PRIMARY KEY, customer INTEGER REFERENCES customers(id), label VARCHAR);
        CREATE TABLE notes(line VARCHAR);
        INSERT INTO customers VALUES (1, 'alice@secret.io', 'Lyon', 1500, NULL, 1), (2, 'bob@secret.io', 'Lille', 2500, NULL, 1), (3, 'carol@secret.io', 'Metz', 3500, NULL, 1), (4, 'dan@secret.io', 'Nice', 4500, NULL, 1), (5, 'eve@secret.io', 'Pau', 5500, NULL, 1), (6, 'fred@secret.io', 'Dax', 6500, NULL, 1);
        INSERT INTO orders VALUES (1, 3, 'x')";
    for driver in DRIVERS {
        let bench = Bench::new(driver, schema).await;
        let branch = bench.create("Back").await;
        bench
            .change(
                &branch,
                "ALTER TABLE customers ADD COLUMN level INTEGER;
                 UPDATE customers SET city = 'it''s', level = 2 WHERE id = 1;
                 UPDATE customers SET email = 'real@example.com' WHERE id = 2;
                 DELETE FROM orders WHERE id = 1;
                 DELETE FROM customers WHERE id = 3;
                 UPDATE customers SET note = 'see ' || email WHERE id = 4;
                 UPDATE customers SET score = salary WHERE id = 5;
                 UPDATE customers SET city = 'Brest' WHERE id = 6;
                 INSERT INTO customers VALUES (7, 'new@example.com', 'Sète', 900, NULL, 3, 1);
                 INSERT INTO customers SELECT 8, email, city, 1, NULL, 1, 1 FROM customers WHERE id = 1;
                 INSERT INTO customers SELECT 9, 'x@example.com', city, salary, NULL, 1, 1 FROM customers WHERE id = 1;
                 INSERT INTO orders VALUES (2, 7, 'y');
                 INSERT INTO notes VALUES ('z')",
            )
            .await;
        // Row 6 also changes in the source.
        bench
            .run(
                &bench.source_path(),
                "UPDATE customers SET city = 'Toul' WHERE id = 6",
            )
            .await;

        let script = returned(&bench, &branch).await;
        for sql in [&script.data, &script.migration.up, &script.migration.down] {
            assert!(!sql.contains("masked-"), "{driver}: {sql}");
        }
        let excluded: Vec<_> = script
            .excluded_rows
            .iter()
            .map(|row| (row.key[0].clone(), row.reason))
            .collect();
        let id = |id: &str| Cell::Number(id.into());
        use ExclusionReason::*;
        assert_eq!(
            excluded,
            [
                (id("8"), MaskedValue),
                (id("9"), MaskedValue),
                (id("4"), MaskedValue),
                (id("5"), MaskedValue),
                (id("6"), ChangedInSource),
            ],
            "{driver}"
        );
        assert_eq!(script.excluded_tables[0].reason, TableExclusion::NoKey);
        assert!(script.has_unmarked_masks && !script.is_source_schema_changed);
        let counts = script.included;
        assert_eq!((counts.inserted, counts.updated, counts.deleted), (2, 2, 2));

        bench.run(&bench.source_path(), &script.migration.up).await;
        bench.run_whole(&bench.source_path(), &script.data).await;
        let read = "SELECT string_agg(coalesce(email, '') || '|' || city || '|' || salary || '|' || coalesce(level, 0), ',' ORDER BY id) FROM customers";
        let file = bench
            .sessions
            .open_file(&bench.source().config)
            .await
            .unwrap();
        let result = file
            .driver
            .execute(file.session, read, QueryId::new())
            .await
            .unwrap();
        file.close().await;
        let text = serde_json::to_string(&result.rows[0].values[0]).unwrap();
        assert_eq!(
            text,
            "\"alice@secret.io|it's|1500|2,real@example.com|Lille|2500|0,dan@secret.io|Nice|4500|0,\
             eve@secret.io|Pau|5500|0,fred@secret.io|Toul|6500|0,new@example.com|Sète|900|1\"",
            "{driver}"
        );
        // Written once, nothing is left to bring back but what was refused.
        let script = returned(&bench, &branch).await;
        assert!(script.is_source_schema_changed);
        assert_eq!(
            script.already_applied + script.included.total(),
            6,
            "{driver}"
        );
    }
}

#[tokio::test]
async fn a_table_with_a_masked_key_is_not_returned() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE t(email VARCHAR PRIMARY KEY, x INTEGER); INSERT INTO t VALUES ('a@b.c', 1), ('d@e.f', 2);
             CREATE VIEW v AS SELECT x FROM t",
        )
        .await;
        let branch = bench.create("Keys").await;
        bench
            .change(&branch, "UPDATE t SET x = 3 WHERE x = 1")
            .await;
        assert_eq!(
            bench.rows(&branch, "t").await.source,
            SourceState::KeyMasked
        );
        let script = returned(&bench, &branch).await;
        assert_eq!(script.excluded_tables[0].reason, TableExclusion::KeyMasked);
        assert!(script.data.is_empty() && script.migration.is_empty);
        let delta = compare_branch_schema(&bench.store, &bench.sessions, &branch)
            .await
            .unwrap();
        assert!(!delta.has_changes);
    }
}

/// Runs the script on the source, then reads it.
async fn applied(bench: &Bench, branch: &BranchRecord, read: &str) -> (BranchReturn, String) {
    let script = returned(bench, branch).await;
    bench.run(&bench.source_path(), &script.migration.up).await;
    bench.run_whole(&bench.source_path(), &script.data).await;
    (script, bench.read(&bench.source_path(), read).await)
}

fn reasons(script: &BranchReturn) -> Vec<(String, ExclusionReason)> {
    let key = |cell: &Cell| match cell {
        Cell::Number(text) | Cell::Text(text) => text.clone(),
        other => format!("{other:?}"),
    };
    script
        .excluded_rows
        .iter()
        .map(|row| {
            (
                format!("{}:{}", row.table.name, key(&row.key[0])),
                row.reason,
            )
        })
        .collect()
}

#[tokio::test]
async fn a_renamed_mask_never_comes_back() {
    let schema = "CREATE TABLE emp(id INTEGER PRIMARY KEY, name VARCHAR, salary INTEGER);
        INSERT INTO emp VALUES (1, 'x', 45210), (2, 'y', 61000)";
    for driver in DRIVERS {
        for change in [
            "ALTER TABLE emp RENAME COLUMN salary TO pay_eur",
            "ALTER TABLE emp RENAME TO staff",
        ] {
            let bench = Bench::new(driver, schema).await;
            let branch = bench.create("Renamed").await;
            bench.change(&branch, change).await;
            let script = returned(&bench, &branch).await;
            assert_eq!(
                script.excluded_tables[0].reason,
                TableExclusion::MaskRenamed,
                "{driver}: {change}"
            );
            assert!(script.data.is_empty(), "{driver}: {}", script.data);
        }
        // Both names change: the values themselves give the copy away.
        let bench = Bench::new(driver, schema).await;
        let branch = bench.create("Copied").await;
        bench
            .change(
                &branch,
                "CREATE TABLE staff(id INTEGER PRIMARY KEY, pay INTEGER);
                 INSERT INTO staff SELECT id, salary FROM emp;
                 INSERT INTO staff VALUES (3, 1234567)",
            )
            .await;
        let script = returned(&bench, &branch).await;
        assert_eq!(
            reasons(&script),
            [
                ("staff:1".into(), ExclusionReason::MaskedValue),
                ("staff:2".into(), ExclusionReason::MaskedValue)
            ],
            "{driver}"
        );
        assert!(script.data.contains("1234567") && script.has_unmarked_masks);
    }
}

#[tokio::test]
async fn masked_dates_are_recognised_in_another_table() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE people(id INTEGER PRIMARY KEY, dob VARCHAR, email VARCHAR);
             CREATE TABLE events(id INTEGER PRIMARY KEY, day VARCHAR);
             INSERT INTO people VALUES (1, '1984-07-21', 'ann@secret.io')",
        )
        .await;
        let branch = bench.create("Dates").await;
        bench
            .change(
                &branch,
                "INSERT INTO events SELECT 1, dob FROM people;
                 INSERT INTO events SELECT 2, substr(email, 1, 20) FROM people;
                 INSERT INTO events VALUES (3, '2026-12-28')",
            )
            .await;
        let script = returned(&bench, &branch).await;
        assert_eq!(
            reasons(&script),
            [
                ("events:1".into(), ExclusionReason::MaskedValue),
                ("events:2".into(), ExclusionReason::MaskedValue)
            ],
            "{driver}"
        );
        assert_eq!(script.included.inserted, 1);
    }
}

#[tokio::test]
async fn sensitive_numbers_are_masked_even_when_unique() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE address(address_id INTEGER PRIMARY KEY, street VARCHAR);
             CREATE TABLE p(id INTEGER PRIMARY KEY, ssn BIGINT UNIQUE, tax_id BIGINT UNIQUE, dept INTEGER, salary INTEGER,
                address_id INTEGER REFERENCES address(address_id), UNIQUE(dept, salary));
             INSERT INTO address VALUES (12345, 'x');
             INSERT INTO p VALUES (1, 987654321, 123456789, 7, 45210, 12345)",
        )
        .await;
        let branch = bench.create("Numbers").await;
        let masked: Vec<&str> = branch
            .masks
            .iter()
            .map(|mask| mask.column.as_str())
            .collect();
        assert_eq!(masked, ["salary", "ssn", "tax_id"], "{driver}");
        let path = bench.store.work_path(&branch);
        let kept = bench
            .read(&path, "SELECT count(*) FROM p WHERE ssn = 987654321 OR salary = 45210 OR address_id <> 12345")
            .await;
        assert_eq!(kept, "0", "{driver}");
    }
}

#[tokio::test]
async fn a_deletion_never_takes_away_what_the_branch_did_not_see() {
    // DuckDB has no cascade.
    let bench = Bench::new(
        "sqlite",
        "CREATE TABLE c(id INTEGER PRIMARY KEY, x INTEGER);
         CREATE TABLE o(id INTEGER PRIMARY KEY, c INTEGER REFERENCES c ON DELETE CASCADE, label TEXT);
         INSERT INTO c VALUES (1, 0), (2, 0), (3, 0), (4, 0), (5, 0);
         INSERT INTO o VALUES (10, 1, 'a'), (30, 3, 'c'), (40, 4, 'd')",
    )
    .await;
    let branch = bench.create("Cascade").await;
    bench
        .change(
            &branch,
            "UPDATE o SET c = 2 WHERE c = 1; DELETE FROM c WHERE id = 1;
             DELETE FROM c WHERE id = 3; DELETE FROM c WHERE id = 4; DELETE FROM c WHERE id = 5",
        )
        .await;
    bench
        .run(
            &bench.source_path(),
            "INSERT INTO o VALUES (31, 3, 'new'); UPDATE o SET label = 'moved' WHERE id = 40",
        )
        .await;
    let read =
        "SELECT group_concat(id || '-' || c || '-' || label) FROM (SELECT * FROM o ORDER BY id)";
    let (script, orders) = applied(&bench, &branch, read).await;
    assert_eq!(orders, "10-2-a,31-3-new,40-4-moved");
    assert_eq!(
        reasons(&script),
        [
            ("c:3".into(), ExclusionReason::Referenced),
            ("c:4".into(), ExclusionReason::Referenced),
            ("o:40".into(), ExclusionReason::ChangedInSource),
        ]
    );
    let left = bench
        .read(&bench.source_path(), "SELECT group_concat(id) FROM c")
        .await;
    assert_eq!(left, "2,3,4");
}

#[tokio::test]
async fn a_changed_key_does_not_lose_the_masked_values() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE c(id INTEGER PRIMARY KEY, email VARCHAR, city VARCHAR);
             CREATE TABLE plain(id INTEGER PRIMARY KEY, label VARCHAR);
             INSERT INTO c VALUES (5, 'eve@secret.io', 'Pau'), (6, 'fred@secret.io', 'Dax');
             INSERT INTO plain VALUES (1, 'x')",
        )
        .await;
        let branch = bench.create("Keys").await;
        bench
            .change(
                &branch,
                "UPDATE c SET id = 50, city = 'Toul' WHERE id = 5; DELETE FROM c WHERE id = 6;
                 UPDATE plain SET id = 2",
            )
            .await;
        let read = "SELECT string_agg(id || email || city, ',') FROM c";
        let (script, rows) = applied(&bench, &branch, read).await;
        assert_eq!(rows, "5eve@secret.ioPau", "{driver}");
        assert_eq!(
            reasons(&script),
            [
                ("c:50".into(), ExclusionReason::MaskedValue),
                ("c:5".into(), ExclusionReason::KeyChanged)
            ]
        );
        let plain = bench
            .read(
                &bench.source_path(),
                "SELECT string_agg(id || label, ',') FROM plain",
            )
            .await;
        assert_eq!(plain, "2x", "{driver}");
    }
}

#[tokio::test]
async fn a_script_runs_in_an_order_that_the_constraints_accept() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE tree(id INTEGER PRIMARY KEY, parent INTEGER REFERENCES tree(id));
             CREATE TABLE names(id INTEGER PRIMARY KEY, n VARCHAR UNIQUE);
             CREATE TABLE owner(id INTEGER PRIMARY KEY, email VARCHAR);
             CREATE TABLE pet(id INTEGER PRIMARY KEY, owner INTEGER REFERENCES owner(id));
             INSERT INTO tree VALUES (1, NULL); INSERT INTO tree VALUES (2, 1); INSERT INTO tree VALUES (3, 2);
             INSERT INTO names VALUES (1, 'a'), (2, 'b');
             INSERT INTO owner VALUES (1, 'ann@secret.io')",
        )
        .await;
        let branch = bench.create("Order").await;
        bench
            .change(
                &branch,
                "DELETE FROM tree WHERE id = 3; DELETE FROM tree WHERE id = 2; DELETE FROM tree WHERE id = 1;
                 INSERT INTO tree VALUES (9, NULL); INSERT INTO tree VALUES (8, 9);
                 UPDATE names SET n = 'c' WHERE id = 2; UPDATE names SET n = 'b' WHERE id = 1;
                 INSERT INTO names VALUES (3, 'a');
                 INSERT INTO owner SELECT 2, email FROM owner; INSERT INTO pet VALUES (1, 2), (2, 1)",
            )
            .await;
        let read = "SELECT string_agg(id || n, ',' ORDER BY id) FROM names";
        let (script, names) = applied(&bench, &branch, read).await;
        assert_eq!(names, "1b,2c,3a", "{driver}");
        assert_eq!(
            reasons(&script),
            [
                ("owner:2".into(), ExclusionReason::MaskedValue),
                ("pet:1".into(), ExclusionReason::ReferenceExcluded)
            ]
        );
        let tree = bench
            .read(
                &bench.source_path(),
                "SELECT string_agg(id, ',' ORDER BY id) FROM tree",
            )
            .await;
        assert_eq!(tree, "8,9", "{driver}");
        assert_eq!(script.data.starts_with("BEGIN;"), driver == "sqlite");
    }
}

#[tokio::test]
async fn a_script_never_needs_what_the_source_lacks() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE owner(code VARCHAR PRIMARY KEY, email VARCHAR);
             CREATE TABLE keyless(code VARCHAR UNIQUE);
             CREATE TABLE pet(id INTEGER PRIMARY KEY, owner VARCHAR REFERENCES owner(code),
                 tag VARCHAR REFERENCES keyless(code), nick VARCHAR UNIQUE);
             INSERT INTO owner VALUES ('a', 'ann@secret.io'), ('b', 'bob@secret.io');
             INSERT INTO pet VALUES (1, 'a', NULL, 'rex')",
        )
        .await;
        let branch = bench.create("Parents").await;
        bench
            .change(
                &branch,
                "INSERT INTO keyless VALUES ('new');
                 INSERT INTO pet VALUES (2, 'b', NULL, 'gone');
                 INSERT INTO pet VALUES (3, 'a', 'new', 'untracked');
                 INSERT INTO pet VALUES (4, 'a', NULL, 'taken');
                 INSERT INTO pet VALUES (5, 'a', NULL, 'fine')",
            )
            .await;
        bench
            .run(
                &bench.source_path(),
                "DELETE FROM owner WHERE code = 'b'; INSERT INTO pet VALUES (9, 'a', NULL, 'taken')",
            )
            .await;
        let read = "SELECT string_agg(id || nick, ',' ORDER BY id) FROM pet";
        let (script, pets) = applied(&bench, &branch, read).await;
        assert_eq!(pets, "1rex,5fine,9taken", "{driver}");
        assert_eq!(
            reasons(&script),
            [
                ("pet:2".into(), ExclusionReason::ReferenceExcluded),
                ("pet:3".into(), ExclusionReason::ReferenceExcluded),
                ("pet:4".into(), ExclusionReason::KeyTaken),
            ],
            "{driver}"
        );
    }
}

#[tokio::test]
async fn a_migration_says_what_it_deletes() {
    for driver in DRIVERS {
        let bench = Bench::new(
            driver,
            "CREATE TABLE t(id INTEGER PRIMARY KEY, label VARCHAR);
             CREATE TABLE old(id INTEGER PRIMARY KEY)",
        )
        .await;
        let branch = bench.create("Renamed").await;
        bench
            .change(
                &branch,
                "ALTER TABLE t RENAME COLUMN label TO title; ALTER TABLE old RENAME TO fresh",
            )
            .await;
        let script = returned(&bench, &branch).await;
        let deleted: Vec<&str> = script
            .migration
            .warnings
            .iter()
            .filter(|warning| warning.code == "data.deleted")
            .map(|warning| warning.params["name"].as_str())
            .collect();
        assert_eq!(deleted, ["old", "t.label"], "{driver}");
    }
}

#[tokio::test]
async fn triggers_and_virtual_tables_are_reported() {
    let bench = Bench::new(
        "sqlite",
        "CREATE TABLE t(id INTEGER PRIMARY KEY, x INTEGER);
         CREATE TABLE log(id INTEGER PRIMARY KEY, x INTEGER);
         CREATE VIRTUAL TABLE pages USING fts5(body);
         INSERT INTO t VALUES (1, 1);
         INSERT INTO pages VALUES ('one')",
    )
    .await;
    bench
        .run_whole(
            &bench.source_path(),
            "CREATE TRIGGER audit AFTER UPDATE ON t BEGIN INSERT INTO log(x) VALUES (new.x); END",
        )
        .await;
    let branch = bench.create("Triggers").await;
    let script = returned(&bench, &branch).await;
    assert!(script.excluded_tables.is_empty() && script.tables_with_triggers.is_empty());
    bench
        .change(
            &branch,
            "UPDATE t SET x = 2; INSERT INTO pages VALUES ('two')",
        )
        .await;
    let script = returned(&bench, &branch).await;
    assert_eq!(script.tables_with_triggers, [bench.table("t")]);
    assert_eq!(script.excluded_tables[0].reason, TableExclusion::Virtual);
}

#[tokio::test]
async fn keys_that_a_collation_or_an_empty_value_confuses() {
    let bench = Bench::new(
        "duckdb",
        "CREATE TABLE t(k VARCHAR COLLATE NOCASE PRIMARY KEY, v INTEGER); INSERT INTO t VALUES ('a', 1)",
    )
    .await;
    let branch = bench.create("Collation").await;
    bench.change(&branch, "INSERT INTO t VALUES ('A', 2)").await;
    let read = "SELECT string_agg(k || v, ',' ORDER BY v) FROM t";
    let (_, rows) = applied(&bench, &branch, read).await;
    assert_eq!(rows, "a1,A2");
    bench
        .change(&branch, "UPDATE t SET v = 9 WHERE v = 2")
        .await;
    assert_eq!(bench.changes(&branch).await.total.total(), 1);

    let bench = Bench::new(
        "sqlite",
        "CREATE TABLE t(a TEXT, b TEXT, v INTEGER, PRIMARY KEY(a, b));
         CREATE TABLE u(a TEXT PRIMARY KEY, v INTEGER);
         INSERT INTO t VALUES ('x', NULL, 1), ('x', NULL, 2);
         INSERT INTO u VALUES ('x', 1)",
    )
    .await;
    let branch = bench.create("Empty").await;
    assert!(bench.changes(&branch).await.tables.is_empty());
    bench
        .change(
            &branch,
            "UPDATE t SET v = 3 WHERE v = 2; UPDATE u SET v = 2",
        )
        .await;
    let changes = bench.changes(&branch).await;
    assert_eq!(changes.tables[0].keyless, Some(KeylessReason::NoKey));
    assert_eq!(changes.tables[1].counts.unwrap().updated, 1);
}

#[tokio::test]
async fn a_mask_of_the_connection_reaches_the_fields_of_a_structure() {
    let bench = Bench::new(
        "duckdb",
        "CREATE TABLE t(id INTEGER PRIMARY KEY, contact STRUCT(\"home town\" VARCHAR, email VARCHAR)[], size STRUCT(w DECIMAL(4,1), h INTEGER));
         INSERT INTO t VALUES (1, [{'home town': 'Pau', 'email': 'alice@secret.io'}], {'w': 1, 'h': 2})",
    )
    .await;
    let branch = bench.create("Fields").await;
    let masked: Vec<_> = branch
        .masks
        .iter()
        .map(|mask| (mask.column.as_str(), mask.strategy))
        .collect();
    assert_eq!(masked, [("contact", MaskStrategy::Null)]);
}

#[tokio::test]
async fn a_deleted_branch_leaves_no_data_even_without_a_keychain() {
    let bench = Bench::new("sqlite", "CREATE TABLE t(id INTEGER PRIMARY KEY)").await;
    let branch = bench.create("Gone").await;
    let locked = BranchStore::new(bench.dir.path().join("branches"), Box::new(NoKeychain));
    locked.delete(&branch.id).unwrap();
    for entry in bench.entries() {
        let left = std::fs::read_dir(bench.store.root().join(&entry)).unwrap();
        assert_eq!(left.count(), 0, "{entry}");
    }
    // The next access, once the keychain answers, finishes.
    bench.create("Next").await;
    assert_eq!(bench.entries().len(), 1);
}
