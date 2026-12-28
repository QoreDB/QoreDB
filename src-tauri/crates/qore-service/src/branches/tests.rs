// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::vault::backend::{CredentialProvider, MockProvider};
use qore_core::DriverRegistry;
use qore_core::branch::{Cell, CopyProgress, RowChangeKind, TableRef};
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
        bench.run(&bench.source_path(), &script.data).await;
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
