// SPDX-License-Identifier: BUSL-1.1

//! Federated queries against real sources: what each driver sends back decides
//! the types DuckDB computes with.

use qore_service::context::ServiceContext;
use qore_service::federation::manager::{cancel_federation, execute_federation};
use qore_service::federation::types::{AliasEntry, ConnectionAliasMap, FederationQueryOptions};

use super::*;

struct Sources {
    ctx: ServiceContext,
    aliases: ConnectionAliasMap,
}

impl Sources {
    fn new() -> Self {
        Self {
            ctx: ServiceContext::new(),
            aliases: ConnectionAliasMap::new(),
        }
    }

    /// `false` when the service is not running and not required.
    async fn add(
        &mut self,
        alias: &str,
        config: ConnectionConfig,
        service: Option<Service>,
        script: &[&str],
    ) -> EngineResult<bool> {
        let session = self.ctx.session_manager.connect(config).await;
        let session = match (session, service) {
            (session, Some(service)) => match connect_or_skip(session, service, "federation")? {
                Some(session) => session,
                None => return Ok(false),
            },
            (session, None) => session?,
        };
        let driver = self.ctx.session_manager.get_driver(session).await?;
        for statement in script {
            driver.execute(session, statement, QueryId::new()).await?;
        }
        self.aliases.insert(
            alias.to_string(),
            AliasEntry {
                session_id: session,
                driver_id: driver.driver_id().to_string(),
                display_name: alias.to_string(),
            },
        );
        Ok(true)
    }

    async fn run(&self, sql: &str, options: FederationQueryOptions) -> EngineResult<String> {
        let (result, _) =
            execute_federation(sql, &self.aliases, &self.ctx.session_manager, &options).await?;
        let rows: Vec<_> = result.rows.iter().map(|row| &row.values).collect();
        Ok(serde_json::to_string(&rows).unwrap())
    }

    async fn read(&self, sql: &str) -> String {
        self.run(sql, FederationQueryOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }
}

fn sqlite_config(dir: &tempfile::TempDir) -> ConnectionConfig {
    let mut config = postgres_config();
    config.driver = "sqlite".to_string();
    config.host = dir.path().join("fed.db").to_string_lossy().into_owned();
    config.database = None;
    config
}

#[tokio::test]
async fn postgres_sources_keep_their_schema_and_decimals() -> EngineResult<()> {
    let schema = unique_name("fed");
    let mut sources = Sources::new();
    let script = [
        format!("CREATE SCHEMA {schema}"),
        format!(
            "CREATE TABLE {schema}.emp (id int, name text, boss int, price numeric(10,2), r real)"
        ),
        format!(
            "INSERT INTO {schema}.emp VALUES (1, 'ann', null, 19.99, 0.1), (2, 'bob', 1, 100, 2), (3, 'cid', 1, 9.5, 3)"
        ),
        format!("CREATE TABLE {schema}.nothing (id int, label text)"),
    ];
    let script: Vec<&str> = script.iter().map(String::as_str).collect();
    if !sources
        .add("pg", postgres_config(), Some(Service::Postgres), &script)
        .await?
    {
        return Ok(());
    }
    let emp = format!("pg.{schema}.emp");
    assert_eq!(
        sources
            .read(&format!("SELECT sum(price), max(price) FROM {emp}"))
            .await,
        r#"[["129.49","100.00"]]"#
    );
    assert_eq!(
        sources
            .read(&format!(
                "SELECT a.name, b.name FROM {emp} a JOIN {emp} b ON a.boss = b.id WHERE b.name = 'ann' ORDER BY 1"
            ))
            .await,
        r#"[["bob","ann"],["cid","ann"]]"#
    );
    assert_eq!(
        sources
            .read(&format!(
                "SELECT emp.NAME FROM {emp} WHERE emp.ID IN (SELECT boss FROM {emp})"
            ))
            .await,
        r#"[["ann"]]"#
    );
    assert_eq!(
        sources
            .read(&format!(
                "SELECT count(*), max(n.label) FROM pg.{schema}.nothing n"
            ))
            .await,
        r#"[[0,null]]"#
    );
    // Never the table of `public` in its place.
    let missing = format!("SELECT * FROM pg.{schema}_missing.emp");
    assert!(
        sources
            .run(&missing, FederationQueryOptions::default())
            .await
            .is_err()
    );
    let session = sources.aliases["pg"].session_id;
    let driver = sources.ctx.session_manager.get_driver(session).await?;
    let drop = format!("DROP SCHEMA {schema} CASCADE");
    driver.execute(session, &drop, QueryId::new()).await?;
    Ok(())
}

#[tokio::test]
async fn mysql_sources_keep_their_numbers_and_their_case() -> EngineResult<()> {
    let table = unique_name("fed");
    let mut sources = Sources::new();
    let create = format!(
        "CREATE TABLE {table} (id int unsigned, big bigint unsigned, status varchar(20) COLLATE utf8mb4_general_ci, d decimal(10,2), f float, y year)"
    );
    let insert = format!(
        "INSERT INTO {table} VALUES (9, 1, 'paid', 19.99, 1.5, 2026), (10, 18446744073709551615, 'Paid', 1, 2, 2025), (100, 2, 'open', 0.01, 0.1, 1999), (2, 3, NULL, NULL, NULL, NULL)"
    );
    let config = mysql_config();
    let database = config.database.clone().unwrap();
    if !sources
        .add("my", config, Some(Service::MySql), &[&create, &insert])
        .await?
    {
        return Ok(());
    }
    let from = format!("FROM my.{database}.{table} t");
    for (what, expected) in [
        ("max(t.id), sum(t.id)", r#"[[100,121]]"#),
        ("max(t.big)::VARCHAR", r#"[["18446744073709551615"]]"#),
        ("sum(t.d), max(t.y)", r#"[["21.00",2026]]"#),
    ] {
        assert_eq!(
            sources.read(&format!("SELECT {what} {from}")).await,
            expected
        );
    }
    for condition in ["t.status <> 'paid'", "NOT (t.status = 'paid')"] {
        assert_eq!(
            sources
                .read(&format!("SELECT t.id {from} WHERE {condition} ORDER BY 1"))
                .await,
            "[[10],[100]]",
            "{condition}"
        );
    }
    let session = sources.aliases["my"].session_id;
    let driver = sources.ctx.session_manager.get_driver(session).await?;
    let drop = format!("DROP TABLE {table}");
    driver.execute(session, &drop, QueryId::new()).await?;
    Ok(())
}

#[tokio::test]
async fn sqlserver_and_sqlite_sources_answer() -> EngineResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let mut sources = Sources::new();
    sources
        .add(
            "lite",
            sqlite_config(&dir),
            None,
            &[
                "CREATE TABLE m (id INTEGER, r REAL, b BOOLEAN, day DATE)",
                "INSERT INTO m VALUES (4294967296, 1234567.891, 1, '2026-01-02'), (2, 0.5, 0, '2025-01-02')",
            ],
        )
        .await?;
    assert_eq!(
        sources
            .read("SELECT m.id, m.r, m.b FROM lite.main.m WHERE m.day > '2026-01-01'")
            .await,
        "[[4294967296,1234567.891,true]]"
    );

    let table = unique_name("fed");
    let create = format!(
        "CREATE TABLE dbo.{table} (id bigint, ok bit, d decimal(10,2), at datetime2, f float, name nvarchar(20))"
    );
    let insert = format!(
        "INSERT INTO dbo.{table} VALUES (2, 1, 19.99, '2026-01-02T03:04:05.1234567', 0.1, N'é'), (3, 0, 1, NULL, 2, NULL)"
    );
    if !sources
        .add(
            "ms",
            sqlserver_config(),
            Some(Service::SqlServer),
            &[&create, &insert],
        )
        .await?
    {
        return Ok(());
    }
    let sql = format!(
        "SELECT t.id, t.ok, t.d, year(t.at), t.f, t.name, m.r FROM ms.dbo.{table} t JOIN lite.main.m m ON m.id = t.id WHERE t.ok = true"
    );
    assert_eq!(
        sources.read(&sql).await,
        r#"[[2,true,"19.99",2026,0.1,"é",0.5]]"#
    );
    let session = sources.aliases["ms"].session_id;
    let driver = sources.ctx.session_manager.get_driver(session).await?;
    let drop = format!("DROP TABLE dbo.{table}");
    driver.execute(session, &drop, QueryId::new()).await?;
    Ok(())
}

#[tokio::test]
async fn a_federated_query_ends_when_asked_to() -> EngineResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let mut sources = Sources::new();
    sources
        .add(
            "lite",
            sqlite_config(&dir),
            None,
            &["CREATE TABLE m (id INTEGER)", "INSERT INTO m VALUES (1)"],
        )
        .await?;
    let endless = "SELECT count(*) FROM lite.main.m, range(10000000) a, range(10000000) b WHERE a.range * b.range = -m.id";

    let start = std::time::Instant::now();
    let options = FederationQueryOptions {
        timeout_ms: Some(500),
        ..Default::default()
    };
    let error = sources.run(endless, options).await.unwrap_err();
    assert!(matches!(error, EngineError::Timeout { .. }), "{error}");

    let id = Uuid::new_v4().to_string();
    let options = FederationQueryOptions {
        query_id: Some(id.clone()),
        ..Default::default()
    };
    let cancel = async {
        sleep(Duration::from_millis(500)).await;
        assert!(cancel_federation(&id));
    };
    let (error, ()) = tokio::join!(sources.run(endless, options), cancel);
    assert!(matches!(error, Err(EngineError::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(20));
    assert!(!cancel_federation(&id));
    Ok(())
}
