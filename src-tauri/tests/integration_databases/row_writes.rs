// SPDX-License-Identifier: Apache-2.0

//! A row edited in the grid is the one that changes, and a write that finds none
//! says so.

use super::*;
use qore_core::types::{ColumnFilter, FilterOperator};

/// What the interface sends back for a value that it was given.
pub(super) fn through_the_interface(value: &Value) -> Value {
    serde_json::from_str(&serde_json::to_string(value).unwrap()).unwrap()
}

pub(super) fn row(columns: &[(&str, Value)]) -> RowData {
    RowData {
        columns: columns
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect(),
    }
}

pub(super) async fn run(driver: &dyn DataEngine, session: SessionId, sql: &str) -> Option<u64> {
    driver
        .execute(session, sql, QueryId::new())
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .affected_rows
}

pub(super) async fn count(driver: &dyn DataEngine, session: SessionId, from: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {from}");
    let result = driver.execute(session, &sql, QueryId::new()).await.unwrap();
    match result.rows[0].values[0] {
        Value::Int(count) => count,
        ref other => panic!("{sql}: {other:?}"),
    }
}

async fn binary_keys(
    driver: &dyn DataEngine,
    session: SessionId,
    namespace: &Namespace,
    key_type: &str,
    data_type: &str,
) {
    let engine = driver.driver_id();
    let table = unique_name("bytes");
    let create = format!(
        "CREATE TABLE {table} (id {key_type} NOT NULL PRIMARY KEY, name VARCHAR(50), data {data_type})"
    );
    run(driver, session, &create).await;

    // Three bytes: neither their base64 nor their text is mistaken for the other.
    let keys = [[0u8, 255, 16], *b"abc", [1, 2, 3]].map(|key| Value::Bytes(key.to_vec()));
    for key in &keys {
        // Only the type of the column tells SQLite that a new text is bytes.
        let stored = match key_type {
            "uuid" => key.clone(),
            _ => through_the_interface(key),
        };
        let data = row(&[
            ("id", stored),
            ("name", Value::Text("AAAA".into())),
            ("data", through_the_interface(key)),
        ]);
        let written = driver.insert_row(session, namespace, &table, &data).await;
        assert_eq!(written.unwrap().affected_rows, Some(1), "{engine}");
    }

    let whole = |filters| TableQueryOptions {
        page_size: Some(10),
        filters,
        ..Default::default()
    };
    let shown = driver
        .query_table(session, namespace, &table, whole(None))
        .await
        .unwrap();
    let mut read: Vec<_> = shown.result.rows.iter().map(|r| r.values.clone()).collect();
    read.sort_by_key(|values| format!("{values:?}"));
    for values in &read {
        assert!(
            matches!(&values[0], Value::Bytes(b) if b.len() == 3),
            "{engine}: {values:?}"
        );
        assert_eq!(
            format!("{:?}", values[0]),
            format!("{:?}", values[2]),
            "{engine}"
        );
        assert!(
            matches!(&values[1], Value::Text(t) if t == "AAAA"),
            "{engine}: {values:?}"
        );
    }

    let first = row(&[("id", through_the_interface(&keys[1]))]);
    let change = row(&[
        ("name", Value::Text("renamed".into())),
        ("data", Value::Text("\\x00ff".into())),
    ]);
    let updated = driver
        .update_row(session, namespace, &table, &first, &change)
        .await
        .unwrap();
    assert_eq!(updated.affected_rows, Some(1), "{engine}");
    let found = driver
        .query_table(
            session,
            namespace,
            &table,
            whole(Some(vec![ColumnFilter {
                column: "id".into(),
                operator: FilterOperator::Eq,
                value: first.columns["id"].clone(),
                options: Default::default(),
            }])),
        )
        .await
        .unwrap();
    assert_eq!(found.result.rows.len(), 1, "{engine}");
    let values = &found.result.rows[0].values;
    assert!(
        matches!(&values[1], Value::Text(t) if t == "renamed"),
        "{engine}: {values:?}"
    );
    assert!(
        matches!(&values[2], Value::Bytes(b) if b == &[0, 255]),
        "{engine}: {values:?}"
    );
    let renamed = format!("{table} WHERE name = 'renamed'");
    assert_eq!(count(driver, session, &renamed).await, 1, "{engine}");

    let mistyped = row(&[("data", Value::Text("not bytes!".into()))]);
    let written = driver
        .update_row(session, namespace, &table, &first, &mistyped)
        .await;
    // SQLite stores in any column the text that it is given.
    assert_eq!(written.is_ok(), engine == "sqlite", "{engine}");

    for expected in [1, 0] {
        let deleted = driver
            .delete_row(session, namespace, &table, &first)
            .await
            .unwrap();
        assert_eq!(deleted.affected_rows, Some(expected), "{engine}");
        assert_eq!(count(driver, session, &table).await, 2, "{engine}");
    }
    let gone = driver
        .update_row(session, namespace, &table, &first, &change)
        .await
        .unwrap();
    assert_eq!(gone.affected_rows, Some(0), "{engine}");

    // What the editor announces.
    let all = format!("/* all */ UPDATE {table} SET name = 'same'");
    assert_eq!(run(driver, session, &all).await, Some(2), "{engine}");
    let same = driver
        .update_row(
            session,
            namespace,
            &table,
            &row(&[("id", through_the_interface(&keys[0]))]),
            &row(&[("name", Value::Text("same".into()))]),
        )
        .await
        .unwrap();
    assert_eq!(same.affected_rows, Some(1), "{engine}: same value");
    let delete = format!("DELETE FROM {table} -- the last one");
    assert_eq!(run(driver, session, &delete).await, Some(2), "{engine}");
    run(driver, session, &format!("DROP TABLE {table}")).await;
}

#[tokio::test]
async fn sqlite_edits_a_row_by_its_binary_key() -> EngineResult<()> {
    let driver = SqliteDriver::new();
    let session = driver
        .connect(&embedded_config(
            "sqlite",
            &embedded_path("row_writes", "db"),
        ))
        .await?;
    let main = Namespace::new("main");
    for key_type in ["BLOB", "BINARY(3)", "uuid"] {
        binary_keys(&driver, session, &main, key_type, "BLOB").await;
    }

    // A text in a binary column is shown as bytes too.
    run(
        &driver,
        session,
        "CREATE TABLE t (id BLOB PRIMARY KEY, n INT)",
    )
    .await;
    run(&driver, session, "INSERT INTO t VALUES ('abc', 1), (1, 2)").await;
    let shown = Value::Bytes(b"abc".to_vec());
    for key in [through_the_interface(&shown), Value::Int(1)] {
        let key = row(&[("id", key)]);
        let deleted = driver.delete_row(session, &main, "t", &key);
        assert_eq!(deleted.await?.affected_rows, Some(1));
    }
    driver.disconnect(session).await
}

#[tokio::test]
async fn duckdb_edits_a_row_by_its_binary_key() -> EngineResult<()> {
    let driver = DuckDbDriver::new();
    let session = driver
        .connect(&embedded_config(
            "duckdb",
            &embedded_path("row_writes", "duckdb"),
        ))
        .await?;
    binary_keys(&driver, session, &Namespace::new("main"), "BLOB", "BLOB").await;
    driver.disconnect(session).await
}

#[tokio::test]
async fn postgres_edits_a_row_by_its_binary_key() -> EngineResult<()> {
    let Some((driver, session, config)) =
        connect_or_skip(connect_postgres().await, Service::Postgres, "binary keys")?
    else {
        return Ok(());
    };
    let namespace = Namespace::with_schema(config.database.unwrap(), "public");
    binary_keys(driver.as_ref(), session, &namespace, "BYTEA", "BYTEA").await;
    driver.disconnect(session).await
}

#[tokio::test]
async fn mysql_edits_a_row_by_its_binary_key() -> EngineResult<()> {
    let Some((driver, session, config)) =
        connect_or_skip(connect_mysql().await, Service::MySql, "binary keys")?
    else {
        return Ok(());
    };
    let namespace = Namespace::new(config.database.unwrap());
    binary_keys(driver.as_ref(), session, &namespace, "BINARY(3)", "BLOB").await;
    driver.disconnect(session).await
}

#[tokio::test]
async fn mariadb_edits_a_row_by_its_binary_key() -> EngineResult<()> {
    let Some((driver, session, config)) =
        connect_or_skip(connect_mariadb().await, Service::MariaDb, "binary keys")?
    else {
        return Ok(());
    };
    let namespace = Namespace::new(config.database.unwrap());
    binary_keys(driver.as_ref(), session, &namespace, "VARBINARY(8)", "BLOB").await;
    driver.disconnect(session).await
}

#[tokio::test]
async fn sqlserver_edits_a_row_by_its_binary_key() -> EngineResult<()> {
    let Some((driver, session, config)) =
        connect_or_skip(connect_sqlserver().await, Service::SqlServer, "binary keys")?
    else {
        return Ok(());
    };
    let namespace = Namespace::with_schema(config.database.unwrap(), "dbo");
    binary_keys(
        driver.as_ref(),
        session,
        &namespace,
        "VARBINARY(8)",
        "VARBINARY(MAX)",
    )
    .await;

    // The count is that of the statement, not that of its trigger.
    let table = unique_name("counted");
    for sql in [
        format!("CREATE TABLE {table} (id INT PRIMARY KEY, n INT)"),
        format!("CREATE TABLE {table}_log (n INT)"),
        format!(
            "CREATE TRIGGER tr_{table} ON {table} AFTER INSERT, UPDATE AS \
             BEGIN SET NOCOUNT ON; INSERT INTO {table}_log VALUES (1), (2), (3), (4); END"
        ),
    ] {
        run(driver.as_ref(), session, &sql).await;
    }
    for (sql, expected) in [
        (format!("INSERT INTO {table} VALUES (1, 1), (2, 2)"), 2),
        (format!("UPDATE {table} SET n = 3 WHERE id = 1;"), 1),
        (format!("UPDATE {table} SET n = 3 WHERE id = 9"), 0),
        (
            format!("WITH c AS (SELECT * FROM {table}) UPDATE c SET n = 4"),
            2,
        ),
        (
            format!(
                "MERGE {table} AS t USING (VALUES (1), (5)) AS s (id) ON t.id = s.id \
                 WHEN MATCHED THEN UPDATE SET n = 5 WHEN NOT MATCHED THEN INSERT VALUES (s.id, 0);"
            ),
            2,
        ),
        (format!("DROP TABLE {table}, {table}_log"), 0),
    ] {
        assert_eq!(
            run(driver.as_ref(), session, &sql).await,
            Some(expected),
            "{sql}"
        );
    }
    driver.disconnect(session).await
}

#[tokio::test]
async fn mongodb_edits_a_document_by_any_identifier() -> EngineResult<()> {
    let Some((driver, session, config)) =
        connect_or_skip(connect_mongo().await, Service::Mongo, "identifiers")?
    else {
        return Ok(());
    };
    let namespace = Namespace::new(config.database.unwrap_or_else(|| "testdb".into()));
    let collection = unique_name("ids");
    let id = "0123456789abcdef01234567";
    for document in [
        serde_json::json!({ "_id": id, "n": 1 }),
        serde_json::json!({ "_id": { "$oid": "76543210fedcba9876543210" }, "n": 1 }),
    ] {
        let insert = serde_json::json!({
            "database": namespace.database, "collection": collection,
            "operation": "insertOne", "document": document,
        });
        driver
            .execute(session, &insert.to_string(), QueryId::new())
            .await?;
    }
    for id in [id, "76543210fedcba9876543210"] {
        let key = row(&[("_id", Value::Text(id.into()))]);
        let same = row(&[("n", Value::Int(1))]);
        for _ in 0..2 {
            let updated = driver.update_row(session, &namespace, &collection, &key, &same);
            assert_eq!(updated.await?.affected_rows, Some(1), "{id}");
        }
        for expected in [1, 0] {
            let deleted = driver.delete_row(session, &namespace, &collection, &key);
            assert_eq!(deleted.await?.affected_rows, Some(expected), "{id}");
        }
    }
    driver.disconnect(session).await
}

#[tokio::test]
async fn redis_counts_what_it_deletes() -> EngineResult<()> {
    let Some((driver, session, _)) =
        connect_or_skip(connect_redis().await, Service::Redis, "deletions")?
    else {
        return Ok(());
    };
    let key = unique_name("set");
    let namespace = Namespace::new("db0");
    driver
        .execute(session, &format!("SADD {key} a b"), QueryId::new())
        .await?;
    for expected in [1, 0] {
        let member = row(&[("member", Value::Text("a".into()))]);
        let deleted = driver.delete_row(session, &namespace, &key, &member);
        assert_eq!(deleted.await?.affected_rows, Some(expected));
    }
    driver
        .execute(session, &format!("DEL {key}"), QueryId::new())
        .await?;
    driver.disconnect(session).await
}

#[tokio::test]
async fn redis_keeps_the_expiry_of_an_edited_string() -> EngineResult<()> {
    let Some((driver, session, _)) =
        connect_or_skip(connect_redis().await, Service::Redis, "expiry")?
    else {
        return Ok(());
    };
    let key = unique_name("expiring");
    let namespace = Namespace::new("db0");
    let run = async |command: String| driver.execute(session, &command, QueryId::new()).await;
    run(format!("SET {key} before EX 100")).await?;
    let data = row(&[("value", Value::Text("after".into()))]);
    driver
        .update_row(session, &namespace, &key, &row(&[]), &data)
        .await?;
    let left = run(format!("TTL {key}")).await?;
    assert!(
        matches!(left.rows[0].values[0], Value::Int(1..=100)),
        "{left:?}"
    );
    let value = run(format!("GET {key}")).await?;
    assert!(format!("{value:?}").contains("after"));
    run(format!("DEL {key}")).await?;
    driver.disconnect(session).await
}

#[tokio::test]
async fn redis_reads_a_command_as_it_is_typed() -> EngineResult<()> {
    let Some((driver, session, _)) =
        connect_or_skip(connect_redis().await, Service::Redis, "commands")?
    else {
        return Ok(());
    };
    let key = unique_name("typed");
    let elsewhere = Namespace::new("db15");
    let run = async |command: String| driver.execute(session, &command, QueryId::new()).await;
    let shown = |result: qore_core::types::QueryResult| format!("{:?}", result.rows[0].values[0]);

    run(format!("SET {key} \"\" NX")).await?;
    assert_eq!(shown(run(format!("GET {key}")).await?), "Text(\"\")");
    run(format!("SET {key} \"a\\nb\"")).await?;
    assert_eq!(shown(run(format!("GET {key}")).await?), "Text(\"a\\nb\")");
    for number in ["1.10", "1234567890123456789"] {
        run(format!("SET {key} {number}")).await?;
        assert_eq!(
            shown(run(format!("GET {key}")).await?),
            format!("Text({number:?})")
        );
    }
    assert!(run(format!("DEL {key}\nDEL other")).await.is_err());

    // A name that is no text hides no other, and browsing moves nothing.
    driver
        .execute_in_namespace(
            session,
            Some(elsewhere.clone()),
            &format!("SET \"{key}\\xff\" 1 EX 60"),
            QueryId::new(),
        )
        .await?;
    run("SELECT 0".into()).await?;
    let options = CollectionListOptions {
        search: Some(key.clone()),
        ..Default::default()
    };
    let found = driver
        .list_collections(session, &elsewhere, options)
        .await?;
    assert_eq!(found.collections.len(), 1);
    assert_eq!(shown(run(format!("EXISTS {key}")).await?), "Int(1)");
    run(format!("DEL {key}")).await?;
    driver.disconnect(session).await
}

#[tokio::test]
async fn redis_answers_after_a_cancelled_command() -> EngineResult<()> {
    let Some((driver, session, _)) =
        connect_or_skip(connect_redis().await, Service::Redis, "cancellation")?
    else {
        return Ok(());
    };
    let query_id = QueryId::new();
    let command = format!("BLPOP {} 0", unique_name("never"));
    let waiting = {
        let driver = driver.clone();
        tokio::spawn(async move { driver.execute(session, &command, query_id).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    driver.cancel(session, Some(query_id)).await?;
    assert!(waiting.await.unwrap().is_err());
    tokio::time::timeout(Duration::from_secs(5), driver.ping(session))
        .await
        .expect("the session still waits for the cancelled command")?;
    driver.disconnect(session).await
}
