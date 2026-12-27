// SPDX-License-Identifier: Apache-2.0

//! Binds values against the type of the column they are written to or compared
//! with.
//!
//! sqlx sends a parameter in the binary format of its Rust type and caches the
//! prepared statement by SQL text alone. Without a cast, two things go wrong:
//! text is refused by every column that is not text, and a statement prepared
//! for one type is reused for the next value whatever its type, so that the
//! server reads the bytes of an integer as those of a float. Each value is
//! therefore sent as text and converted by the server, and a value sent in its
//! own binary format never goes through the cache.

use super::*;
use crate::drivers::pg_binary;
use crate::drivers::postgres_utils::bind_param;
use sqlx::postgres::PgArguments;
use sqlx::query::Query;

struct ColumnType {
    name: String,
    /// Qualified: a pooled connection may have another `search_path`.
    cast: String,
}

#[derive(Default)]
pub(super) struct ColumnTypes(HashMap<String, ColumnType>);

impl ColumnTypes {
    /// Domains resolve to their base type, without its length: an explicit cast
    /// to `varchar(5)` truncates in silence where an assignment is refused.
    pub(super) async fn load(
        conn: &mut PgConnection,
        schema: &str,
        table: &str,
    ) -> Result<Self, sqlx::Error> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT a.attname::text, b.typname::text, n.nspname::text \
             FROM pg_catalog.pg_attribute a \
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
             JOIN pg_catalog.pg_namespace s ON s.oid = c.relnamespace \
             JOIN pg_catalog.pg_type t ON t.oid = a.atttypid \
             JOIN pg_catalog.pg_type b \
               ON b.oid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END \
             JOIN pg_catalog.pg_namespace n ON n.oid = b.typnamespace \
             WHERE s.nspname::text = $1 AND c.relname::text = $2 \
               AND a.attnum > 0 AND NOT a.attisdropped",
        )
        .bind(schema)
        .bind(table)
        .fetch_all(conn)
        .await?;

        Ok(Self(
            rows.into_iter()
                .map(|(column, name, schema)| {
                    let cast = format!("{}.{}", quote_ident(&schema), quote_ident(&name));
                    (column, ColumnType { name, cast })
                })
                .collect(),
        ))
    }
}

enum Param {
    Text(String),
    Bytes(Vec<u8>),
    Native(Value),
}

/// Collects values and hands out the SQL that stands for each of them.
#[derive(Default)]
pub(super) struct Params {
    types: ColumnTypes,
    values: Vec<Param>,
}

impl Params {
    /// Without types, as behind MotherDuck, values keep their own format.
    pub(super) fn new(types: ColumnTypes) -> Self {
        Self {
            types,
            values: Vec::new(),
        }
    }

    pub(super) fn set_types(&mut self, types: ColumnTypes) {
        self.types = types;
    }

    /// A value written to or compared with `column`.
    pub(super) fn push(&mut self, column: &str, value: &Value) -> String {
        if matches!(value, Value::Null) {
            return "NULL".to_string();
        }
        let index = self.values.len() + 1;
        let Some(column) = self.types.0.get(column) else {
            self.values.push(Param::Native(value.clone()));
            return format!("${index}");
        };
        if let Value::Bytes(bytes) = value {
            self.values.push(Param::Bytes(bytes.clone()));
            // Bytes written to another type only make sense as its text.
            return if column.name == "bytea" {
                format!("${index}::bytea")
            } else {
                format!("convert_from(${index}::bytea, 'UTF8')::{}", column.cast)
            };
        }
        let text = column.input_text(value);
        // Bytes are shown and exported in base64. Given to `bytea` as it is,
        // that text would be stored as its own characters.
        if column.name == "bytea" && !text.starts_with("\\x") {
            self.values.push(Param::Text(text));
            return format!("pg_catalog.decode(${index}::text, 'base64')");
        }
        // `money` reads its input with the separators of the server's locale,
        // where the point of `12.34` may separate thousands.
        let through = if column.name == "money" && is_plain_number(&text) {
            "::pg_catalog.\"numeric\""
        } else {
            ""
        };
        self.values.push(Param::Text(text));
        format!("${index}::text{through}::{}", column.cast)
    }

    /// Text that is not a value of a column, such as a search pattern.
    pub(super) fn push_text(&mut self, text: String) -> String {
        self.values.push(Param::Text(text));
        format!("${}", self.values.len())
    }

    /// Number of values collected so far, to bind a prefix of them.
    pub(super) fn len(&self) -> usize {
        self.values.len()
    }

    pub(super) fn bind<'q>(
        &'q self,
        query: Query<'q, Postgres, PgArguments>,
    ) -> Query<'q, Postgres, PgArguments> {
        self.bind_first(self.values.len(), query)
    }

    pub(super) fn bind_first<'q>(
        &'q self,
        count: usize,
        query: Query<'q, Postgres, PgArguments>,
    ) -> Query<'q, Postgres, PgArguments> {
        let values = &self.values[..count];
        let cacheable = !values.iter().any(|param| matches!(param, Param::Native(_)));
        values
            .iter()
            .fold(query.persistent(cacheable), |query, param| match param {
                Param::Text(text) => query.bind(text),
                Param::Bytes(bytes) => query.bind(bytes),
                Param::Native(value) => bind_param(query, value),
            })
    }
}

impl ColumnType {
    fn input_text(&self, value: &Value) -> String {
        // An array type is named after its element, behind an underscore.
        let is_array = self.name.starts_with('_');
        match value {
            // An edited array comes back as the JSON it was shown as. The only
            // array input that opens with a bracket, `[2:3]={1,2}`, is no JSON.
            Value::Text(text) if is_array && text.trim_start().starts_with('[') => {
                match serde_json::from_str::<Vec<Value>>(text) {
                    Ok(values) if self.name == "_bytea" => {
                        pg_binary::member_text(&Value::Array(bytes_members(values)))
                    }
                    Ok(values) => pg_binary::member_text(&Value::Array(values)),
                    Err(_) => text.clone(),
                }
            }
            Value::Json(json) => json.to_string(),
            Value::Array(values) if self.name == "_bytea" => {
                pg_binary::member_text(&Value::Array(bytes_members(values.clone())))
            }
            Value::Array(_) if !is_array => value.to_json().to_string(),
            _ => pg_binary::member_text(value),
        }
    }
}

/// Reads the base64 members of a `bytea[]`, as `Params::push` does for one value.
/// A member that is not base64 becomes an input the server refuses.
fn bytes_members(values: Vec<Value>) -> Vec<Value> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    values
        .into_iter()
        .map(|value| match value {
            Value::Text(text) if !text.starts_with("\\x") => match STANDARD.decode(&text) {
                Ok(bytes) => Value::Bytes(bytes),
                Err(_) => Value::Text(format!("\\x (not base64) {text}")),
            },
            Value::Array(values) => Value::Array(bytes_members(values)),
            other => other,
        })
        .collect()
}

fn is_plain_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && digits.bytes().filter(|b| *b == b'.').count() <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(columns: &[(&str, &str)]) -> Params {
        Params::new(ColumnTypes(
            columns
                .iter()
                .map(|(column, name)| {
                    let column_type = ColumnType {
                        name: (*name).to_string(),
                        cast: format!("\"pg_catalog\".\"{name}\""),
                    };
                    ((*column).to_string(), column_type)
                })
                .collect(),
        ))
    }

    #[test]
    fn the_statement_does_not_depend_on_the_kind_of_value() {
        let expected = "$1::text::\"pg_catalog\".\"numeric\"";
        for value in [
            Value::Int(3),
            Value::Float(1.5),
            Value::Text("0.1234567890123456789".into()),
        ] {
            assert_eq!(
                params(&[("price", "numeric")]).push("price", &value),
                expected
            );
        }
    }

    #[test]
    fn null_is_not_bound() {
        let mut params = params(&[("day", "date")]);
        assert_eq!(params.push("day", &Value::Null), "NULL");
        assert_eq!(
            params.push("day", &Value::Text("2024-01-01".into())),
            "$1::text::\"pg_catalog\".\"date\""
        );
        assert_eq!(params.len(), 1);
    }

    #[test]
    fn arrays_and_documents_use_the_syntax_of_their_column() {
        let array = Value::Array(vec![
            Value::Int(1),
            Value::Null,
            Value::Text("a \"b\"".into()),
            Value::Bytes(vec![0, 255]),
            Value::Json(serde_json::json!({"k": "v"})),
        ]);
        let column = |name: &str| ColumnType {
            name: name.into(),
            cast: String::new(),
        };
        assert_eq!(
            column("_text").input_text(&array),
            r#"{1,NULL,"a \"b\"","\\x00ff","{\"k\":\"v\"}"}"#
        );
        assert_eq!(
            column("jsonb").input_text(&Value::Array(vec![Value::Int(1), Value::Null])),
            "[1,null]"
        );
        assert_eq!(
            column("_text").input_text(&Value::Text("[\"a,b\", null]".into())),
            r#"{"a,b",NULL}"#
        );
        for text in ["[2:3]={1,2}", "{1,2}"] {
            assert_eq!(column("_int4").input_text(&Value::Text(text.into())), text);
        }
    }

    #[test]
    fn money_does_not_go_through_the_locale() {
        let mut params = params(&[("total", "money")]);
        assert!(
            params
                .push("total", &Value::Float(12.5))
                .contains("numeric")
        );
        assert!(
            !params
                .push("total", &Value::Text("$1,200.00".into()))
                .contains("numeric")
        );
    }
}
