// SPDX-License-Identifier: Apache-2.0

//! PostgreSQL driver helpers

use bigdecimal::BigDecimal;
use rust_decimal::Decimal;
use sqlx::postgres::{PgColumn, PgRow, PgTypeInfo, PgValueFormat, Postgres};
use sqlx::{Column, Executor, Row, TypeInfo, ValueRef};
use uuid::Uuid;

use crate::drivers::pg_binary::{self, DecodeContext};
use qore_core::types::{ColumnInfo, Row as QRow, Value};

/// sqlx appends the `L` field of a server error, a line of the PostgreSQL
/// source code, which reads as a line of the user's query. Keep the message.
pub(crate) fn pg_error_message(error: &sqlx::Error) -> String {
    match error {
        sqlx::Error::Database(db) => format!("error returned from database: {}", db.message()),
        other => other.to_string(),
    }
}

/// What the values of a result do not carry themselves.
pub(crate) async fn load_decode_context<'e, E>(executor: E, columns: &[PgColumn]) -> DecodeContext
where
    E: Executor<'e, Database = Postgres>,
{
    let has_money = columns.iter().any(|column| {
        let name = column.type_info().name();
        matches!(name, "MONEY" | "MONEY[]" | "_MONEY")
    });
    if !has_money {
        return DecodeContext::default();
    }
    let scale = sqlx::query_scalar::<_, i32>("SELECT scale(0::money::numeric)")
        .fetch_one(executor)
        .await;
    match scale {
        Ok(scale) => DecodeContext {
            money_scale: usize::try_from(scale).ok(),
        },
        Err(error) => {
            tracing::warn!(
                "Failed to read the scale of money: {}",
                pg_error_message(&error)
            );
            DecodeContext::default()
        }
    }
}

/// A canonical 8-4-4-4-12 hyphenated UUID string round-trips through `Uuid`.
/// Anything else (URN form, no-hyphen, padding) is treated as plain text so we
/// don't misclassify legitimate text columns containing uuid-shaped data.
fn parse_canonical_uuid(s: &str) -> Option<Uuid> {
    if s.len() != 36 {
        return None;
    }
    Uuid::parse_str(s).ok()
}

/// Bind a Value to a Postgres query.
///
/// `Value::Text` values that parse as a canonical UUID are bound as `uuid`
/// rather than `text`. Without this, `WHERE id = $1` on a `uuid` column fails
/// with "operator does not exist: uuid = text" because reads decode uuid
/// columns into `Value::Text(uuid.to_string())`.
pub(crate) fn bind_param<'q>(
    query: sqlx::query::Query<'q, Postgres, sqlx::postgres::PgArguments>,
    value: &'q Value,
) -> sqlx::query::Query<'q, Postgres, sqlx::postgres::PgArguments> {
    match value {
        Value::Null => query.bind(Option::<String>::None),
        Value::Bool(b) => query.bind(b),
        Value::Int(i) => query.bind(i),
        Value::Float(f) => query.bind(f),
        Value::Text(s) => match parse_canonical_uuid(s) {
            Some(uuid) => query.bind(uuid),
            None => query.bind(s),
        },
        Value::Bytes(b) => query.bind(b),
        Value::Json(j) => query.bind(j),
        Value::Array(values) if values.is_empty() => query.bind(value.to_json()),
        Value::Array(values)
            if values
                .iter()
                .all(|value| matches!(value, Value::Null | Value::Bool(_))) =>
        {
            query.bind(
                values
                    .iter()
                    .map(|value| match value {
                        Value::Bool(value) => Some(*value),
                        _ => None,
                    })
                    .collect::<Vec<Option<bool>>>(),
            )
        }
        Value::Array(values)
            if values
                .iter()
                .all(|value| matches!(value, Value::Null | Value::Int(_))) =>
        {
            query.bind(
                values
                    .iter()
                    .map(|value| match value {
                        Value::Int(value) => Some(*value),
                        _ => None,
                    })
                    .collect::<Vec<Option<i64>>>(),
            )
        }
        Value::Array(values)
            if values
                .iter()
                .all(|value| matches!(value, Value::Null | Value::Int(_) | Value::Float(_))) =>
        {
            query.bind(
                values
                    .iter()
                    .map(|value| match value {
                        Value::Int(value) => Some(*value as f64),
                        Value::Float(value) => Some(*value),
                        _ => None,
                    })
                    .collect::<Vec<Option<f64>>>(),
            )
        }
        Value::Array(values)
            if values
                .iter()
                .all(|value| matches!(value, Value::Null | Value::Text(_))) =>
        {
            let all_uuids = values.iter().all(|value| match value {
                Value::Null => true,
                Value::Text(value) => parse_canonical_uuid(value).is_some(),
                _ => false,
            });
            if all_uuids && values.iter().any(|value| !matches!(value, Value::Null)) {
                query.bind(
                    values
                        .iter()
                        .map(|value| match value {
                            Value::Text(value) => parse_canonical_uuid(value),
                            _ => None,
                        })
                        .collect::<Vec<Option<Uuid>>>(),
                )
            } else {
                query.bind(
                    values
                        .iter()
                        .map(|value| match value {
                            Value::Text(value) => Some(value.clone()),
                            _ => None,
                        })
                        .collect::<Vec<Option<String>>>(),
                )
            }
        }
        // Preserve heterogeneous/nested data as JSON rather than silently
        // binding NULL. Backends that accept JSON-to-list coercion (including
        // MotherDuck) can use it; incompatible column types return a clear
        // server error instead of losing the value.
        Value::Array(_) => query.bind(value.to_json()),
    }
}

/// Column types are read once per result: `PgColumn::type_info` allocates.
pub(crate) fn column_types(columns: &[PgColumn]) -> Vec<PgTypeInfo> {
    columns
        .iter()
        .map(|column| column.type_info().clone())
        .collect()
}

pub(crate) fn convert_row(pg_row: &PgRow, types: &[PgTypeInfo], ctx: &DecodeContext) -> QRow {
    let values = types
        .iter()
        .enumerate()
        .map(|(idx, info)| {
            let Ok(raw) = pg_row.try_get_raw(idx) else {
                return Value::Null;
            };
            if raw.is_null() {
                return Value::Null;
            }
            match (raw.format(), raw.as_bytes()) {
                (PgValueFormat::Binary, Ok(bytes)) => pg_binary::decode(info, bytes, ctx),
                _ => extract_text_value(pg_row, idx),
            }
        })
        .collect();
    QRow { values }
}

pub(crate) fn columns_and_rows(
    pg_rows: &[PgRow],
    ctx: &DecodeContext,
) -> (Vec<ColumnInfo>, Vec<QRow>) {
    let Some(first) = pg_rows.first() else {
        return (Vec::new(), Vec::new());
    };
    let types = column_types(first.columns());
    let rows = pg_rows
        .iter()
        .map(|row| convert_row(row, &types, ctx))
        .collect();
    (get_column_info(first), rows)
}

/// Servers behind the PostgreSQL protocol may answer in the text format.
fn extract_text_value(row: &PgRow, idx: usize) -> Value {
    if let Ok(v) = row.try_get::<Option<i64>, _>(idx) {
        return v.map(Value::Int).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<i32>, _>(idx) {
        return v.map(|i| Value::Int(i as i64)).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<i16>, _>(idx) {
        return v.map(|i| Value::Int(i as i64)).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<bool>, _>(idx) {
        return v.map(Value::Bool).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<f64>, _>(idx) {
        return v
            .map(|f| {
                if f.is_finite() {
                    Value::Float(f)
                } else {
                    Value::Text(f.to_string())
                }
            })
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<f32>, _>(idx) {
        return v
            .map(|f| {
                let f64_val = f as f64;
                if f64_val.is_finite() {
                    Value::Float(f64_val)
                } else {
                    Value::Text(f.to_string())
                }
            })
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<BigDecimal>, _>(idx) {
        return v
            .map(|d| Value::from_decimal_text(d.to_string()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Decimal>, _>(idx) {
        return v
            .map(|d| Value::from_decimal_text(d.to_string()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Uuid>, _>(idx) {
        return v.map(|u| Value::Text(u.to_string())).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<String>, _>(idx) {
        return v.map(Value::Text).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<u8>>, _>(idx) {
        return v.map(Value::Bytes).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<serde_json::Value>, _>(idx) {
        return v.map(Value::Json).unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(idx) {
        return v
            .map(|dt| Value::Text(dt.to_rfc3339()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<chrono::DateTime<chrono::FixedOffset>>, _>(idx) {
        return v
            .map(|dt| Value::Text(dt.to_rfc3339()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<chrono::NaiveDateTime>, _>(idx) {
        return v
            .map(|dt| Value::Text(dt.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<chrono::NaiveDate>, _>(idx) {
        return v
            .map(|d| Value::Text(d.format("%Y-%m-%d").to_string()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<chrono::NaiveTime>, _>(idx) {
        return v
            .map(|t| Value::Text(t.format("%H:%M:%S%.f").to_string()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<i64>>, _>(idx) {
        return v
            .map(|vals| Value::Array(vals.into_iter().map(Value::Int).collect()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<i32>>, _>(idx) {
        return v
            .map(|vals| Value::Array(vals.into_iter().map(|i| Value::Int(i as i64)).collect()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<f64>>, _>(idx) {
        return v
            .map(|vals| Value::Array(vals.into_iter().map(Value::Float).collect()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<f32>>, _>(idx) {
        return v
            .map(|vals| Value::Array(vals.into_iter().map(|f| Value::Float(f as f64)).collect()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<bool>>, _>(idx) {
        return v
            .map(|vals| Value::Array(vals.into_iter().map(Value::Bool).collect()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<String>>, _>(idx) {
        return v
            .map(|vals| Value::Array(vals.into_iter().map(Value::Text).collect()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<Uuid>>, _>(idx) {
        return v
            .map(|vals| {
                Value::Array(
                    vals.into_iter()
                        .map(|u| Value::Text(u.to_string()))
                        .collect(),
                )
            })
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<serde_json::Value>>, _>(idx) {
        return v
            .map(|vals| Value::Array(vals.into_iter().map(Value::Json).collect()))
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<Option<String>>>, _>(idx) {
        return v
            .map(|vals| {
                Value::Array(
                    vals.into_iter()
                        .map(|item| item.map(Value::Text).unwrap_or(Value::Null))
                        .collect(),
                )
            })
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<Option<i64>>>, _>(idx) {
        return v
            .map(|vals| {
                Value::Array(
                    vals.into_iter()
                        .map(|item| item.map(Value::Int).unwrap_or(Value::Null))
                        .collect(),
                )
            })
            .unwrap_or(Value::Null);
    }
    if let Ok(v) = row.try_get::<Option<Vec<Option<f64>>>, _>(idx) {
        return v
            .map(|vals| {
                Value::Array(
                    vals.into_iter()
                        .map(|item| item.map(Value::Float).unwrap_or(Value::Null))
                        .collect(),
                )
            })
            .unwrap_or(Value::Null);
    }

    row.try_get_raw(idx)
        .ok()
        .and_then(|raw| raw.as_str().ok().map(|text| Value::Text(text.to_string())))
        .unwrap_or(Value::Null)
}

pub(crate) fn get_column_info(row: &PgRow) -> Vec<ColumnInfo> {
    row.columns()
        .iter()
        .map(|col| ColumnInfo {
            name: col.name().into(),
            data_type: col.type_info().name().into(),
            nullable: true,
            masked: false,
        })
        .collect()
}
