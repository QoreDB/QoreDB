// SPDX-License-Identifier: BUSL-1.1

//! The proof that a generated migration does what the schemas say: it is run on
//! the engine from the first schema, and the result captured again.

use qore_service::schema_diff::{
    CompareOptions, SchemaSnapshot, capture_schema, compare_schemas, generate_migration,
};
use qore_sql::migration_split::split_migration_statements;

use super::*;

/// The tables of one test, on a server that other tests use too.
struct Place {
    driver: Arc<dyn DataEngine>,
    session: SessionId,
    namespace: Namespace,
    prefix: String,
}

impl Place {
    async fn run(&self, sql: &str) {
        let sql = sql.replace("{p}", &self.prefix);
        let result = self
            .driver
            .execute_in_namespace(
                self.session,
                Some(self.namespace.clone()),
                &sql,
                QueryId::new(),
            )
            .await;
        if let Err(error) = result {
            panic!("{}: {error}\n{sql}", self.driver.driver_id());
        }
    }

    async fn run_all(&self, statements: &[&str]) {
        for sql in statements {
            self.run(sql).await;
        }
    }

    async fn run_script(&self, script: &str) {
        let statements = split_migration_statements(self.driver.driver_id(), script).unwrap();
        for statement in &statements {
            self.run(statement.text).await;
        }
    }

    async fn capture(&self) -> SchemaSnapshot {
        let is_own = |key: &str| {
            key.contains(&self.prefix)
                && self
                    .namespace
                    .schema
                    .as_ref()
                    .is_none_or(|schema| key.contains(&format!(".{schema}.")))
        };
        let mut last_error = String::new();
        // Another test that creates a table meanwhile makes the list unusable.
        for _ in 0..50 {
            let captured = capture_schema(
                Arc::clone(&self.driver),
                self.session,
                Some(&self.namespace.database),
            )
            .await;
            match captured {
                Ok(captured) => {
                    assert!(!captured.failed_tables.iter().any(|key| is_own(key)));
                    let mut snapshot = captured.snapshot;
                    snapshot.tables.retain(|key, _| is_own(key));
                    return snapshot;
                }
                Err(error) => last_error = error.sanitized(),
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("{}: {last_error}", self.driver.driver_id());
    }

    async fn assert_is(&self, expected: &SchemaSnapshot, step: &str, script: &str) {
        let delta = compare_schemas(expected, &self.capture().await, &CompareOptions::default());
        let changes = delta.unwrap().changes;
        assert!(
            changes.is_empty(),
            "{} {step}: {changes:#?}\n{script}",
            self.driver.driver_id()
        );
    }

    /// `drops` empties what `setup` and `changes` create.
    async fn migrates(&self, setup: &[&str], changes: &[&str], drops: &[&str]) {
        self.run_all(setup).await;
        let before = self.capture().await;
        self.run_all(changes).await;
        let after = self.capture().await;
        let migration = generate_migration(&before, &after).unwrap();
        assert_eq!(migration.unexpressed, Vec::<String>::new());
        assert!(!migration.is_empty);

        self.run_all(drops).await;
        self.run_all(setup).await;
        self.run_script(&migration.up).await;
        self.assert_is(&after, "up", &migration.up).await;

        self.run_script(&migration.down).await;
        // What a person does after reviewing the lossy part.
        let (_, lossy) = migration
            .down
            .split_once("before applying.\n")
            .expect("a dropped table and a dropped column");
        let reviewed: Vec<&str> = lossy
            .lines()
            .map(|line| line.trim_start_matches("-- "))
            .collect();
        self.run_script(&reviewed.join("\n")).await;
        self.assert_is(&before, "down", &migration.down).await;
        self.run_script(&migration.up).await;
        self.assert_is(&after, "up again", &migration.up).await;
        self.run_all(drops).await;
    }
}

impl Place {
    /// Every change of `changes` shows, one by one, and a table without any has
    /// nothing to show.
    async fn tells_apart(&self, setup: &[&str], changes: &[&str], drops: &[&str]) {
        self.run_all(setup).await;
        let mut before = self.capture().await;
        let same = compare_schemas(&before, &before, &CompareOptions::default()).unwrap();
        assert!(!same.has_changes && same.uncompared.is_empty(), "{same:#?}");
        for change in changes {
            self.run(change).await;
            let after = self.capture().await;
            let delta = compare_schemas(&before, &after, &CompareOptions::default()).unwrap();
            assert!(
                delta.has_changes || !delta.uncompared.is_empty(),
                "{}: {change}",
                self.driver.driver_id()
            );
            before = after;
        }
        self.run_all(drops).await;
    }
}

const SETUP: &[&str] = &[
    "CREATE TABLE {p}customers (id int NOT NULL PRIMARY KEY, name varchar(20) DEFAULT 'it''s', city varchar(30))",
    "CREATE TABLE {p}notes (id int NOT NULL PRIMARY KEY, customer_id int, CONSTRAINT {p}notes_fk FOREIGN KEY (customer_id) REFERENCES {p}customers (id))",
    "CREATE TABLE {p}orders (id int NOT NULL PRIMARY KEY, customer_id int, total decimal(10,2), note varchar(50), CONSTRAINT {p}orders_fk FOREIGN KEY (customer_id) REFERENCES {p}customers (id))",
    "CREATE INDEX {p}by_note ON {p}orders (note, total)",
    "CREATE INDEX {p}by_customer ON {p}orders (customer_id)",
    "CREATE INDEX {p}by_owner ON {p}notes (customer_id)",
];

/// Two new tables that point to each other, a table and a column that go, a
/// key to a table that did not exist.
const CHANGES: &[&str] = &[
    "DROP TABLE {p}notes",
    "CREATE TABLE {p}regions (id int NOT NULL PRIMARY KEY, label varchar(10) NOT NULL)",
    "ALTER TABLE {p}customers ADD region_id int",
    "CREATE INDEX {p}by_region ON {p}customers (region_id)",
    "ALTER TABLE {p}customers ADD CONSTRAINT {p}region_fk FOREIGN KEY (region_id) REFERENCES {p}regions (id) ON DELETE CASCADE",
    "ALTER TABLE {p}orders ADD status varchar(10) DEFAULT 'new' NOT NULL",
    "ALTER TABLE {p}orders ADD CONSTRAINT {p}positive CHECK (total > 0)",
    "CREATE TABLE {p}teams (id int NOT NULL PRIMARY KEY, lead_id int)",
    "CREATE INDEX {p}by_lead ON {p}teams (lead_id)",
    "CREATE TABLE {p}members (id int NOT NULL PRIMARY KEY, team_id int, CONSTRAINT {p}team_fk FOREIGN KEY (team_id) REFERENCES {p}teams (id))",
    "CREATE INDEX {p}by_team ON {p}members (team_id)",
    "ALTER TABLE {p}teams ADD CONSTRAINT {p}lead_fk FOREIGN KEY (lead_id) REFERENCES {p}members (id)",
];

const LAST_DROPS: &[&str] = &[
    "DROP TABLE {p}members",
    "DROP TABLE {p}teams",
    "DROP TABLE {p}orders",
    "DROP TABLE {p}customers",
    "DROP TABLE {p}regions",
];

fn followed_by<'a>(some: &[&'a str], others: &[&'a str]) -> Vec<&'a str> {
    some.iter().chain(others).copied().collect()
}

async fn postgres_family_follows(
    driver: Arc<dyn DataEngine>,
    session: SessionId,
    database: String,
    more: &[&'static str],
) {
    let schema = unique_name("Moved");
    let place = Place {
        driver,
        session,
        namespace: Namespace::with_schema(database, &schema),
        prefix: "m_".into(),
    };
    place.run(&format!("CREATE SCHEMA \"{schema}\"")).await;
    let changes = followed_by(CHANGES, more);
    let drops = followed_by(
        &["ALTER TABLE {p}teams DROP CONSTRAINT {p}lead_fk"],
        LAST_DROPS,
    );
    place.migrates(SETUP, &changes, &drops).await;
    place
        .run(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
        .await;
}

#[tokio::test]
async fn postgres_schemas_follow_their_migration() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_postgres().await,
        Service::Postgres,
        "postgres_schemas_follow_their_migration",
    )?
    else {
        return Ok(());
    };
    let changes = [
        "ALTER TABLE {p}orders DROP COLUMN note",
        "CREATE INDEX {p}by_note ON {p}orders (lower(status)) WHERE total > 10",
        "ALTER TABLE {p}orders ALTER total TYPE numeric(12,4)",
        "ALTER TABLE {p}customers ALTER name SET NOT NULL, ALTER name DROP DEFAULT",
        "COMMENT ON COLUMN {p}orders.total IS 'it''s taxed; -- all of it'",
    ];
    postgres_family_follows(driver, session, config.database.unwrap(), &changes).await;
    Ok(())
}

#[tokio::test]
async fn postgres_changes_that_no_migration_writes_are_told() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_postgres().await,
        Service::Postgres,
        "postgres_changes_that_no_migration_writes_are_told",
    )?
    else {
        return Ok(());
    };
    let schema = unique_name("told");
    let place = Place {
        driver,
        session,
        namespace: Namespace::with_schema(config.database.unwrap(), &schema),
        prefix: format!("{schema}."),
    };
    place
        .tells_apart(
            &[
                &format!("CREATE SCHEMA {schema}"),
                "CREATE TYPE {p}mood AS ENUM ('sad', 'it''s ok')",
                "CREATE DOMAIN {p}price AS numeric(10,2) CHECK (VALUE > 0)",
                "CREATE TABLE {p}t (id int GENERATED ALWAYS AS IDENTITY, m {p}mood[], p {p}price)",
            ],
            &[
                "ALTER TYPE {p}mood ADD VALUE 'happy'",
                "ALTER DOMAIN {p}price ADD CONSTRAINT most CHECK (VALUE < 10)",
                "ALTER TABLE {p}t ALTER id SET INCREMENT BY 10",
                "ALTER TABLE {p}t ADD CONSTRAINT own CHECK (id > 0) NO INHERIT",
            ],
            &[&format!("DROP SCHEMA {schema} CASCADE")],
        )
        .await;
    Ok(())
}

#[tokio::test]
async fn cockroachdb_schemas_follow_their_migration() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_cockroachdb().await,
        Service::CockroachDb,
        "cockroachdb_schemas_follow_their_migration",
    )?
    else {
        return Ok(());
    };
    let changes = [
        "DROP INDEX {p}orders@{p}by_note",
        "ALTER TABLE {p}orders DROP COLUMN note",
        "CREATE INDEX {p}by_note ON {p}orders (lower(status)) WHERE total > 10",
        "ALTER TABLE {p}customers ALTER name SET NOT NULL, ALTER name DROP DEFAULT",
        "COMMENT ON COLUMN {p}orders.total IS 'it''s taxed; -- all of it'",
    ];
    postgres_family_follows(driver, session, config.database.unwrap(), &changes).await;
    Ok(())
}

async fn mysql_family_follows(driver: Arc<dyn DataEngine>, session: SessionId, database: String) {
    let place = Place {
        driver,
        session,
        namespace: Namespace::new(database),
        prefix: format!("{}_", unique_name("moved")),
    };
    let changes = followed_by(
        CHANGES,
        &[
            "DROP INDEX {p}by_note ON {p}orders",
            "ALTER TABLE {p}orders DROP COLUMN note",
            "CREATE UNIQUE INDEX {p}by_note ON {p}orders (status(5), total)",
            "ALTER TABLE {p}orders MODIFY total decimal(12,4) COMMENT 'it''s taxed \\'",
            "ALTER TABLE {p}customers MODIFY name varchar(20) NOT NULL",
        ],
    );
    let drops = followed_by(
        &["ALTER TABLE {p}teams DROP FOREIGN KEY {p}lead_fk"],
        LAST_DROPS,
    );
    place.migrates(SETUP, &changes, &drops).await;

    let is_mariadb = place.driver.driver_id() == "mariadb";
    let mut told = vec![
        "ALTER TABLE {p}t ENGINE = MyISAM",
        "ALTER TABLE {p}t CONVERT TO CHARACTER SET latin2",
        "ALTER TABLE {p}t ADD COLUMN h int INVISIBLE",
    ];
    told.push(match is_mariadb {
        true => "ALTER TABLE {p}t ALTER INDEX by_a IGNORED",
        false => "ALTER TABLE {p}t ALTER INDEX by_a INVISIBLE",
    });
    place
        .tells_apart(
            &["CREATE TABLE {p}t (id int PRIMARY KEY, a varchar(20), KEY by_a (a))"],
            &told,
            &["DROP TABLE {p}t"],
        )
        .await;

    // What each needs of the other: a computed column of the ones it reads, a
    // counter of its key.
    let setup = [
        "CREATE TABLE {p}keys (id int NOT NULL AUTO_INCREMENT, tenant int NOT NULL, \
         base int, twice int GENERATED ALWAYS AS (base * 2) VIRTUAL, \
         more int GENERATED ALWAYS AS (twice + 1) VIRTUAL, tag binary(3) DEFAULT 'abc', \
         PRIMARY KEY (id))",
        "CREATE TABLE {p}late (id int NOT NULL)",
        "CREATE TABLE {p}notes (id int PRIMARY KEY, body varchar(20))",
    ];
    let changes = [
        "ALTER TABLE {p}keys DROP PRIMARY KEY, ADD PRIMARY KEY (id, tenant)",
        "ALTER TABLE {p}keys DROP COLUMN more, DROP COLUMN twice, DROP COLUMN base",
        "ALTER TABLE {p}keys ADD COLUMN code varbinary(20) DEFAULT 'abc'",
        "ALTER TABLE {p}late MODIFY id int NOT NULL AUTO_INCREMENT PRIMARY KEY",
        "DROP TABLE {p}notes",
    ];
    let drops = [
        "DROP TABLE {p}keys",
        "DROP TABLE {p}late",
        "DROP TABLE IF EXISTS {p}notes",
    ];
    place.migrates(&setup, &changes, &drops).await;
}

#[tokio::test]
async fn mysql_schemas_follow_their_migration() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_mysql().await,
        Service::MySql,
        "mysql_schemas_follow_their_migration",
    )?
    else {
        return Ok(());
    };
    mysql_family_follows(driver, session, config.database.unwrap()).await;
    Ok(())
}

#[tokio::test]
async fn mariadb_schemas_follow_their_migration() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_mariadb().await,
        Service::MariaDb,
        "mariadb_schemas_follow_their_migration",
    )?
    else {
        return Ok(());
    };
    mysql_family_follows(driver, session, config.database.unwrap()).await;
    Ok(())
}

#[tokio::test]
async fn sqlserver_schemas_follow_their_migration() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_sqlserver().await,
        Service::SqlServer,
        "sqlserver_schemas_follow_their_migration",
    )?
    else {
        return Ok(());
    };
    let place = Place {
        driver,
        session,
        namespace: Namespace::with_schema(config.database.unwrap(), "dbo"),
        prefix: format!("{}_", unique_name("moved")),
    };
    // Its own names for the keys would differ from one creation to the next.
    let changes = followed_by(
        CHANGES,
        &[
            "DROP INDEX {p}by_note ON {p}orders",
            "ALTER TABLE {p}orders DROP COLUMN note",
            "CREATE UNIQUE INDEX {p}by_note ON {p}orders (status) INCLUDE (customer_id) WHERE status = 'new'",
        ],
    );
    let drops = followed_by(
        &["ALTER TABLE {p}teams DROP CONSTRAINT {p}lead_fk"],
        LAST_DROPS,
    );
    place.migrates(SETUP, &changes, &drops).await;
    place
        .tells_apart(
            &[
                "CREATE TABLE {p}t (id int NOT NULL, a int)",
                "CREATE INDEX by_a ON {p}t (a)",
            ],
            &[
                "ALTER INDEX by_a ON {p}t DISABLE",
                "CREATE UNIQUE INDEX by_id ON {p}t (id) WITH (IGNORE_DUP_KEY = ON)",
            ],
            &["DROP TABLE {p}t"],
        )
        .await;
    Ok(())
}

#[tokio::test]
async fn sqlite_schemas_follow_their_migration() -> EngineResult<()> {
    let driver = Arc::new(SqliteDriver::new());
    let mut config = mysql_config();
    config.driver = "sqlite".into();
    let file = tempfile::NamedTempFile::new().unwrap();
    config.host = file.path().display().to_string();
    config.database = None;
    let session = driver.connect(&config).await?;
    let namespace = driver.list_namespaces(session).await?.remove(0);
    let place = Place {
        driver,
        session,
        namespace,
        prefix: "m_".into(),
    };
    let changes = [
        "DROP TABLE {p}notes",
        "CREATE TABLE {p}regions (id int NOT NULL PRIMARY KEY, label varchar(10) NOT NULL)",
        "ALTER TABLE {p}customers ADD region_id int REFERENCES {p}regions (id) ON DELETE CASCADE",
        "ALTER TABLE {p}orders ADD status varchar(10) DEFAULT 'new' NOT NULL",
        "DROP INDEX {p}by_note",
        "ALTER TABLE {p}orders DROP COLUMN note",
        "CREATE UNIQUE INDEX {p}by_note ON {p}orders (lower(status)) WHERE total > 0",
        "CREATE TABLE {p}teams (id int NOT NULL PRIMARY KEY, lead_id int REFERENCES {p}members (id))",
        "CREATE TABLE {p}members (id int NOT NULL PRIMARY KEY, team_id int REFERENCES {p}teams (id))",
    ];
    place.migrates(SETUP, &changes, LAST_DROPS).await;
    Ok(())
}

/// DuckDB takes no change on a table that another one points to, so none does.
#[tokio::test]
async fn duckdb_schemas_follow_their_migration() -> EngineResult<()> {
    let driver = Arc::new(DuckDbDriver::new());
    let mut config = mysql_config();
    config.driver = "duckdb".into();
    config.host = ":memory:".into();
    config.database = None;
    let session = driver.connect(&config).await?;
    driver
        .execute(session, "CREATE SCHEMA app", QueryId::new())
        .await?;
    let place = Place {
        driver,
        session,
        // The way this driver lists its schemas.
        namespace: Namespace::new("app"),
        prefix: "m_".into(),
    };
    let setup = [
        "CREATE TABLE {p}notes (id int PRIMARY KEY, body varchar)",
        "CREATE TABLE {p}orders (id int PRIMARY KEY, total decimal(10,2), code varchar, note varchar DEFAULT 'it''s')",
    ];
    let changes = [
        "DROP TABLE {p}notes",
        "ALTER TABLE {p}orders ADD status varchar DEFAULT 'new'",
        "ALTER TABLE {p}orders ALTER total TYPE decimal(12,4)",
        "ALTER TABLE {p}orders ALTER code TYPE varchar COLLATE nocase",
        "ALTER TABLE {p}orders DROP note",
        "COMMENT ON TABLE {p}orders IS 'it''s taxed'",
        "CREATE TABLE {p}teams (id int PRIMARY KEY)",
        "CREATE TABLE {p}members (id int PRIMARY KEY, team int REFERENCES {p}teams (id))",
        "CREATE INDEX by_team ON {p}members (team)",
    ];
    let drops = [
        "DROP TABLE {p}members",
        "DROP TABLE {p}teams",
        "DROP TABLE {p}orders",
    ];
    place.migrates(&setup, &changes, &drops).await;
    Ok(())
}
