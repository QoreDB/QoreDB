// SPDX-License-Identifier: Apache-2.0

//! A sorted table shows every row, those without a value included.

use super::*;

const PAGE: u32 = 7;

async fn page(
    driver: &dyn DataEngine,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    options: TableQueryOptions,
) -> (Vec<String>, qore_core::types::PaginatedQueryResult) {
    let page = driver
        .query_table(session, namespace, table, options)
        .await
        .unwrap();
    let names: Vec<&str> = page.result.columns.iter().map(|c| &*c.name).collect();
    let index = names.iter().position(|name| *name == "id").unwrap_or(0);
    let ids = page
        .result
        .rows
        .iter()
        .map(|row| match &row.values[index] {
            Value::Json(document) => document["_id"].to_string(),
            value => format!("{value:?}"),
        })
        .collect();
    (ids, page)
}

/// The rows page after page, as the grid asks for them, against all at once.
async fn every_row_is_shown(
    driver: &dyn DataEngine,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    key: &str,
    expected: usize,
) {
    let walks = [Some("v"), Some(key)]
        .into_iter()
        .flat_map(|sort| [SortDirection::Asc, SortDirection::Desc].map(|order| (sort, order)));
    for (sort, direction) in walks {
        let options = |page_size| TableQueryOptions {
            page_size: Some(page_size),
            sort_column: sort.map(Into::into),
            sort_direction: Some(direction),
            keyset_columns: Some(vec![key.into()]),
            count_mode: Some(CountMode::None),
            ..Default::default()
        };
        let (whole, _) = page(driver, session, namespace, table, options(200)).await;
        assert_eq!(whole.len(), expected);
        let mut walked = Vec::new();
        let mut cursor = None;
        for number in 1..=30 {
            let options = TableQueryOptions {
                page: Some(number),
                cursor: cursor.take(),
                ..options(PAGE)
            };
            let (ids, found) = page(driver, session, namespace, table, options).await;
            walked.extend(ids);
            cursor = found.next_cursor;
            if !found.has_more {
                break;
            }
        }
        assert_eq!(
            walked,
            whole,
            "{} {sort:?} {direction:?}",
            driver.driver_id()
        );
    }
}

async fn sql_engine(driver: &dyn DataEngine, session: SessionId, namespace: Namespace) {
    let table = unique_name("nulls");
    let run = async |sql: &str| {
        driver
            .execute(session, sql, QueryId::new())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    };
    run(&format!(
        "CREATE TABLE {table} (id INT PRIMARY KEY, v INT NULL)"
    ))
    .await;
    // A third without a value, and ties among the others.
    let rows: Vec<String> = (1..=50)
        .map(|id| match id % 3 {
            0 => format!("({id}, NULL)"),
            _ => format!("({id}, {})", id * 7 % 12),
        })
        .collect();
    run(&format!("INSERT INTO {table} VALUES {}", rows.join(", "))).await;
    every_row_is_shown(driver, session, &namespace, &table, "id", 50).await;
    run(&format!("UPDATE {table} SET v = NULL")).await;
    every_row_is_shown(driver, session, &namespace, &table, "id", 50).await;
    run(&format!("DROP TABLE {table}")).await;
    driver.disconnect(session).await.unwrap();
}

/// A sort on each type, then a key of each type. `values` go in ascending order.
async fn types_of_an_engine(
    driver: &dyn DataEngine,
    session: SessionId,
    namespace: &Namespace,
    types: &[(&str, &[&str])],
    keys: &[(&str, &[&str])],
) {
    let table = unique_name("types");
    let run = async |sql: String| {
        driver
            .execute(session, &sql, QueryId::new())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    };
    for (sql_type, values) in types {
        run(format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, v {sql_type} NULL)"
        ))
        .await;
        for id in 0..33 {
            let value = values.get(id * 5 % (values.len() + 1)).unwrap_or(&"NULL");
            run(format!("INSERT INTO {table} VALUES ({id}, {value})")).await;
        }
        println!("{sql_type}");
        every_row_is_shown(driver, session, namespace, &table, "id", 33).await;
        run(format!("DROP TABLE {table}")).await;
    }
    for (sql_type, values) in keys {
        run(format!(
            "CREATE TABLE {table} (id {sql_type} PRIMARY KEY, v INT)"
        ))
        .await;
        for value in *values {
            run(format!("INSERT INTO {table} VALUES ({value}, 1)")).await;
        }
        println!("{sql_type} key");
        every_row_is_shown(driver, session, namespace, &table, "id", values.len()).await;
        run(format!("DROP TABLE {table}")).await;
    }
    driver.disconnect(session).await.unwrap();
}

fn as_engine<D: DataEngine + 'static>(
    (driver, session, config): (Arc<D>, SessionId, ConnectionConfig),
) -> (Arc<dyn DataEngine>, SessionId, ConnectionConfig) {
    (driver, session, config)
}

fn database(config: &ConnectionConfig) -> String {
    config.database.clone().unwrap_or_else(|| DEFAULT_DB.into())
}

#[tokio::test]
async fn postgres_shows_rows_without_a_value() -> EngineResult<()> {
    let connected = connect_postgres().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::Postgres, "postgres_nulls")?
    {
        let namespace = Namespace::with_schema(database(&config), "public");
        sql_engine(driver.as_ref(), session, namespace).await;
    }
    Ok(())
}

#[tokio::test]
async fn cockroachdb_shows_rows_without_a_value() -> EngineResult<()> {
    let connected = connect_cockroachdb().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::CockroachDb, "cockroachdb_nulls")?
    {
        let namespace = Namespace::with_schema(database(&config), "public");
        sql_engine(driver.as_ref(), session, namespace).await;
    }
    Ok(())
}

#[tokio::test]
async fn mysql_shows_rows_without_a_value() -> EngineResult<()> {
    let connected = connect_mysql().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::MySql, "mysql_nulls")?
    {
        sql_engine(driver.as_ref(), session, Namespace::new(database(&config))).await;
    }
    Ok(())
}

#[tokio::test]
async fn sqlserver_shows_rows_without_a_value() -> EngineResult<()> {
    let connected = connect_sqlserver().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::SqlServer, "sqlserver_nulls")?
    {
        let namespace = Namespace::with_schema(database(&config), "dbo");
        sql_engine(driver.as_ref(), session, namespace).await;
    }
    Ok(())
}

#[tokio::test]
async fn embedded_engines_show_rows_without_a_value() -> EngineResult<()> {
    let engines: [(Arc<dyn DataEngine>, &str); 2] = [
        (Arc::new(SqliteDriver::new()), "sqlite"),
        (Arc::new(DuckDbDriver::new()), "duckdb"),
    ];
    for (driver, id) in engines {
        let path = embedded_path("nulls", id);
        let session = driver.connect(&embedded_config(id, &path)).await?;
        let namespace = driver.list_namespaces(session).await?.remove(0);
        if id == "duckdb" {
            let declared: [(&str, &[&str]); 1] = [("ENUM('z', 'm', 'a')", &["'z'", "'m'", "'a'"])];
            let path = embedded_path("declared", id);
            let session = driver.connect(&embedded_config(id, &path)).await?;
            types_of_an_engine(driver.as_ref(), session, &namespace, &declared, &[]).await;
            let _ = std::fs::remove_file(path);
        }
        sql_engine(driver.as_ref(), session, namespace).await;
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[tokio::test]
async fn postgres_sorts_on_every_type() -> EngineResult<()> {
    let connected = connect_postgres().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::Postgres, "postgres_types")?
    {
        let namespace = Namespace::with_schema(database(&config), "public");
        let types: [(&str, &[&str]); 12] = [
            (
                "numeric(20,6)",
                &["-1.5", "0.000001", "12345678901234.123456"],
            ),
            ("real", &["-0.1", "0.1", "3.3", "'Infinity'", "'NaN'"]),
            ("double precision", &["-0.1", "0.1", "'Infinity'", "'NaN'"]),
            ("text", &["''", "'a'", "'B'", "'é'", "repeat('z', 2000)"]),
            ("boolean", &["false", "true"]),
            ("date", &["'0044-03-15 BC'", "'2026-01-01'", "'infinity'"]),
            (
                "timestamptz",
                &["'2026-01-01 00:00:00.000001+02'", "'2026-01-01'"],
            ),
            ("interval", &["'-1 day'", "'1 month'", "'31 days 1 hour'"]),
            ("bytea", &["'\\x00'", "'\\x0001'", "'\\xff'"]),
            ("jsonb", &["'1'", "'[1]'", "'{\"a\":1}'"]),
            ("int[]", &["'{}'", "'{1}'", "'{1,2}'"]),
            ("inet", &["'10.0.0.1'", "'10.0.0.0/8'"]),
        ];
        let keys: [(&str, &[&str]); 2] = [
            (
                "bytea",
                &[
                    "'a'", "'b'", "'c'", "'d'", "'e'", "'f'", "'g'", "'h'", "'i'",
                ],
            ),
            (
                "int[]",
                &[
                    "'{1}'", "'{2}'", "'{3}'", "'{4}'", "'{5}'", "'{6}'", "'{7}'", "'{8}'",
                ],
            ),
        ];
        types_of_an_engine(driver.as_ref(), session, &namespace, &types, &keys).await;
    }
    Ok(())
}

#[tokio::test]
async fn mysql_sorts_on_every_type() -> EngineResult<()> {
    for (connected, service) in [
        (connect_mysql().await.map(as_engine), Service::MySql),
        (connect_mariadb().await.map(as_engine), Service::MariaDb),
    ] {
        let Some((driver, session, config)) = connect_or_skip(connected, service, "mysql_types")?
        else {
            continue;
        };
        let types: [(&str, &[&str]); 18] = [
            ("ENUM('z','m','a')", &["'z'", "'m'", "'a'"]),
            ("SET('z','m','a')", &["'z'", "'m'", "'z,m'", "'a'"]),
            (
                "BIGINT UNSIGNED",
                &["1", "9223372036854775808", "18446744073709551615"],
            ),
            (
                "DECIMAL(30,10)",
                &["-1.5", "0.1", "12345678901234567890.0000000001"],
            ),
            ("FLOAT", &["-0.1", "0.1", "3.3"]),
            ("DOUBLE", &["-0.1", "0.1", "3.3e300"]),
            ("BINARY(4)", &["X'00000001'", "X'41424344'", "X'FF000000'"]),
            ("VARBINARY(8)", &["'A'", "'a'", "X'FF'"]),
            ("BLOB", &["'A'", "'a'", "X'FF'"]),
            ("VARCHAR(20)", &["''", "'A'", "'a'", "'é'", "'z '"]),
            ("TEXT", &["'a'", "'b'", "REPEAT('z', 2000)"]),
            ("JSON", &["'1'", "'{\"a\": 1}'", "'[1, 2]'"]),
            ("BIT(12)", &["b'1'", "b'101'", "b'100000000000'"]),
            ("DATE", &["'1970-01-01'", "'2026-01-01'"]),
            (
                "DATETIME(6)",
                &["'2026-01-01 00:00:00.000001'", "'2026-01-01 00:00:00.5'"],
            ),
            (
                "TIMESTAMP(6)",
                &["'2026-01-01 00:00:00.000001'", "'2026-01-01 00:00:00.5'"],
            ),
            ("TIME(3)", &["'-01:00:00'", "'00:00:01.5'", "'800:00:00'"]),
            ("YEAR", &["1999", "2026"]),
        ];
        let keys: [(&str, &[&str]); 3] = [
            (
                "ENUM('i','h','g','f','e','d','c','b')",
                &["'i'", "'h'", "'g'", "'f'", "'e'", "'d'", "'c'", "'b'"],
            ),
            (
                "BINARY(2)",
                &[
                    "X'0001'", "X'0002'", "X'4141'", "X'6161'", "X'7F00'", "X'8000'", "X'F000'",
                    "X'FFFF'",
                ],
            ),
            (
                "BIGINT UNSIGNED",
                &[
                    "1",
                    "2",
                    "9223372036854775806",
                    "9223372036854775807",
                    "9223372036854775808",
                    "9223372036854775809",
                    "18446744073709551614",
                    "18446744073709551615",
                ],
            ),
        ];
        let namespace = Namespace::new(database(&config));
        types_of_an_engine(driver.as_ref(), session, &namespace, &types, &keys).await;
    }
    Ok(())
}

#[tokio::test]
async fn sqlserver_sorts_on_every_type() -> EngineResult<()> {
    let connected = connect_sqlserver().await;
    if let Some((driver, session, config)) =
        connect_or_skip(connected, Service::SqlServer, "sqlserver_types")?
    {
        let namespace = Namespace::with_schema(database(&config), "dbo");
        let types: [(&str, &[&str]); 6] = [
            ("VARBINARY(8)", &["0x00", "0x41", "0xFF"]),
            ("NVARCHAR(MAX)", &["N'a'", "N'é'", "REPLICATE(N'z', 2000)"]),
            ("DECIMAL(20,6)", &["-1.5", "0.1", "12345678901234.123456"]),
            ("REAL", &["-0.1", "0.1", "3.3"]),
            (
                "DATETIME2",
                &["'2026-01-01 00:00:00.0000001'", "'2026-01-02'"],
            ),
            (
                "DATETIME",
                &["'2026-01-01 00:00:00.003'", "'2026-01-01 00:00:00.007'"],
            ),
        ];
        types_of_an_engine(driver.as_ref(), session, &namespace, &types, &[]).await;
    }
    Ok(())
}

/// A field can be null, absent, or of another type than in the next document.
#[tokio::test]
async fn mongodb_shows_documents_of_every_type() -> EngineResult<()> {
    let Some((driver, session, _)) =
        connect_or_skip(connect_mongo().await, Service::Mongo, "mongodb_nulls")?
    else {
        return Ok(());
    };
    let namespace = Namespace::new(DEFAULT_DB);
    let collection = unique_name("nulls");
    let key = |id: i32| match id % 5 {
        0 => json!(id),
        1 => json!(format!("text {id}")),
        2 => json!(format!("{id:024x}")),
        3 => json!({ "$oid": format!("{id:024x}") }),
        _ => json!({ "$date": { "$numberLong": format!("{id}") } }),
    };
    let documents: Vec<_> = (1..=70)
        .map(|id| match id % 7 {
            6 => json!({ "_id": key(id), "v": [id % 5, id % 11] }),
            0 => json!({ "_id": key(id) }),
            1 => json!({ "_id": key(id), "v": null }),
            2 => json!({ "_id": key(id), "v": format!("text {}", id % 4) }),
            3 => json!({ "_id": key(id), "v": id % 2 == 0 }),
            4 => json!({ "_id": key(id), "v": { "nested": id } }),
            _ => json!({ "_id": key(id), "v": id * 7 % 12 }),
        })
        .collect();
    let insert = json!({
        "database": DEFAULT_DB,
        "collection": collection,
        "operation": "insertMany",
        "documents": documents,
    });
    driver
        .execute(session, &insert.to_string(), QueryId::new())
        .await?;
    every_row_is_shown(driver.as_ref(), session, &namespace, &collection, "_id", 70).await;
    let drop = json!({
        "database": DEFAULT_DB,
        "collection": collection,
        "operation": "drop",
    });
    let _ = driver
        .execute(session, &drop.to_string(), QueryId::new())
        .await;
    driver.disconnect(session).await
}

/// The primary key of a ClickHouse table is a sort key, that rows can share.
#[tokio::test]
async fn clickhouse_rows_sharing_a_key() -> EngineResult<()> {
    let connected = connect_clickhouse().await;
    let Some((driver, session, config)) =
        connect_or_skip(connected, Service::ClickHouse, "clickhouse_nulls")?
    else {
        return Ok(());
    };
    let database = config.database.clone().unwrap_or_else(|| "default".into());
    let name = unique_name("shared");
    let table = format!("{database}.{name}");
    let namespace = Namespace::new(database);
    let run = async |sql: String| driver.execute(session, &sql, QueryId::new()).await;
    run(format!(
        "CREATE TABLE {table} (tenant UInt32, id UInt32, v Nullable(Int32)) \
         ENGINE = MergeTree ORDER BY tenant"
    ))
    .await?;
    // Several parts, that the server reads in parallel.
    for part in 0..3 {
        run(format!(
            "INSERT INTO {table} SELECT 1 + number % 2, number + {part} * 20, \
             if(number % 3 = 0, NULL, number % 5) FROM numbers(20)"
        ))
        .await?;
    }
    run(format!("INSERT INTO {table} VALUES (9, 900, 1)")).await?;
    every_row_is_shown(driver.as_ref(), session, &namespace, &name, "tenant", 61).await;
    let (_, first) = page(
        driver.as_ref(),
        session,
        &namespace,
        &name,
        TableQueryOptions::default(),
    )
    .await;
    assert_eq!(
        first.ordering_guarantee,
        qore_core::types::OrderingGuarantee::Stable
    );

    let row = |column: &str, value| RowData {
        columns: [(column.to_string(), value)].into(),
    };
    let (shared, own, none) = (
        row("tenant", Value::Int(1)),
        row("tenant", Value::Int(9)),
        row("tenant", Value::Int(5)),
    );
    let change = row("v", Value::Int(77));
    let changed = async || {
        run(format!("SELECT toInt64(count()) FROM {table} WHERE v = 77"))
            .await
            .unwrap()
    };
    driver
        .update_row(session, &namespace, &name, &shared, &change)
        .await
        .expect_err("30 rows have this key");
    driver
        .delete_row(session, &namespace, &name, &shared)
        .await
        .expect_err("30 rows have this key");
    assert_count(&changed().await, 0);
    let missed = driver
        .update_row(session, &namespace, &name, &none, &change)
        .await?;
    assert_eq!(missed.affected_rows, Some(0));
    let updated = driver
        .update_row(session, &namespace, &name, &own, &change)
        .await?;
    assert_eq!(updated.affected_rows, Some(1));
    assert_count(&changed().await, 1);
    driver.delete_row(session, &namespace, &name, &own).await?;
    let left = run(format!("SELECT toInt64(count()) FROM {table}")).await?;
    assert_count(&left, 60);
    run(format!("DROP TABLE {table}")).await?;
    driver.disconnect(session).await
}
