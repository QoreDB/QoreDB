// SPDX-License-Identifier: Apache-2.0

//! The proof that a table can be described, written and compared without loss:
//! what the generator writes is run by the engine, and described again.

use super::*;
use qore_drivers::schema_export::generate_tables_ddl;
use qore_sql::ddl::{
    DdlDialect, DdlScript, Renames, TableDefinition, alter_table, create_table, diff_tables,
};

struct Place {
    driver: Arc<dyn DataEngine>,
    session: SessionId,
    dialect: DdlDialect,
    namespace: Namespace,
}

impl Place {
    fn new(driver: Arc<dyn DataEngine>, session: SessionId, namespace: Namespace) -> Self {
        let dialect = DdlDialect::from_driver_id(driver.driver_id()).unwrap();
        Self {
            driver,
            session,
            dialect,
            namespace,
        }
    }

    async fn run(&self, sql: &str) {
        let result = self
            .driver
            .execute_in_namespace(
                self.session,
                Some(self.namespace.clone()),
                sql,
                QueryId::new(),
            )
            .await;
        if let Err(error) = result {
            panic!("{:?}: {error}\n{sql}", self.dialect);
        }
    }

    async fn read(&self, table: &str) -> TableDefinition {
        let schema = self
            .driver
            .describe_table(self.session, &self.namespace, table)
            .await
            .unwrap();
        TableDefinition::from_schema(&schema, &self.namespace, table)
    }

    async fn apply(&self, script: &DdlScript) {
        assert_eq!(script.unexpressed, Vec::<String>::new());
        for sql in &script.statements {
            self.run(sql).await;
        }
    }

    fn differences(&self, before: &TableDefinition, after: &TableDefinition) -> Vec<String> {
        diff_tables(before, after, self.dialect, &Renames::default())
            .iter()
            .map(|op| format!("{op:?}"))
            .collect()
    }

    /// Creates the table again from its definition alone.
    async fn survives_a_new_creation(&self, table: &str) {
        let original = self.read(table).await;
        let script = create_table(&original, self.dialect);
        self.run(&format!(
            "DROP TABLE {}",
            self.dialect.qualify(&self.namespace, table)
        ))
        .await;
        self.apply(&script).await;
        let copy = self.read(table).await;
        assert_eq!(self.differences(&original, &copy), Vec::<String>::new());
        assert_eq!(copy.key_columns(), original.key_columns());
    }

    /// Exports tables, given in an order that cannot create them, and runs the
    /// script once they are gone.
    async fn survive_an_export(&self, tables: &[&str], drops: &[String]) {
        let (mut described, mut originals) = (Vec::new(), Vec::new());
        for table in tables {
            let schema = self
                .driver
                .describe_table(self.session, &self.namespace, table)
                .await
                .unwrap();
            described.push((table.to_string(), schema));
            originals.push(self.read(table).await);
        }
        let script =
            generate_tables_ddl(&described, &self.namespace, self.driver.driver_id()).unwrap();
        for sql in drops {
            self.run(sql).await;
        }
        for sql in script.split(";\n").filter(|sql| !sql.trim().is_empty()) {
            self.run(sql).await;
        }
        for original in &originals {
            let copy = self.read(&original.table_name).await;
            assert_eq!(self.differences(original, &copy), Vec::<String>::new());
        }
    }

    /// Turns the table into what `changes` make of it by hand, using nothing
    /// but the two definitions, then back again.
    async fn follows(&self, table: &str, changes: &[&str], can_go_back: bool) {
        let before = self.read(table).await;
        let script = create_table(&before, self.dialect);
        for sql in changes {
            self.run(sql).await;
        }
        let after = self.read(table).await;
        assert_ne!(self.differences(&before, &after), Vec::<String>::new());

        let name = self.dialect.qualify(&self.namespace, table);
        self.run(&format!("DROP TABLE {name}")).await;
        self.apply(&script).await;

        let mut steps = vec![(&before, &after)];
        if can_go_back {
            steps.push((&after, &before));
        }
        for (from, to) in steps {
            let ops = diff_tables(from, to, self.dialect, &Renames::default());
            self.apply(&alter_table(to, &ops, self.dialect)).await;
            let reached = self.read(table).await;
            assert_eq!(self.differences(to, &reached), Vec::<String>::new());
        }
    }
}

/// Shortens a column that holds more than fits, then one that does not.
async fn a_shorter_type_never_truncates(place: &Place) {
    place
        .run("CREATE TABLE long (v text, c text, b text)")
        .await;
    place
        .run("INSERT INTO long VALUES ('abcdef', 'abcdef', '10101')")
        .await;
    let before = place.read("long").await;
    let shortened = |name: &str, data_type: &str| {
        let mut after = before.clone();
        for column in after
            .columns
            .iter_mut()
            .filter(|column| column.name == name)
        {
            column.data_type = data_type.to_string();
        }
        let ops = diff_tables(&before, &after, place.dialect, &Renames::default());
        alter_table(&after, &ops, place.dialect).statements
    };
    for (column, too_short, fits) in [
        ("v", "varchar(3)", "varchar(6)"),
        ("c", "char(3)", "char(6)"),
        ("b", "bit(3)", "bit(5)"),
    ] {
        let sql = &shortened(column, too_short)[0];
        let namespace = Some(place.namespace.clone());
        let refused = place
            .driver
            .execute_in_namespace(place.session, namespace, sql, QueryId::new())
            .await;
        assert!(refused.is_err(), "{:?}: {sql}", place.dialect);
        place.run(&shortened(column, fits)[0]).await;
    }
}

const POSTGRES: &[&str] = &[
    "CREATE TABLE parent (a int, b varchar(20), PRIMARY KEY (b, a))",
    r#"CREATE TABLE t (
        id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, n serial, pa int, pb varchar(20),
        price numeric(10,2) DEFAULT 1.5 CHECK (price > 0), tags text[] DEFAULT '{}',
        net numeric GENERATED ALWAYS AS (price * 2) STORED, at timestamp(3) DEFAULT now(),
        code char(3) NOT NULL UNIQUE, "odd ""col" jsonb DEFAULT '{"a": "it''s"}',
        CONSTRAINT "odd key" UNIQUE (pa, pb),
        CONSTRAINT fk FOREIGN KEY (pb, pa) REFERENCES parent (b, a)
            ON DELETE CASCADE ON UPDATE SET NULL,
        CONSTRAINT "odd name" CHECK (pa <> 3 OR pb IS NULL))"#,
    "CREATE INDEX plain ON t (pa, pb)",
    "CREATE INDEX part ON t (pa) WHERE pa > 5",
    "CREATE INDEX expr ON t (lower(pb), price DESC)",
    "COMMENT ON TABLE t IS 'it''s'",
    "COMMENT ON COLUMN t.price IS 'amount'",
];

#[tokio::test]
async fn postgres_tables_survive_their_definition() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_postgres().await,
        Service::Postgres,
        "postgres_tables_survive_their_definition",
    )?
    else {
        return Ok(());
    };
    let schema = unique_name("Defined");
    let place = Place::new(
        driver,
        session,
        Namespace::with_schema(config.database.unwrap(), schema.clone()),
    );
    place.run(&format!("CREATE SCHEMA \"{schema}\"")).await;
    for sql in POSTGRES {
        place.run(sql).await;
    }
    place.run("CREATE TYPE mood AS ENUM ('a', 'b')").await;
    place
        .run("ALTER TABLE t ADD COLUMN m mood DEFAULT 'a', ADD COLUMN c text COLLATE \"C\"")
        .await;
    place.run("CREATE INDEX words ON t USING gin (tags)").await;
    place
        .run("CREATE UNIQUE INDEX cov ON t (code) INCLUDE (price)")
        .await;
    place.survives_a_new_creation("t").await;
    let changes = [
        "ALTER TABLE t DROP COLUMN net, DROP COLUMN pb, DROP CONSTRAINT t_code_key",
        "ALTER TABLE t ADD COLUMN pb text NOT NULL DEFAULT 'x'",
        "ALTER TABLE t ALTER COLUMN price DROP DEFAULT, ALTER COLUMN price TYPE bigint",
        "ALTER TABLE t ALTER COLUMN price SET DEFAULT 4, ALTER COLUMN price SET NOT NULL",
        "ALTER TABLE t DROP CONSTRAINT t_price_check, ADD CONSTRAINT c CHECK (price > 10)",
        "ALTER TABLE t ALTER COLUMN id DROP IDENTITY, ALTER COLUMN m TYPE text",
        "ALTER TABLE t DROP CONSTRAINT t_pkey, ADD PRIMARY KEY (code, id)",
        "ALTER TABLE t ALTER COLUMN c TYPE varchar(9), ALTER COLUMN at TYPE timestamptz",
        "DROP INDEX part",
        "CREATE INDEX part ON t (pa) WHERE pa > 6",
        "COMMENT ON TABLE t IS NULL",
        "COMMENT ON COLUMN t.price IS 'other'",
    ];
    place.follows("t", &changes, true).await;
    a_shorter_type_never_truncates(&place).await;
    place
        .run("ALTER TABLE parent ADD COLUMN t bigint CONSTRAINT back REFERENCES t (id)")
        .await;
    let drops = ["DROP TABLE t, parent CASCADE".to_string()];
    place.survive_an_export(&["t", "parent"], &drops).await;
    place
        .run(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
        .await;
    Ok(())
}

#[tokio::test]
async fn cockroachdb_tables_survive_their_definition() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_cockroachdb().await,
        Service::CockroachDb,
        "cockroachdb_tables_survive_their_definition",
    )?
    else {
        return Ok(());
    };
    let schema = unique_name("Defined");
    let place = Place::new(
        driver,
        session,
        Namespace::with_schema(config.database.unwrap(), schema.clone()),
    );
    place.run(&format!("CREATE SCHEMA \"{schema}\"")).await;
    for sql in POSTGRES {
        place.run(sql).await;
    }
    place.survives_a_new_creation("t").await;
    let changes = [
        "ALTER TABLE t ADD COLUMN extra text NOT NULL DEFAULT 'x'",
        "ALTER TABLE t ALTER COLUMN price DROP DEFAULT",
        "ALTER TABLE t ALTER COLUMN price SET NOT NULL",
        "DROP INDEX t@t_code_key CASCADE",
        "DROP INDEX t@part",
        "CREATE INDEX part ON t (pa) WHERE pa > 6",
        "COMMENT ON TABLE t IS NULL",
    ];
    place.follows("t", &changes, true).await;
    place
        .run(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
        .await;
    Ok(())
}

#[tokio::test]
async fn mysql_tables_survive_their_definition() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_mysql().await,
        Service::MySql,
        "mysql_tables_survive_their_definition",
    )?
    else {
        return Ok(());
    };
    let place = Place::new(driver, session, Namespace::new(config.database.unwrap()));
    mysql_tables_survive(&place).await;
    Ok(())
}

#[tokio::test]
async fn mariadb_tables_survive_their_definition() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_mariadb().await,
        Service::MariaDb,
        "mariadb_tables_survive_their_definition",
    )?
    else {
        return Ok(());
    };
    let place = Place::new(driver, session, Namespace::new(config.database.unwrap()));
    mysql_tables_survive(&place).await;
    Ok(())
}

async fn mysql_tables_survive(place: &Place) {
    let (parent, t) = (unique_name("p"), unique_name("t"));
    let is_mariadb = place.dialect == DdlDialect::MariaDb;
    place
        .run(&format!(
            "CREATE TABLE {parent} (a int, b varchar(20), PRIMARY KEY (b, a))"
        ))
        .await;
    place
        .run(&format!(
            "CREATE TABLE {t} (
            id int unsigned AUTO_INCREMENT PRIMARY KEY, a int, b varchar(20) DEFAULT 'it''s \\ x',
            price decimal(10,2) DEFAULT 1.5 CHECK (price > 0),
            g int GENERATED ALWAYS AS (price * 2) STORED, v int AS (price + 1) VIRTUAL,
            at timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
            seen datetime ON UPDATE CURRENT_TIMESTAMP, dt datetime(3) DEFAULT CURRENT_TIMESTAMP(3), day date DEFAULT '2024-01-02',
            e enum('x','it''s') DEFAULT 'x' COMMENT 'l''e', bits bit(3) DEFAULT b'101', txt text,
            made varchar(40) DEFAULT (concat('a', 'b')), num int DEFAULT (1 + 2),
            other varchar(4) CHARACTER SET latin1, flag tinyint(1) NOT NULL DEFAULT 0,
            CONSTRAINT {t}_fk FOREIGN KEY (b, a) REFERENCES {parent} (b, a)
                ON DELETE CASCADE ON UPDATE RESTRICT,
            CONSTRAINT {t}_ck CHECK (a <> 3 OR b <> 'q'),
            KEY plain (a, b), UNIQUE KEY uniq (price), KEY prefix (txt(10)), KEY sorted (a DESC),
            FULLTEXT KEY words (txt)
        ) COMMENT = 'it''s \\'"
        ))
        .await;
    if !is_mariadb {
        place
            .run(&format!("CREATE INDEX expr ON {t} ((lower(b)), a)"))
            .await;
    }
    place.survives_a_new_creation(&t).await;
    let drop_check = if is_mariadb { "CONSTRAINT" } else { "CHECK" };
    let changes = [
        format!("ALTER TABLE {t} DROP FOREIGN KEY {t}_fk"),
        format!("ALTER TABLE {t} DROP {drop_check} {t}_ck, ADD CONSTRAINT {t}_ck CHECK (a <> 4)"),
        format!("ALTER TABLE {t} DROP COLUMN g, ADD COLUMN g int AS (price * 3) VIRTUAL"),
        format!("ALTER TABLE {t} MODIFY COLUMN a bigint NOT NULL DEFAULT 7 COMMENT 'seven'"),
        format!("ALTER TABLE {t} MODIFY COLUMN at timestamp NULL DEFAULT CURRENT_TIMESTAMP"),
        format!(
            "ALTER TABLE {t} MODIFY COLUMN seen datetime COMMENT 'last' ON UPDATE CURRENT_TIMESTAMP"
        ),
        format!("ALTER TABLE {t} ALTER COLUMN day SET DEFAULT '2025-01-02', COMMENT = ''"),
        format!("ALTER TABLE {t} DROP INDEX uniq, ADD UNIQUE KEY uniq (price, a)"),
        format!("ALTER TABLE {t} DROP COLUMN other, ADD COLUMN another json NOT NULL"),
    ];
    let changes: Vec<&str> = changes.iter().map(String::as_str).collect();
    place.follows(&t, &changes, true).await;
    let drops = [&t, &parent].map(|table| format!("DROP TABLE {table}"));
    place.survive_an_export(&[&t, &parent], &drops).await;
    place.run(&format!("DROP TABLE {t}")).await;
    place.run(&format!("DROP TABLE {parent}")).await;
}

#[tokio::test]
async fn sqlite_tables_survive_their_definition() -> EngineResult<()> {
    let driver = Arc::new(SqliteDriver::new());
    let mut config = mysql_config();
    config.driver = "sqlite".into();
    let file = tempfile::NamedTempFile::new().unwrap();
    config.host = file.path().display().to_string();
    config.database = None;
    let session = driver.connect(&config).await?;
    let place = Place::new(driver, session, Namespace::new("main"));
    for sql in [
        "CREATE TABLE parent (a INT, b TEXT, PRIMARY KEY (b, a))",
        "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, pa INT, pb TEXT COLLATE NOCASE,
            price DECIMAL(10,2) DEFAULT 1.5 CHECK (price > 0), \"odd \"\"col\" TEXT DEFAULT 'it''s',
            g INT GENERATED ALWAYS AS (price * 2) STORED, v AS (price + 1), at TEXT DEFAULT (datetime('now')),
            UNIQUE (pa, pb), CONSTRAINT fk FOREIGN KEY (pb, pa) REFERENCES parent (b, a) ON DELETE CASCADE)",
        "CREATE INDEX plain ON t (pa, pb)",
        "CREATE INDEX part ON t (pa) WHERE pa > 5",
        "CREATE UNIQUE INDEX expr ON t (lower(pb), price DESC)",
    ] {
        place.run(sql).await;
    }
    place.survives_a_new_creation("t").await;
    let changes = [
        "ALTER TABLE t ADD COLUMN owner INT REFERENCES t (id) ON DELETE SET NULL",
        "ALTER TABLE t ADD COLUMN n TEXT NOT NULL DEFAULT 'x'",
        "DROP INDEX part",
        "ALTER TABLE t DROP COLUMN \"odd \"\"col\"",
        "CREATE INDEX part ON t (n) WHERE pa > 6",
    ];
    place.follows("t", &changes, false).await;
    Ok(())
}

#[tokio::test]
async fn duckdb_tables_survive_their_definition() -> EngineResult<()> {
    let driver = Arc::new(DuckDbDriver::new());
    let mut config = mysql_config();
    config.driver = "duckdb".into();
    config.host = ":memory:".into();
    config.database = None;
    let session = driver.connect(&config).await?;
    let place = Place::new(driver, session, Namespace::with_schema("memory", "main"));
    for sql in [
        "CREATE TABLE parent (a INT, b VARCHAR, PRIMARY KEY (b, a))",
        "CREATE TABLE t (id INT PRIMARY KEY, x DECIMAL(10,2) DEFAULT 1.5 CHECK (x > 0),
            z VARCHAR DEFAULT 'it''s', g INT GENERATED ALWAYS AS (id * 2) VIRTUAL, pa INT, pb VARCHAR,
            tags VARCHAR[], UNIQUE (x, z), FOREIGN KEY (pb, pa) REFERENCES parent (b, a))",
        "CREATE INDEX plain ON t (z, x)",
        "CREATE INDEX expr ON t (lower(z))",
        "COMMENT ON COLUMN t.x IS 'amount'",
        "COMMENT ON TABLE t IS 'things'",
    ] {
        place.run(sql).await;
    }
    place.survives_a_new_creation("t").await;

    place
        .run("CREATE TABLE free (id INT, x DECIMAL(10,2) DEFAULT 1.5, z VARCHAR)")
        .await;
    let changes = [
        "ALTER TABLE free DROP COLUMN z",
        "ALTER TABLE free ALTER COLUMN x TYPE BIGINT",
        "ALTER TABLE free ALTER COLUMN x DROP DEFAULT",
        "ALTER TABLE free ADD COLUMN n INT DEFAULT 4",
        "ALTER TABLE free ALTER COLUMN n SET NOT NULL",
        "COMMENT ON COLUMN free.x IS 'other'",
        "CREATE INDEX free_n ON free (n)",
    ];
    place.follows("free", &changes, true).await;
    Ok(())
}

#[tokio::test]
async fn sqlserver_tables_survive_their_definition() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_sqlserver().await,
        Service::SqlServer,
        "sqlserver_tables_survive_their_definition",
    )?
    else {
        return Ok(());
    };
    let schema = unique_name("Defined");
    let place = Place::new(
        driver,
        session,
        Namespace::with_schema(config.database.unwrap(), schema.clone()),
    );
    let (parent, t) = (format!("[{schema}].parent"), format!("[{schema}].t"));
    place.run(&format!("CREATE SCHEMA [{schema}]")).await;
    place
        .run(&format!(
            "CREATE TABLE {parent} (a int, b varchar(20), PRIMARY KEY (b, a))"
        ))
        .await;
    place
        .run(&format!(
            "CREATE TABLE {t} (
            id bigint IDENTITY(100,5) CONSTRAINT chosen PRIMARY KEY NONCLUSTERED,
            pa int, pb varchar(20), name nvarchar(50) NOT NULL DEFAULT N'it''s', big nvarchar(max),
            price decimal(10,2) DEFAULT 1.5 CHECK (price > 0), raw varbinary(8), f float, r real,
            net AS (price * 2) PERSISTED, live AS (pa + 1), at datetime2(3) DEFAULT sysdatetime(),
            code char(3) COLLATE Latin1_General_BIN NOT NULL UNIQUE, flag bit NOT NULL DEFAULT 0,
            [odd ]]col] uniqueidentifier DEFAULT newid(),
            CONSTRAINT [odd key {schema}] UNIQUE (pa, pb DESC),
            CONSTRAINT [fk {schema}] FOREIGN KEY (pb, pa) REFERENCES {parent} (b, a)
                ON DELETE CASCADE ON UPDATE SET NULL,
            CONSTRAINT [odd name {schema}] CHECK (pa <> 3 OR pb IS NULL))"
        ))
        .await;
    let comment = format!("N'SCHEMA', N'{schema}', N'TABLE', N't'");
    for sql in [
        format!("CREATE CLUSTERED INDEX clu ON {t} (name)"),
        format!("CREATE INDEX plain ON {t} (pa, pb)"),
        format!("CREATE INDEX part ON {t} (pa) WHERE pa > 5"),
        format!("CREATE UNIQUE INDEX incl ON {t} (pb DESC) INCLUDE (price, name) WHERE pa > 5"),
        format!("CREATE NONCLUSTERED COLUMNSTORE INDEX col ON {t} (pa, price)"),
        format!("EXEC sp_addextendedproperty N'MS_Description', N'it''s é', {comment}"),
        format!(
            "EXEC sp_addextendedproperty N'MS_Description', N'amount', {comment}, N'COLUMN', N'price'"
        ),
    ] {
        place.run(&sql).await;
    }
    let schema_read = place
        .driver
        .describe_table(session, &place.namespace, "t")
        .await?;
    assert_eq!(schema_read.gaps, Some(Vec::new()));
    let read = place.read("t").await;
    let column = |name: &str| {
        let column = read.columns.iter().find(|column| column.name == name);
        column.map(|column| (column.data_type.as_str(), column.default_value.as_deref()))
    };
    assert_eq!(column("name"), Some(("nvarchar(50)", Some("(N'it''s')"))));
    assert_eq!(column("big"), Some(("nvarchar(max)", None)));
    assert_eq!(column("price"), Some(("decimal(10,2)", Some("((1.5))"))));
    assert_eq!(
        column("at"),
        Some(("datetime2(3)", Some("(sysdatetime())")))
    );
    assert_eq!(column("r"), Some(("real", None)));
    assert_eq!(read.foreign_keys.len(), 1);
    assert_eq!(read.foreign_keys[0].columns, ["pb", "pa"]);

    place.survives_a_new_creation("t").await;
    let changes = [
        format!("ALTER TABLE {t} DROP CONSTRAINT [odd key {schema}]"),
        format!("ALTER TABLE {t} DROP COLUMN net, live"),
        format!("ALTER TABLE {t} ADD extra nvarchar(10) NOT NULL DEFAULT N'x'"),
        format!("ALTER TABLE {t} ADD CONSTRAINT more CHECK (len(extra) > 0)"),
        format!("DROP INDEX part ON {t}"),
        format!("CREATE INDEX part ON {t} (pa) WHERE pa > 6"),
        format!("ALTER TABLE {t} ALTER COLUMN big nvarchar(100) NOT NULL"),
        format!("ALTER TABLE {t} ADD DEFAULT N'y' FOR big"),
        format!("ALTER TABLE {t} DROP CONSTRAINT chosen"),
        format!("ALTER TABLE {t} ADD CONSTRAINT other PRIMARY KEY (id, code)"),
        format!("EXEC sp_dropextendedproperty N'MS_Description', {comment}"),
        format!(
            "EXEC sp_updateextendedproperty N'MS_Description', N'other', {comment}, N'COLUMN', N'price'"
        ),
    ];
    let changes: Vec<&str> = changes.iter().map(String::as_str).collect();
    place.follows("t", &changes, true).await;
    for sql in [
        format!("DROP TABLE {t}"),
        format!("DROP TABLE {parent}"),
        format!("DROP SCHEMA [{schema}]"),
    ] {
        place.run(&sql).await;
    }
    Ok(())
}
