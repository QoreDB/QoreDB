// SPDX-License-Identifier: BUSL-1.1

use qore_service::contracts::events::NoopSink;
use qore_service::contracts::runner::{RunOptions, run_contract};
use qore_service::contracts::{Contract, ContractRun, RuleStatus};

use super::*;

async fn evaluate(
    driver: Arc<dyn DataEngine>,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    rules: serde_json::Value,
) -> ContractRun {
    let contract: Contract = serde_json::from_value(json!({
        "name": "checked",
        "version": 1,
        "target": { "connection": "c", "schema": namespace.schema, "table": table },
        "rules": rules,
    }))
    .unwrap();
    let options = RunOptions {
        sample_limit: 1,
        collect_samples: true,
    };
    run_contract(driver, session, "c".into(), &contract, options, &NoopSink)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_contract_leaves_an_open_transaction_alone() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_postgres().await,
        Service::Postgres,
        "a_contract_leaves_an_open_transaction_alone",
    )?
    else {
        return Ok(());
    };
    let table = unique_name("contract");
    let run = async |sql: &str| {
        let sql = sql.replace("{t}", &table);
        driver.execute(session, &sql, QueryId::new()).await
    };
    run("CREATE TABLE {t} (id int)").await?;
    driver.begin_transaction(session).await?;
    run("INSERT INTO {t} VALUES (1)").await?;
    let namespace = Namespace::with_schema(config.database.unwrap(), "public");
    let rules = json!([{ "type": "not_empty", "id": "missing", "column": "no_such_column" }]);
    let outcome = evaluate(driver.clone(), session, &namespace, &table, rules).await;
    assert_eq!(outcome.results[0].status, RuleStatus::Skipped);
    driver.commit(session).await?;
    assert_eq!(run("SELECT * FROM {t}").await?.rows.len(), 1);
    run("DROP TABLE {t}").await?;
    Ok(())
}

#[tokio::test]
async fn a_pattern_reads_as_written_on_mysql() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_mysql().await,
        Service::MySql,
        "a_pattern_reads_as_written_on_mysql",
    )?
    else {
        return Ok(());
    };
    let table = unique_name("contract");
    let run = async |sql: &str| {
        let sql = sql.replace("{t}", &table);
        driver.execute(session, &sql, QueryId::new()).await
    };
    run("CREATE TABLE {t} (code varchar(20))").await?;
    run("INSERT INTO {t} VALUES ('12'), ('x')").await?;
    let namespace = Namespace::new(config.database.unwrap());
    let rules =
        json!([{ "type": "regex_match", "id": "code", "column": "code", "pattern": "^\\d+$" }]);
    let outcome = evaluate(driver.clone(), session, &namespace, &table, rules).await;
    assert_eq!(outcome.results[0].violations_count, Some(1), "{outcome:?}");
    run("DROP TABLE {t}").await?;
    Ok(())
}

#[tokio::test]
async fn sqlserver_violations_come_with_samples() -> EngineResult<()> {
    let Some((driver, session, config)) = connect_or_skip(
        connect_sqlserver().await,
        Service::SqlServer,
        "sqlserver_violations_come_with_samples",
    )?
    else {
        return Ok(());
    };
    let table = unique_name("contract");
    let run = async |sql: &str| {
        let sql = sql.replace("{t}", &table);
        driver.execute(session, &sql, QueryId::new()).await
    };
    run("CREATE TABLE {t} (id int, name varchar(20))").await?;
    run("INSERT INTO {t} VALUES (1, NULL), (1, NULL), (2, 'a')").await?;
    let namespace = Namespace::with_schema(config.database.unwrap(), "dbo");
    let rules = json!([
        { "type": "not_null_pct", "id": "name", "column": "name", "threshold_min_pct": 100.0 },
        { "type": "unique", "id": "id", "columns": ["id"] },
    ]);
    let outcome = evaluate(driver.clone(), session, &namespace, &table, rules).await;
    for result in &outcome.results {
        assert_eq!(result.status, RuleStatus::Fail, "{result:?}");
        assert!(result.samples.is_some(), "{result:?}");
    }
    run("DROP TABLE {t}").await?;
    Ok(())
}
