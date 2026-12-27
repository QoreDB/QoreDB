// SPDX-License-Identifier: BUSL-1.1

mod capture;
mod compare;
mod generate;

use serde_json::{Value, json};

use super::*;

fn column(name: &str, data_type: &str) -> Value {
    json!({ "name": name, "type": data_type, "nullable": true, "isPrimaryKey": false })
}

fn with(mut value: Value, more: Value) -> Value {
    let (Some(fields), Value::Object(more)) = (value.as_object_mut(), more) else {
        panic!("objects only");
    };
    fields.extend(more);
    value
}

fn id() -> Value {
    with(
        column("id", "integer"),
        json!({ "nullable": false, "isPrimaryKey": true }),
    )
}

fn table(name: &str, columns: &[Value]) -> Value {
    json!({
        "namespace": { "database": "shop", "schema": "public" },
        "tableName": name,
        "columns": columns,
    })
}

fn points_to(name: &str, column: &str, target: &str) -> Value {
    json!({
        "name": name, "columns": [column], "refTable": target, "refColumns": ["id"],
    })
}

/// A snapshot as the interface keeps it in the baseline files.
fn snapshot(driver: &str, tables: &[Value]) -> SchemaSnapshot {
    let tables: serde_json::Map<String, Value> = tables
        .iter()
        .map(|table| {
            let name = table["tableName"].as_str().unwrap();
            (format!("shop.public.{name}"), table.clone())
        })
        .collect();
    serde_json::from_value(json!({
        "format": SNAPSHOT_FORMAT,
        "capturedAt": "2026-01-01T00:00:00Z",
        "driver": driver,
        "database": "shop",
        "tables": tables,
    }))
    .unwrap()
}

fn legacy(mut snapshot: SchemaSnapshot) -> SchemaSnapshot {
    snapshot.format = legacy_format();
    snapshot
}
