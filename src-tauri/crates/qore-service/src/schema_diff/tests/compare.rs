// SPDX-License-Identifier: BUSL-1.1

use super::*;

fn compared(left: &SchemaSnapshot, right: &SchemaSnapshot) -> Value {
    let delta = compare_schemas(left, right, &CompareOptions::default()).unwrap();
    serde_json::to_value(delta).unwrap()
}

#[test]
fn tells_added_removed_and_modified_tables() {
    let left = snapshot(
        "postgres",
        &[
            table("gone", &[id()]),
            table("users", &[id(), column("age", "integer")]),
        ],
    );
    let right = snapshot(
        "postgres",
        &[
            table("born", &[id()]),
            with(
                table("users", &[id(), column("age", "bigint")]),
                json!({ "comment": "People", "checks": [{ "name": "adult", "expression": "age > 17" }] }),
            ),
        ],
    );
    let delta = compared(&left, &right);
    assert_eq!(
        delta["summary"],
        json!({ "added": 1, "removed": 1, "modified": 1 })
    );
    let users = &delta["changes"][2];
    assert_eq!(users["key"], "shop.public.users");
    assert_eq!(
        users["columns"],
        json!([{ "kind": "type_changed", "column": "age", "detail": "integer → bigint" }])
    );
    assert_eq!(
        users["checks"],
        json!([{ "kind": "added", "name": "adult" }])
    );
    assert_eq!(users["isCommentChanged"], true);
    assert_eq!(delta["hasChanges"], true);
}

#[test]
fn an_object_written_again_is_one_change() {
    let index = |columns: Value| json!({ "indexes": [{ "name": "by_age", "columns": columns }] });
    let users = || table("users", &[id(), column("age", "integer")]);
    let left = snapshot("postgres", &[with(users(), index(json!(["age"])))]);
    let right = snapshot("postgres", &[with(users(), index(json!(["age", "id"])))]);
    assert_eq!(
        compared(&left, &right)["changes"][0]["indexes"],
        json!([{ "kind": "modified", "name": "by_age" }])
    );
}

#[test]
fn an_expression_that_changes_is_not_a_column_that_goes() {
    let total = |expression: &str| {
        with(
            column("total", "numeric"),
            json!({ "generated": { "expression": expression, "stored": true } }),
        )
    };
    let left = snapshot("postgres", &[table("orders", &[id(), total("id * 2")])]);
    let right = snapshot("postgres", &[table("orders", &[id(), total("id * 3")])]);
    assert_eq!(
        compared(&left, &right)["changes"][0]["columns"],
        json!([{ "kind": "expression_changed", "column": "total" }])
    );
}

#[test]
fn matches_the_tables_of_two_databases() {
    let left = snapshot(
        "postgres",
        &[table("users", &[id()]), table("locked", &[id()])],
    );
    let mut right = snapshot("postgres", &[table("users", &[id()])]);
    right.tables = right
        .tables
        .into_values()
        .map(|mut table| {
            table.namespace.database = "staging".into();
            (table_key(&table.namespace, &table.table_name), table)
        })
        .collect();
    let options = CompareOptions {
        ignore_database: true,
        // Could not be read on the right, where it exists.
        ignore_tables: vec!["staging.public.locked".into()],
    };
    assert!(
        !compare_schemas(&left, &right, &options)
            .unwrap()
            .has_changes
    );
}

#[test]
fn what_is_not_described_is_reported_as_not_compared() {
    let audited = || {
        with(
            table("users", &[id()]),
            json!({ "gaps": [{ "kind": "trigger", "name": "audit" }] }),
        )
    };
    let delta = compared(
        &snapshot("postgres", &[table("users", &[id()])]),
        &snapshot("postgres", &[audited()]),
    );
    assert_eq!(delta["hasChanges"], false);
    assert_eq!(
        delta["uncompared"],
        json!([{ "key": "shop.public.users", "gaps": [{ "kind": "trigger", "name": "audit" }] }])
    );
}

#[test]
fn a_type_that_was_read_is_only_listed_when_it_differs() {
    let typed = |labels: &str| {
        with(
            table("users", &[id()]),
            json!({ "gaps": [{ "kind": "type", "name": "mood", "detail": labels }] }),
        )
    };
    let before = snapshot("postgres", &[typed("'sad'")]);
    assert_eq!(compared(&before, &before)["uncompared"], json!([]));
    let after = snapshot("postgres", &[typed("'sad', 'ok'")]);
    assert_eq!(
        compared(&before, &after)["uncompared"][0]["gaps"],
        json!([
            { "kind": "type", "name": "mood", "detail": "'sad'" },
            { "kind": "type", "name": "mood", "detail": "'sad', 'ok'" },
        ])
    );
}

#[test]
fn two_drivers_cannot_be_compared() {
    let left = snapshot("postgres", &[]);
    let right = snapshot("mysql", &[]);
    assert!(compare_schemas(&left, &right, &CompareOptions::default()).is_err());
}

/// What 0.1.43 wrote for a table, next to what is read of it now.
fn old_and_current() -> (Value, Value) {
    let old = with(
        table(
            "orders",
            &[
                id(),
                column("code", "character varying"),
                column("state", "USER-DEFINED"),
                column("tags", "ARRAY"),
                with(column("a", "integer"), json!({ "defaultValue": "((0))" })),
                column("b", "integer"),
            ],
        ),
        json!({
            "indexes": [{ "name": "by_code", "columns": ["code"] }],
            "foreignKeys": [
                { "name": "fk", "columns": ["a"], "refTable": "t", "refColumns": ["x"] },
                { "name": "fk", "columns": ["a"], "refTable": "t", "refColumns": ["y"] },
                { "name": "fk", "columns": ["b"], "refTable": "t", "refColumns": ["x"] },
                { "name": "fk", "columns": ["b"], "refTable": "t", "refColumns": ["y"] },
            ],
        }),
    );
    let current = with(
        table(
            "orders",
            &[
                id(),
                column("code", "character varying(12)"),
                column("state", "mood"),
                column("tags", "text[]"),
                with(column("a", "integer"), json!({ "defaultValue": "0" })),
                with(column("b", "integer"), json!({ "comment": "second" })),
            ],
        ),
        json!({
            "indexes": [
                { "name": "by_code", "columns": ["code"], "where": "a > 0" },
                { "name": "by_lower", "columns": [], "body": "(lower(code))" },
            ],
            "foreignKeys": [{
                "name": "fk", "columns": ["a", "b"], "refTable": "t", "refColumns": ["x", "y"],
                "onDelete": "CASCADE",
            }],
            "checks": [{ "name": "positive", "expression": "a >= 0" }],
        }),
    );
    (old, current)
}

#[test]
fn an_older_baseline_only_shows_real_changes() {
    let (old, current) = old_and_current();
    let old = legacy(snapshot("postgres", &[old]));
    let delta = compared(&old, &snapshot("postgres", &[current.clone()]));
    assert_eq!(delta["changes"], json!([]));
    assert_eq!(delta["isLegacy"], true);

    let mut changed = current;
    changed["columns"][5]["type"] = json!("bigint");
    changed["indexes"][0]["columns"] = json!(["a"]);
    let delta = compared(&old, &snapshot("postgres", &[changed]));
    let orders = &delta["changes"][0];
    assert_eq!(orders["columns"][0]["detail"], "integer → bigint");
    assert_eq!(orders["columns"].as_array().unwrap().len(), 1);
    assert_eq!(
        orders["indexes"],
        json!([{ "kind": "modified", "name": "by_code" }])
    );
    assert_eq!(orders["foreignKeys"], json!([]));
}

#[test]
fn a_baseline_without_a_format_is_an_older_one() {
    let written = json!({
        "capturedAt": "2026-01-01T00:00:00Z", "driver": "sqlite", "database": null, "tables": {},
    });
    let snapshot: SchemaSnapshot = serde_json::from_value(written).unwrap();
    assert!(snapshot.is_legacy());
}
