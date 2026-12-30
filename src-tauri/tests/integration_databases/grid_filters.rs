// SPDX-License-Identifier: Apache-2.0

//! What the grid asks of the engines that have no SQL shared with the others.

use super::*;
use qore_core::types::{ColumnFilter, FilterOperator, QueryResult};

type Filter<'a> = (&'a str, FilterOperator, Value);

/// The numbers that `column` holds in the rows of the grid, and their total.
async fn shown(
    driver: &dyn DataEngine,
    session: SessionId,
    (namespace, table, column): (&Namespace, &str, &str),
    filters: &[Filter<'_>],
    search: Option<&str>,
) -> (Vec<i64>, Option<u64>) {
    let filters = filters
        .iter()
        .map(|(column, operator, value)| ColumnFilter {
            column: column.to_string(),
            operator: *operator,
            value: value.clone(),
            options: Default::default(),
        })
        .collect();
    let options = TableQueryOptions {
        page: Some(1),
        page_size: Some(100),
        filters: Some(filters),
        search: search.map(str::to_string),
        ..Default::default()
    };
    let page = driver
        .query_table(session, namespace, table, options)
        .await
        .unwrap();
    let mut numbers = numbers(&page.result, column);
    numbers.sort();
    (numbers, page.total_rows)
}

/// A search engine shows a document in one column.
fn numbers(result: &QueryResult, column: &str) -> Vec<i64> {
    let index = |name: &str| result.columns.iter().position(|c| c.name == name);
    let read = |row: &qore_core::types::Row| match index(column).or_else(|| index("_source")) {
        Some(index) => match &row.values[index] {
            Value::Int(number) => *number,
            Value::Json(document) => document[column].as_i64().unwrap(),
            other => panic!("{column} holds {other:?}"),
        },
        None => panic!("{column} is absent"),
    };
    result.rows.iter().map(read).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(cells: &[(&str, Value)]) -> RowData {
    RowData {
        columns: cells
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect(),
    }
}

#[tokio::test]
async fn clickhouse_applies_every_filter() -> EngineResult<()> {
    use FilterOperator::*;
    let connected = connect_clickhouse().await;
    let Some((driver, session, config)) =
        connect_or_skip(connected, Service::ClickHouse, "clickhouse_filters")?
    else {
        return Ok(());
    };
    let namespace = Namespace::new(config.database.unwrap_or_else(|| "default".into()));
    let name = unique_name("filters");
    let table = format!("{}.{name}", namespace.database);
    for sql in [
        format!(
            "CREATE TABLE {table} (id UInt32, `a``b` LowCardinality(Nullable(String)), \
             price Decimal(38, 10), day Date, tags Array(String)) ENGINE = MergeTree ORDER BY id"
        ),
        format!(
            "INSERT INTO {table} VALUES \
             (1, 'O''Brien', 12345678901234567890.1234567891, '2026-01-01', ['x']), \
             (2, '5', 1.5, '2026-02-01', []), (3, NULL, 2.5, '2026-03-01', ['needle'])"
        ),
    ] {
        driver.execute(session, &sql, QueryId::new()).await?;
    }
    let grid = (&namespace, name.as_str(), "id");
    let day = || text("2026-02-01");
    let cases: Vec<(Vec<Filter>, Option<&str>, Vec<i64>)> = vec![
        (vec![], None, vec![1, 2, 3]),
        (vec![("id", Gte, Value::Int(2))], None, vec![2, 3]),
        (
            vec![("id", Gt, Value::Int(1)), ("id", Lt, Value::Int(3))],
            None,
            vec![2],
        ),
        (vec![("a`b", Eq, text("O'Brien"))], None, vec![1]),
        (vec![("a`b", Eq, Value::Int(5))], None, vec![2]),
        (vec![("a`b", IsNull, Value::Null)], None, vec![3]),
        (vec![("a`b", Like, text("%brien"))], None, vec![1]),
        (vec![("a`b", Regex, text("^[0-9]$"))], None, vec![2]),
        (
            vec![("price", Eq, text("12345678901234567890.1234567891"))],
            None,
            vec![1],
        ),
        (vec![("price", Lte, Value::Float(2.5))], None, vec![2, 3]),
        (vec![("day", Lte, day())], None, vec![1, 2]),
        (vec![], Some("needle"), vec![3]),
        (vec![("id", Neq, Value::Int(3))], Some("2026"), vec![1, 2]),
    ];
    for (filters, search, expected) in cases {
        let found = shown(driver.as_ref(), session, grid, &filters, search).await;
        let total = Some(expected.len() as u64);
        assert_eq!(found, (expected, total), "{filters:?} {search:?}");
    }

    let sql = format!("SELECT price FROM {table} WHERE id = 1");
    let price = driver.execute(session, &sql, QueryId::new()).await?.rows[0].values[0].clone();
    assert_eq!(price, text("12345678901234567890.1234567891"));
    driver
        .update_row(
            session,
            &namespace,
            &name,
            &row(&[("id", Value::Int(2))]),
            &row(&[("price", price)]),
        )
        .await?;
    let copied = [("price", Eq, text("12345678901234567890.1234567891"))];
    let found = shown(driver.as_ref(), session, grid, &copied, None).await;
    assert_eq!(found.0, [1, 2]);

    let sql = format!("DROP TABLE {table}");
    driver.execute(session, &sql, QueryId::new()).await?;
    driver.disconnect(session).await
}

#[tokio::test]
async fn elasticsearch_shows_an_index_as_the_grid_asks() -> EngineResult<()> {
    use FilterOperator::*;
    let connected = connect_elasticsearch().await;
    let Some((driver, session, _)) = connect_or_skip(connected, Service::Search, "search_filters")?
    else {
        return Ok(());
    };
    let namespace = Namespace::new("elasticsearch");
    let index = unique_name("filters");
    let run = async |command: String| driver.execute(session, &command, QueryId::new()).await;
    run(format!("PUT /{index}\n{{}}")).await?;
    for (id, name, n) in [
        ("1", Some("Red apple"), 1),
        ("2", Some("green pear"), 2),
        ("2#a", None, 3),
    ] {
        let mut cells = vec![("_id", text(id)), ("n", Value::Int(n))];
        cells.extend(name.map(|name| ("name", text(name))));
        driver
            .insert_row(session, &namespace, &index, &row(&cells))
            .await?;
    }

    let grid = (&namespace, index.as_str(), "n");
    let cases: Vec<(Vec<Filter>, Option<&str>, Vec<i64>)> = vec![
        (vec![], None, vec![1, 2, 3]),
        (vec![("n", Eq, Value::Int(2))], None, vec![2]),
        (
            vec![("n", Gt, Value::Int(1)), ("n", Lt, Value::Int(3))],
            None,
            vec![2],
        ),
        (vec![("_id", Eq, text("2#a"))], None, vec![3]),
        (vec![("name", Eq, text("green pear"))], None, vec![2]),
        (vec![("name", IsNull, Value::Null)], None, vec![3]),
        (vec![("name", Neq, text("green pear"))], None, vec![1, 3]),
        (vec![("name", Like, text("%PPL%"))], None, vec![1]),
        (vec![("name", Regex, text("p.*"))], None, vec![2]),
        (
            vec![("name", IsNotNull, Value::Null)],
            Some("apple"),
            vec![1],
        ),
    ];
    for (filters, search, expected) in cases {
        let found = shown(driver.as_ref(), session, grid, &filters, search).await;
        let total = Some(expected.len() as u64);
        assert_eq!(found, (expected, total), "{filters:?} {search:?}");
    }

    // Elasticsearch 8 refuses to sort by `_id`, which the grid asks for.
    let mut seen = Vec::new();
    for page in 1..=2 {
        let options = TableQueryOptions {
            page: Some(page),
            page_size: Some(2),
            keyset_columns: Some(vec!["_id".into()]),
            count_mode: Some(qore_core::types::CountMode::None),
            ..Default::default()
        };
        let page = driver
            .query_table(session, &namespace, &index, options)
            .await?;
        seen.extend(numbers(&page.result, "n"));
    }
    seen.sort();
    assert_eq!(seen, [1, 2, 3]);

    // The document `2` is not `2#a`, and an insertion replaces nothing.
    let key = |id: &str| row(&[("_id", text(id))]);
    for id in ["2", "../_doc/1", ".."] {
        let twice = row(&[("_id", text(id)), ("n", Value::Int(9))]);
        let inserted = driver.insert_row(session, &namespace, &index, &twice).await;
        assert_eq!(inserted.is_ok(), id == "../_doc/1", "{id}");
    }
    for id in ["2#a", "../_doc/1"] {
        driver
            .delete_row(session, &namespace, &index, &key(id))
            .await?;
    }
    let source = Value::Json(serde_json::json!({ "n": 4 }));
    driver
        .update_row(
            session,
            &namespace,
            &index,
            &key("1"),
            &row(&[("_source", source)]),
        )
        .await?;
    let found = shown(driver.as_ref(), session, grid, &[], None).await;
    assert_eq!(found.0, [2, 4]);
    let removed = [("name", IsNotNull, Value::Null)];
    let found = shown(driver.as_ref(), session, grid, &removed, None).await;
    assert_eq!(found.0, [2]);

    let failed = format!("POST /{index}/_bulk\n{{\"create\":{{\"_id\":\"1\"}}}}\n{{\"n\":5}}\n");
    assert_eq!(run(failed).await?.affected_rows, Some(0));

    let mut bulk = String::new();
    for n in 0..1500 {
        bulk.push_str(&format!("{{\"index\":{{}}}}\n{{\"m\":{n}}}\n"));
    }
    run(format!("POST /{index}/_bulk?refresh=true\n{bulk}")).await?;
    let all = run(format!("SELECT m FROM \"{index}\" WHERE m >= 0")).await?;
    assert_eq!(all.rows.len(), 1500);

    run(format!("DELETE /{index}")).await?;
    driver.disconnect(session).await
}
