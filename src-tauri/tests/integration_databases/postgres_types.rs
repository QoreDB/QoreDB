// SPDX-License-Identifier: Apache-2.0

use super::*;
use qore_core::types::Value;

/// Every expression is read twice, as a value and as the text the server makes
/// of it. The server is the reference: both must be the same.
#[tokio::test]
async fn postgres_values_read_as_the_server_prints_them() -> EngineResult<()> {
    let Some((driver, session, _config)) = connect_or_skip(
        connect_postgres().await,
        Service::Postgres,
        "postgres_values_read_as_the_server_prints_them",
    )?
    else {
        return Ok(());
    };
    let schema = unique_name("types");
    for sql in [
        format!("CREATE SCHEMA {schema}"),
        format!("CREATE TYPE {schema}.mood AS ENUM ('ok', 'sad', 'ça va')"),
        format!("CREATE TYPE {schema}.pair AS (label text, amount numeric(10,2), at interval)"),
        format!("CREATE DOMAIN {schema}.price AS money"),
        format!("CREATE DOMAIN {schema}.moods AS {schema}.mood[]"),
        format!("CREATE TYPE {schema}.spans AS RANGE (subtype = interval)"),
    ] {
        driver.execute(session, &sql, QueryId::new()).await?;
    }

    let expressions = [
        "'1 year 2 mons 3 days 04:05:06.789'::interval",
        "'-1 year +2 days -00:00:00.5'::interval",
        "'-1 day 02:00:00'::interval",
        "'1 mon'::interval",
        "'0'::interval",
        "'100:00:00.000001'::interval",
        "'12:34:56.789+05:30'::timetz",
        "'00:00:00-08'::timetz",
        "'24:00:00'::time",
        "'infinity'::date",
        "'-infinity'::date",
        "'0044-03-15 BC'::date",
        "'20000-02-29'::date",
        "'infinity'::timestamp",
        "'0044-03-15 12:00:00 BC'::timestamp",
        "'2024-02-29 12:34:56.123456'::timestamp",
        "'-infinity'::timestamptz",
        "'10.0.0.1'::inet",
        "'10.0.0.1/8'::inet",
        "'10.0.0.0/8'::cidr",
        "'2001:db8::1/64'::inet",
        "'08:00:2b:01:02:03'::macaddr",
        "'08:00:2b:01:02:03:04:05'::macaddr8",
        "B'1010011'",
        "B''::varbit",
        "'(1.5,-2)'::point",
        "'[(0,0),(1e20,1e-7)]'::lseg",
        "'(3,4),(1,2)'::box",
        "'[(0,0),(1,1),(2,0)]'::path",
        "'((0,0),(1,1),(2,0))'::path",
        "'((0,0),(1,1),(2,0))'::polygon",
        "'{1,-1,0}'::line",
        "'<(1,2),3.5>'::circle",
        "'NaN'::numeric",
        "'-Infinity'::numeric",
        "123456789012345678901234567890.123::numeric",
        "-0.000012345678901234567::numeric",
        "1230000000000000000000001::numeric",
        "'NaN'::float8",
        "'-Infinity'::float8",
        "'NaN'::real",
        "4294967295::oid",
        "'(4,5)'::tid",
        "'16/B374D848'::pg_lsn",
        "'12345678901234567890'::xid8",
        "$$'a':1A 'fat':2B,4C 'it''s':3$$::tsvector",
        "$$'fat' & ( 'rat' | !'cat':*AB )$$::tsquery",
        "$$!( 'a' & 'b' ) | 'c'$$::tsquery",
        "$$'a' <-> ( 'b' <2> 'c' )$$::tsquery",
        "$$( 'a' <-> 'b' ) <-> 'c'$$::tsquery",
        "'[1,5)'::int4range",
        "'empty'::int8range",
        "'(,1.50]'::numrange",
        "'[2024-01-01,infinity)'::daterange",
        "'[\"2024-01-01 00:00:00\",\"2024-02-01 12:00:00\")'::tsrange",
        "'$.a[*] ? (@ > 1)'::jsonpath",
        "'<a>é</a>'::xml",
        "'z'::\"char\"",
        "''::\"char\"",
        "row(1, 'a', NULL, 'b c', '', 'x\"y', ARRAY[1,2], true)",
        "row('2024-01-01'::date, row(1, NULL))",
        "'ça va'::SCHEMA.mood",
        "row('it, is', 1.5, '1 day')::SCHEMA.pair",
        "'[1 day,2 days)'::SCHEMA.spans",
        "ARRAY['{1,2}'::int[]]::text",
    ];
    let mut mismatches = Vec::new();
    for expression in expressions {
        let expression = expression.replace("SCHEMA", &schema);
        let sql = format!("SELECT v, format('%s', v) FROM (SELECT {expression} AS v) s");
        let result = driver.execute(session, &sql, QueryId::new()).await?;
        let shown = match &result.rows[0].values[0] {
            Value::Text(text) => text.clone(),
            Value::Int(value) => value.to_string(),
            other => panic!("{expression}: unexpected {other:?}"),
        };
        let Value::Text(expected) = &result.rows[0].values[1] else {
            panic!("{expression}: the server returned no text");
        };
        if &shown != expected {
            mismatches.push(format!("{expression}: {shown} instead of {expected}"));
        }
    }

    // Values that keep a structure of their own instead of the server's text.
    let structured = [
        ("1.1::real", "1.1"),
        ("'{0.1,NULL}'::real[]", "[0.1,null]"),
        ("'{1,NULL,3}'::int[]", "[1,null,3]"),
        ("'{{1,2},{3,4}}'::int[]", "[[1,2],[3,4]]"),
        ("'{}'::text[]", "[]"),
        ("'{1.5,NULL}'::numeric[]", "[1.5,null]"),
        ("'{NaN,1}'::float8[]", "[\"NaN\",1.0]"),
        ("'{t,f}'::bool[]", "[true,false]"),
        (
            "'{2024-01-01,infinity}'::date[]",
            "[\"2024-01-01\",\"infinity\"]",
        ),
        ("'{1 day}'::interval[]", "[\"1 day\"]"),
        (
            "'{ok,ça va,NULL,sad}'::SCHEMA.mood[]",
            "[\"ok\",\"ça va\",null,\"sad\"]",
        ),
        ("'{sad}'::SCHEMA.moods", "[\"sad\"]"),
        ("ARRAY['{\"a\":[1]}'::jsonb]", "[{\"a\":[1]}]"),
        ("'2 3'::int2vector", "[2,3]"),
        ("'\\x00ff'::bytea", "\"AP8=\""),
        ("'{\"b\":null}'::json", "{\"b\":null}"),
        ("1.50::numeric(20,5)", "1.5"),
        ("(-3)::smallint", "-3"),
        ("true", "true"),
        (
            "'2024-02-29 12:34:56.5+02'::timestamptz",
            "\"2024-02-29T10:34:56.500+00:00\"",
        ),
        (
            "'0044-03-15 12:00:00+00 BC'::timestamptz",
            "\"0044-03-15 12:00:00+00 BC\"",
        ),
        (
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid",
            "\"a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11\"",
        ),
        ("'-12.34'::numeric::money", "-12.34"),
        ("'12.34'::numeric::money::SCHEMA.price", "12.34"),
    ];
    for (expression, expected) in structured {
        let expression = expression.replace("SCHEMA", &schema);
        let sql = format!("SELECT {expression}");
        let result = driver.execute(session, &sql, QueryId::new()).await?;
        let shown = result.rows[0].values[0].to_json().to_string();
        if shown != expected {
            mismatches.push(format!("{expression}: {shown} instead of {expected}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));

    driver
        .execute(
            session,
            &format!("DROP SCHEMA {schema} CASCADE"),
            QueryId::new(),
        )
        .await?;
    driver.disconnect(session).await
}
