// SPDX-License-Identifier: Apache-2.0

use super::*;
use qore_core::types::{
    ColumnFilter, FilterOperator, RowData, SortDirection, TableQueryOptions, Value,
};

type Fixture = (Arc<dyn DataEngine>, SessionId, String);

async fn postgres(test: &str) -> EngineResult<Option<Fixture>> {
    let found = connect_or_skip(connect_postgres().await, Service::Postgres, test)?;
    Ok(found.map(|(driver, session, config)| (driver as _, session, config.database.unwrap())))
}

async fn cockroachdb(test: &str) -> EngineResult<Option<Fixture>> {
    let found = connect_or_skip(connect_cockroachdb().await, Service::CockroachDb, test)?;
    Ok(found.map(|(driver, session, config)| (driver as _, session, config.database.unwrap())))
}

fn row(columns: &[(&str, Value)]) -> RowData {
    RowData {
        columns: columns
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect(),
    }
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

async fn scalar(driver: &dyn DataEngine, session: SessionId, sql: &str) -> EngineResult<Value> {
    let result = driver.execute(session, sql, QueryId::new()).await?;
    Ok(result.rows[0].values[0].clone())
}

/// What a cell shows must be accepted back by the column it came from, and
/// must store the value it was read from.
async fn every_value_can_be_written_back(
    (driver, session, database): Fixture,
    columns: &[(&str, &str)],
) -> EngineResult<()> {
    let schema = unique_name("writes");
    let namespace = Namespace::with_schema(database, schema.clone());
    let mut mismatches = Vec::new();
    for sql in [
        format!("CREATE SCHEMA {schema}"),
        format!("CREATE TYPE {schema}.mood AS ENUM ('ok', 'ça va')"),
    ] {
        driver.execute(session, &sql, QueryId::new()).await?;
    }
    for (index, (column_type, literal)) in columns.iter().enumerate() {
        let column_type = column_type.replace("SCHEMA", &schema);
        let literal = literal.replace("SCHEMA", &schema);
        let table = format!("t{index}");
        for sql in [
            format!("CREATE TABLE {schema}.{table} (id INT PRIMARY KEY, v {column_type})"),
            format!("INSERT INTO {schema}.{table} VALUES (1, {literal}), (2, NULL)"),
        ] {
            driver.execute(session, &sql, QueryId::new()).await?;
        }
        let shown = scalar(
            driver.as_ref(),
            session,
            &format!("SELECT v FROM {schema}.{table} WHERE id = 1"),
        )
        .await?;

        let updated = driver
            .update_row(
                session,
                &namespace,
                &table,
                &row(&[("id", Value::Int(2))]),
                &row(&[("v", shown.clone())]),
            )
            .await
            .map(|_| ());
        let inserted = driver
            .insert_row(
                session,
                &namespace,
                &table,
                &row(&[("id", Value::Int(3)), ("v", shown.clone())]),
            )
            .await
            .map(|_| ());
        if let Err(error) = updated.and(inserted) {
            mismatches.push(format!("{column_type} {literal} ({shown:?}): {error}"));
            continue;
        }
        let distinct = scalar(
            driver.as_ref(),
            session,
            &format!("SELECT string_agg(v::text, ' | ' ORDER BY id) FROM {schema}.{table} WHERE v::text IS DISTINCT FROM (SELECT v::text FROM {schema}.{table} WHERE id = 1)"),
        )
        .await?;
        if !matches!(distinct, Value::Null) {
            mismatches.push(format!("{column_type} {literal}: stored {distinct:?}"));
        }

        let cleared = driver
            .update_row(
                session,
                &namespace,
                &table,
                &row(&[("id", Value::Int(3))]),
                &row(&[("v", Value::Null)]),
            )
            .await;
        if let Err(error) = cleared {
            mismatches.push(format!("{column_type}: NULL refused: {error}"));
        }
    }
    driver
        .execute(
            session,
            &format!("DROP SCHEMA {schema} CASCADE"),
            QueryId::new(),
        )
        .await?;
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    driver.disconnect(session).await
}

/// Types both servers have.
const COMMON: &[(&str, &str)] = &[
    ("BOOLEAN", "true"),
    ("SMALLINT", "-3"),
    ("INTEGER", "7"),
    ("BIGINT", "9007199254740993"),
    ("NUMERIC", "123456789012345678901234567890.123"),
    ("NUMERIC(20,5)", "1.5"),
    ("NUMERIC", "1234567890.1234567"),
    ("REAL", "1.1"),
    ("DOUBLE PRECISION", "0.1"),
    ("DOUBLE PRECISION", "'NaN'"),
    ("TEXT", "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'"),
    ("TEXT", "'{\"not\": \"an array\"}'"),
    ("VARCHAR(5)", "'ab'"),
    ("CHAR(3)", "'a'"),
    ("BYTEA", "'\\x00ff5c'"),
    ("DATE", "'2024-02-29'"),
    ("TIMESTAMP", "'2024-02-29 12:34:56.123456'"),
    ("TIMESTAMPTZ", "'2024-02-29 12:34:56.5+02'"),
    ("TIME", "'12:34:56.789'"),
    ("TIMETZ", "'12:34:56+05:30'"),
    ("INTERVAL", "'1 year 2 mons -3 days 04:05:06.789'"),
    ("UUID", "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'"),
    ("JSONB", "'{\"a\": [1, null, \"x\"]}'"),
    ("JSONB", "'\"text\"'"),
    ("INET", "'10.0.0.1/8'"),
    ("BIT(4)", "B'1010'"),
    ("INT[]", "'{1,NULL,3}'"),
    (
        "TEXT[]",
        "ARRAY['a \"b\"', 'c,d', '', 'NULL', NULL, 'e\\f']",
    ),
    ("DATE[]", "ARRAY['2024-01-01'::date]"),
    ("SCHEMA.mood", "'ça va'"),
    ("SCHEMA.mood[]", "ARRAY['ok', 'ça va']::SCHEMA.mood[]"),
];

const POSTGRES_ONLY: &[(&str, &str)] = &[
    ("DATE", "'infinity'"),
    ("TIMESTAMPTZ", "'0044-03-15 12:00:00+00 BC'"),
    ("MONEY", "'1234.56'"),
    ("XML", "'<a>1</a>'"),
    ("POINT", "'(1.5,-2)'"),
    ("INT4RANGE", "'[1,5)'"),
    ("TSRANGE", "'[2024-01-01 00:00,2024-02-01 12:00)'"),
    ("TSVECTOR", "'a fat cat'"),
    ("INT[]", "'{{1,2},{3,4}}'"),
    ("NUMERIC[]", "'{1.5,NaN}'"),
    ("BYTEA[]", "ARRAY['\\x00ff'::bytea]"),
    ("JSONB[]", "ARRAY['{\"a\": \"b\"}'::jsonb]"),
    ("MACADDR", "'08:00:2b:01:02:03'"),
    ("\"char\"", "'z'"),
    ("NAME", "'a name'"),
];

#[tokio::test]
async fn postgres_values_can_be_written_back() -> EngineResult<()> {
    let Some(fixture) = postgres("postgres_values_can_be_written_back").await? else {
        return Ok(());
    };
    every_value_can_be_written_back(fixture, &[COMMON, POSTGRES_ONLY].concat()).await
}

#[tokio::test]
async fn cockroachdb_values_can_be_written_back() -> EngineResult<()> {
    let Some(fixture) = cockroachdb("cockroachdb_values_can_be_written_back").await? else {
        return Ok(());
    };
    every_value_can_be_written_back(fixture, COMMON).await
}

/// The same statement used to be prepared once, for the type of the first
/// value, and reused for the next: `3` was stored as the bits of a float.
#[tokio::test]
async fn postgres_a_cell_keeps_its_value_whatever_was_typed_before() -> EngineResult<()> {
    let test = "postgres_a_cell_keeps_its_value_whatever_was_typed_before";
    let Some((driver, session, database)) = postgres(test).await? else {
        return Ok(());
    };
    let table = unique_name("typed");
    let namespace = Namespace::with_schema(database, "public");
    for sql in [
        format!("CREATE DOMAIN {table}_code AS varchar(5)"),
        format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, price NUMERIC, ratio DOUBLE PRECISION, code VARCHAR(5), domain_code {table}_code)"
        ),
        format!("INSERT INTO {table} (id) VALUES (1)"),
    ] {
        driver.execute(session, &sql, QueryId::new()).await?;
    }
    let key = row(&[("id", Value::Int(1))]);
    for column in ["price", "ratio"] {
        for (value, expected) in [
            (Value::Float(1.5), "1.5"),
            (Value::Int(3), "3"),
            (text("4.25"), "4.25"),
            (Value::Float(2.5), "2.5"),
        ] {
            driver
                .update_row(session, &namespace, &table, &key, &row(&[(column, value)]))
                .await?;
            let sql = format!("SELECT {column}::text FROM {table}");
            let stored = scalar(driver.as_ref(), session, &sql).await?;
            assert_eq!(stored.as_text(), Some(expected), "{column}");
        }
    }

    // Too long a value is refused, not cut.
    for column in ["code", "domain_code"] {
        let data = row(&[(column, text("too long"))]);
        let refused = driver
            .update_row(session, &namespace, &table, &key, &data)
            .await;
        assert!(refused.is_err(), "{column}");
    }

    // Filters go through the same path.
    let count = |value: Value| {
        let options = TableQueryOptions {
            filters: Some(vec![ColumnFilter {
                column: "price".into(),
                operator: FilterOperator::Gt,
                value,
                options: Default::default(),
            }]),
            ..Default::default()
        };
        driver.query_table(session, &namespace, &table, options)
    };
    assert_eq!(count(Value::Float(1.5)).await?.result.rows.len(), 1);
    assert_eq!(count(Value::Int(3)).await?.result.rows.len(), 0);
    assert_eq!(count(text("2.4")).await?.result.rows.len(), 1);

    for sql in [
        format!("DROP TABLE {table}"),
        format!("DROP DOMAIN {table}_code"),
    ] {
        driver.execute(session, &sql, QueryId::new()).await?;
    }
    driver.disconnect(session).await
}

/// The base64 a cell shows, or a CSV export holds, names the bytes. Text that
/// is no base64 must not be stored as its own characters.
async fn bytes_are_read_as_they_are_shown(
    (driver, session, database): Fixture,
) -> EngineResult<()> {
    let table = unique_name("bytes");
    let namespace = Namespace::with_schema(database, "public");
    let sql = format!("CREATE TABLE {table} (id BYTEA PRIMARY KEY, more BYTEA[])");
    driver.execute(session, &sql, QueryId::new()).await?;
    let insert = |id: &str, more: &str| {
        let row = row(&[("id", text(id)), ("more", text(more))]);
        let (driver, namespace, table) = (&driver, &namespace, &table);
        async move { driver.insert_row(session, namespace, table, &row).await }
    };
    insert("AP8=", r#"["AP8=", null]"#).await?;
    insert(r"\x01ff", r#"["\\x01ff"]"#).await?;
    insert("", "[]").await?;
    assert!(insert("not base64!", "[]").await.is_err());
    assert!(insert("Ag==", r#"["not base64!"]"#).await.is_err());

    let sql = format!(
        "SELECT string_agg(encode(id, 'hex') || ':' || coalesce(encode(more[1], 'hex'), '-'), ' ' ORDER BY id) FROM {table}"
    );
    let stored = scalar(driver.as_ref(), session, &sql).await?;
    assert!(
        matches!(&stored, Value::Text(stored) if stored == ":- 00ff:00ff 01ff:01ff"),
        "{stored:?}"
    );
    let key = row(&[("id", text("AP8="))]);
    let deleted = driver.delete_row(session, &namespace, &table, &key).await?;
    assert_eq!(deleted.affected_rows, Some(1));
    let sql = format!("DROP TABLE {table}");
    driver.execute(session, &sql, QueryId::new()).await?;
    driver.disconnect(session).await
}

#[tokio::test]
async fn postgres_bytes_are_read_as_they_are_shown() -> EngineResult<()> {
    match postgres("postgres_bytes_are_read_as_they_are_shown").await? {
        Some(fixture) => bytes_are_read_as_they_are_shown(fixture).await,
        None => Ok(()),
    }
}

#[tokio::test]
async fn cockroachdb_bytes_are_read_as_they_are_shown() -> EngineResult<()> {
    match cockroachdb("cockroachdb_bytes_are_read_as_they_are_shown").await? {
        Some(fixture) => bytes_are_read_as_they_are_shown(fixture).await,
        None => Ok(()),
    }
}

async fn pages_follow_a_timestamp((driver, session, database): Fixture) -> EngineResult<()> {
    let table = unique_name("paged");
    let namespace = Namespace::with_schema(database, "public");
    for sql in [
        format!("CREATE TABLE {table} (id INT PRIMARY KEY, at TIMESTAMPTZ NOT NULL)"),
        format!(
            "INSERT INTO {table} SELECT g, '2024-01-01'::timestamptz + (g / 3) * '1 hour'::interval FROM generate_series(1, 25) g"
        ),
    ] {
        driver.execute(session, &sql, QueryId::new()).await?;
    }
    let mut seen = Vec::new();
    let mut cursor = None;
    for _ in 0..5 {
        let options = TableQueryOptions {
            page_size: Some(10),
            sort_column: Some("at".into()),
            sort_direction: Some(SortDirection::Desc),
            keyset_columns: Some(vec!["id".into()]),
            cursor: cursor.take(),
            ..Default::default()
        };
        let page = driver
            .query_table(session, &namespace, &table, options)
            .await?;
        seen.extend(page.result.rows.iter().map(|row| match row.values[0] {
            Value::Int(id) => id,
            _ => panic!("ids are integers"),
        }));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let mut expected: Vec<i64> = (1..=25).collect();
    seen.sort_unstable();
    expected.sort_unstable();
    assert_eq!(seen, expected);
    driver
        .execute(session, &format!("DROP TABLE {table}"), QueryId::new())
        .await?;
    driver.disconnect(session).await
}

#[tokio::test]
async fn postgres_pages_follow_a_timestamp() -> EngineResult<()> {
    match postgres("postgres_pages_follow_a_timestamp").await? {
        Some(fixture) => pages_follow_a_timestamp(fixture).await,
        None => Ok(()),
    }
}

#[tokio::test]
async fn cockroachdb_e2e() -> EngineResult<()> {
    let Some((driver, session, database)) = cockroachdb("cockroachdb_e2e").await? else {
        return Ok(());
    };
    pages_follow_a_timestamp((Arc::clone(&driver), session, database)).await?;

    let Some((driver, session, _database)) = cockroachdb("cockroachdb_e2e").await? else {
        return Ok(());
    };
    let query_id = QueryId::new();
    let running = tokio::spawn({
        let driver = Arc::clone(&driver);
        async move {
            driver
                .execute(session, "SELECT pg_sleep(20)", query_id)
                .await
        }
    });
    sleep(Duration::from_millis(300)).await;
    cancel_with_retry(driver.as_ref(), session, query_id).await?;
    let cancelled = timeout(Duration::from_secs(8), running)
        .await
        .expect("the query must stop")
        .unwrap();
    assert!(cancelled.is_err());
    driver.disconnect(session).await
}

/// One connection must be enough: a write reads the column types first, and a
/// result holding `money` asks for its scale.
#[tokio::test]
async fn postgres_a_single_connection_is_enough() -> EngineResult<()> {
    let test = "postgres_a_single_connection_is_enough";
    let Some((_, session, config)) =
        connect_or_skip(connect_postgres().await, Service::Postgres, test)?
    else {
        return Ok(());
    };
    let _ = session;
    let config = ConnectionConfig {
        pool_max_connections: Some(1),
        pool_min_connections: Some(0),
        pool_acquire_timeout_secs: Some(5),
        ..config
    };
    let driver = PostgresDriver::new();
    let session = driver.connect(&config).await?;
    let table = unique_name("single");
    let namespace = Namespace::with_schema(config.database.unwrap(), "public");
    for sql in [
        format!("CREATE TABLE {table} (id INT PRIMARY KEY, total MONEY)"),
        "SELECT 1/0".to_string(),
    ] {
        let _ = driver.execute(session, &sql, QueryId::new()).await;
    }
    // The failed query left nothing to cancel.
    assert!(driver.cancel(session, None).await.is_err());

    let steps = async {
        let key = row(&[("id", Value::Int(1))]);
        let inserted = driver
            .insert_row_returning(
                session,
                &namespace,
                &table,
                &row(&[("id", Value::Int(1)), ("total", Value::Float(12.5))]),
                &["total".to_string()],
            )
            .await?;
        let returned = inserted.returned_values.expect("the row comes back");
        assert!(matches!(returned.columns["total"], Value::Float(total) if total == 12.5));
        driver
            .update_row(
                session,
                &namespace,
                &table,
                &key,
                &row(&[("total", Value::Int(3))]),
            )
            .await?;
        let sql = format!("SELECT total FROM {table}");
        let stored = scalar(&driver, session, &sql).await?;
        assert!(
            matches!(stored, Value::Float(total) if total == 3.0),
            "{stored:?}"
        );
        let (sender, mut events) = tokio::sync::mpsc::channel(8);
        driver
            .execute_stream(session, &sql, QueryId::new(), sender)
            .await?;
        let mut streamed = None;
        while let Some(event) = events.recv().await {
            if let qoredb_lib::engine::traits::StreamEvent::RowBatch(rows) = event {
                streamed = rows[0].values.first().cloned();
            }
        }
        assert!(
            matches!(streamed, Some(Value::Float(total)) if total == 3.0),
            "{streamed:?}"
        );
        driver.delete_row(session, &namespace, &table, &key).await
    };
    timeout(Duration::from_secs(4), steps)
        .await
        .expect("no step may wait for a second connection")?;
    let sql = format!("DROP TABLE {table}");
    driver.execute(session, &sql, QueryId::new()).await?;
    driver.disconnect(session).await
}
