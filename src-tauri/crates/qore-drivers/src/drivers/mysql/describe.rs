// SPDX-License-Identifier: Apache-2.0

//! Reads a table from `information_schema`.
//!
//! The servers that speak this protocol do not all have the same views: what
//! came after MySQL 5.6 is asked for separately, and its absence is reported as
//! a gap instead of failing the whole description.

use std::collections::HashMap;

use qore_core::types::{
    CheckConstraint, ForeignKey, GeneratedColumn, SchemaGap, SchemaGapKind, TableColumn,
    TableIndex, TableSchema,
};
use sqlx::MySqlPool;

/// The first column that every index of `information_schema.STATISTICS` rows
/// starts at.
const FIRST: i64 = 1;

type ColumnRow = (
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    Option<String>,
);
type IndexRow = (
    String,
    Option<String>,
    i64,
    i64,
    Option<String>,
    Option<i64>,
    Option<String>,
);

pub(super) async fn describe_table(
    pool: &MySqlPool,
    database: &str,
    table: &str,
) -> Result<TableSchema, sqlx::Error> {
    let mut gaps = Vec::new();
    let mut gap = |kind, name: &str| {
        gaps.push(SchemaGap {
            kind,
            name: name.to_string(),
            detail: None,
        })
    };

    let version: String = sqlx::query_scalar("SELECT CAST(VERSION() AS CHAR)")
        .fetch_one(pool)
        .await?;
    let is_mariadb = version.to_ascii_lowercase().contains("mariadb");

    // CAST to CHAR — information_schema columns are BINARY by default.
    #[allow(clippy::type_complexity)]
    let info: Option<(
        Option<u64>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        r#"
        SELECT TABLE_ROWS, CAST(TABLE_COMMENT AS CHAR), CAST(CREATE_OPTIONS AS CHAR),
               CAST(TABLE_COLLATION AS CHAR), CAST(ENGINE AS CHAR),
               CAST(DEFAULT_COLLATION_NAME AS CHAR)
        FROM information_schema.TABLES
        LEFT JOIN information_schema.SCHEMATA ON SCHEMA_NAME = TABLE_SCHEMA
        WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
        "#,
    )
    .bind(database)
    .bind(table)
    .fetch_optional(pool)
    .await?;
    let (row_count_estimate, comment, options, table_collation, engine, default_collation) =
        info.unwrap_or_default();
    if let Some(options) = options.filter(|options| !options.trim().is_empty()) {
        let kind = if options.contains("partitioned") {
            SchemaGapKind::Partitioning
        } else {
            SchemaGapKind::StorageOption
        };
        gap(kind, table);
    }

    let column_rows: Vec<ColumnRow> = sqlx::query_as(
        r#"
        SELECT CAST(COLUMN_NAME AS CHAR), CAST(COLUMN_TYPE AS CHAR), CAST(IS_NULLABLE AS CHAR),
               CAST(COLUMN_DEFAULT AS CHAR), CAST(COLUMN_KEY AS CHAR), CAST(EXTRA AS CHAR),
               CAST(COLUMN_COMMENT AS CHAR), CAST(COLLATION_NAME AS CHAR)
        FROM information_schema.COLUMNS
        WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
        ORDER BY ORDINAL_POSITION
        "#,
    )
    .bind(database)
    .bind(table)
    .fetch_all(pool)
    .await?;

    let generated: Result<Vec<(String, Option<String>)>, _> = sqlx::query_as(
        r#"
        SELECT CAST(COLUMN_NAME AS CHAR), CAST(GENERATION_EXPRESSION AS CHAR)
        FROM information_schema.COLUMNS
        WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
        "#,
    )
    .bind(database)
    .bind(table)
    .fetch_all(pool)
    .await;
    let mut generated: HashMap<String, String> = generated
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(name, expression)| Some((name, expression.filter(|e| !e.is_empty())?)))
        .collect();

    let columns: Vec<TableColumn> = column_rows
        .into_iter()
        .map(
            |(name, data_type, is_nullable, default, column_key, extra, comment, collation)| {
                let extra = extra.to_ascii_lowercase();
                if extra.contains("invisible") {
                    gap(SchemaGapKind::StorageOption, &name);
                }
                let generated = match generated.remove(&name) {
                    Some(expression) => Some(GeneratedColumn {
                        expression: catalog_expression(&expression, is_mariadb),
                        stored: extra.contains("stored") || extra.contains("persistent"),
                    }),
                    None => {
                        if extra.contains("generated") && !extra.contains("default_generated") {
                            gap(SchemaGapKind::Unavailable, &name);
                        }
                        None
                    }
                };
                let nullable = is_nullable == "YES";
                let default_value = default
                    .filter(|_| generated.is_none())
                    .and_then(|value| default_expression(&value, &data_type, &extra, is_mariadb))
                    .or_else(|| {
                        let updates = on_update(&extra)?;
                        if !nullable {
                            // There is no default to write it after.
                            gap(SchemaGapKind::Unavailable, &name);
                            return None;
                        }
                        Some(format!("NULL{updates}"))
                    });
                TableColumn {
                    is_primary_key: column_key == "PRI",
                    is_auto_increment: extra.contains("auto_increment"),
                    name,
                    data_type,
                    nullable,
                    default_value,
                    generated,
                    comment: comment.filter(|comment| !comment.is_empty()),
                    collation: collation.filter(|name| Some(name) != table_collation.as_ref()),
                    ..Default::default()
                }
            },
        )
        .collect();

    // FK rows in KEY_COLUMN_USAGE have REFERENCED_TABLE_NAME populated.
    let fk_rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        r#"
        SELECT CAST(COLUMN_NAME AS CHAR), CAST(REFERENCED_TABLE_NAME AS CHAR),
               CAST(REFERENCED_COLUMN_NAME AS CHAR), CAST(REFERENCED_TABLE_SCHEMA AS CHAR),
               CAST(CONSTRAINT_NAME AS CHAR)
        FROM information_schema.KEY_COLUMN_USAGE
        WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND REFERENCED_TABLE_NAME IS NOT NULL
        ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION
        "#,
    )
    .bind(database)
    .bind(table)
    .fetch_all(pool)
    .await?;
    let rules: HashMap<String, (String, String)> = if fk_rows.is_empty() {
        HashMap::new()
    } else {
        let rows: Result<Vec<(String, String, String)>, _> = sqlx::query_as(
            r#"
            SELECT CAST(CONSTRAINT_NAME AS CHAR), CAST(DELETE_RULE AS CHAR),
                   CAST(UPDATE_RULE AS CHAR)
            FROM information_schema.REFERENTIAL_CONSTRAINTS
            WHERE CONSTRAINT_SCHEMA = ? AND TABLE_NAME = ?
            "#,
        )
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await;
        rows.unwrap_or_default()
            .into_iter()
            .map(|(name, delete, update)| (name, (delete, update)))
            .collect()
    };
    let mut foreign_keys: Vec<ForeignKey> = fk_rows
        .into_iter()
        .map(
            |(column, referenced_table, referenced_column, referenced_database, name)| {
                let rule = rules.get(&name);
                if rule.is_none() {
                    gap(SchemaGapKind::ConstraintOption, &name);
                }
                let action = |rule: Option<&String>| {
                    rule.filter(|action| action.as_str() != "NO ACTION")
                        .cloned()
                };
                ForeignKey {
                    column,
                    referenced_table,
                    referenced_column,
                    referenced_database: Some(referenced_database),
                    on_delete: action(rule.map(|(delete, _)| delete)),
                    on_update: action(rule.map(|(_, update)| update)),
                    constraint_name: Some(name),
                    ..Default::default()
                }
            },
        )
        .collect();
    ForeignKey::number_positions(&mut foreign_keys);

    let checks = read_checks(pool, database, table, is_mariadb).await;
    match &checks {
        None => gap(SchemaGapKind::Unavailable, "CHECK"),
        Some(checks) => {
            for (check, _) in checks.iter().filter(|(_, enforced)| !enforced) {
                gap(
                    SchemaGapKind::ConstraintOption,
                    check.name.as_deref().unwrap_or_default(),
                );
            }
        }
    }

    let triggers: Result<Vec<(String,)>, _> = sqlx::query_as(
        r#"
        SELECT CAST(TRIGGER_NAME AS CHAR) FROM information_schema.TRIGGERS
        WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ?
        ORDER BY TRIGGER_NAME
        "#,
    )
    .bind(database)
    .bind(table)
    .fetch_all(pool)
    .await;
    for (name,) in triggers.unwrap_or_default() {
        gap(SchemaGapKind::Trigger, &name);
    }

    let indexes = read_indexes(pool, database, table).await?;
    for name in hidden_indexes(pool, database, table, is_mariadb).await {
        gap(SchemaGapKind::StorageOption, &name);
    }
    // What a table created without a word about it would not get.
    let own: Vec<String> = [
        engine
            .filter(|engine| !engine.eq_ignore_ascii_case("InnoDB"))
            .map(|engine| format!("ENGINE={engine}")),
        table_collation
            .filter(|name| Some(name) != default_collation.as_ref())
            .map(|name| format!("COLLATE={name}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !own.is_empty() {
        gaps.push(SchemaGap {
            kind: SchemaGapKind::StorageOption,
            name: table.to_string(),
            detail: Some(own.join(" ")),
        });
    }
    let primary_key = indexes
        .iter()
        .find(|index| index.is_primary)
        .map(|index| index.columns.clone())
        .or_else(|| {
            let key: Vec<String> = columns
                .iter()
                .filter(|column| column.is_primary_key)
                .map(|column| column.name.clone())
                .collect();
            (!key.is_empty()).then_some(key)
        });

    Ok(TableSchema {
        columns,
        primary_key,
        foreign_keys,
        row_count_estimate,
        indexes,
        checks: checks
            .unwrap_or_default()
            .into_iter()
            .map(|(check, _)| check)
            .collect(),
        comment: comment.filter(|comment| !comment.is_empty()),
        gaps: Some(gaps),
    })
}

/// Each check and whether it is enforced; `None` when the server has no such view.
async fn read_checks(
    pool: &MySqlPool,
    database: &str,
    table: &str,
    is_mariadb: bool,
) -> Option<Vec<(CheckConstraint, bool)>> {
    // MariaDB names a check after its column, so that only the pair with the
    // table is unique there; MySQL has no TABLE_NAME in this view.
    let sql = if is_mariadb {
        r#"
        SELECT CAST(CONSTRAINT_NAME AS CHAR), CAST(CHECK_CLAUSE AS CHAR), 'YES'
        FROM information_schema.CHECK_CONSTRAINTS
        WHERE CONSTRAINT_SCHEMA = ? AND TABLE_NAME = ?
        ORDER BY CONSTRAINT_NAME
        "#
    } else {
        r#"
        SELECT CAST(c.CONSTRAINT_NAME AS CHAR), CAST(c.CHECK_CLAUSE AS CHAR),
               CAST(t.ENFORCED AS CHAR)
        FROM information_schema.CHECK_CONSTRAINTS c
        JOIN information_schema.TABLE_CONSTRAINTS t
          ON t.CONSTRAINT_SCHEMA = c.CONSTRAINT_SCHEMA AND t.CONSTRAINT_NAME = c.CONSTRAINT_NAME
        WHERE t.TABLE_SCHEMA = ? AND t.TABLE_NAME = ? AND t.CONSTRAINT_TYPE = 'CHECK'
        ORDER BY c.CONSTRAINT_NAME
        "#
    };
    let rows: Vec<(String, String, String)> = sqlx::query_as(sql)
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await
        .ok()?;
    Some(
        rows.into_iter()
            .map(|(name, clause, enforced)| {
                let check = CheckConstraint {
                    name: Some(name),
                    expression: catalog_expression(&clause, is_mariadb),
                };
                (check, enforced == "YES")
            })
            .collect(),
    )
}

/// The indexes that the optimizer was told to ignore, where the server can be.
async fn hidden_indexes(
    pool: &MySqlPool,
    database: &str,
    table: &str,
    is_mariadb: bool,
) -> Vec<String> {
    let sql = if is_mariadb {
        "SELECT DISTINCT CAST(INDEX_NAME AS CHAR) FROM information_schema.STATISTICS \
         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND IGNORED = 'YES' ORDER BY 1"
    } else {
        "SELECT DISTINCT CAST(INDEX_NAME AS CHAR) FROM information_schema.STATISTICS \
         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND IS_VISIBLE = 'NO' ORDER BY 1"
    };
    sqlx::query_scalar(sql)
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
}

async fn read_indexes(
    pool: &MySqlPool,
    database: &str,
    table: &str,
) -> Result<Vec<TableIndex>, sqlx::Error> {
    let rows: Vec<IndexRow> = sqlx::query_as(
        r#"
        SELECT CAST(INDEX_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR), CAST(NON_UNIQUE AS SIGNED),
               CAST(SEQ_IN_INDEX AS SIGNED), CAST(INDEX_TYPE AS CHAR),
               CAST(SUB_PART AS SIGNED), CAST(COLLATION AS CHAR)
        FROM information_schema.STATISTICS
        WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
        ORDER BY INDEX_NAME, SEQ_IN_INDEX
        "#,
    )
    .bind(database)
    .bind(table)
    .fetch_all(pool)
    .await?;

    // Functional key parts, since MySQL 8.0.13, have an expression and no name.
    let mut expressions: HashMap<(String, i64), String> = HashMap::new();
    if rows.iter().any(|row| row.1.is_none()) {
        let found: Vec<(String, i64, Option<String>)> = sqlx::query_as(
            r#"
            SELECT CAST(INDEX_NAME AS CHAR), CAST(SEQ_IN_INDEX AS SIGNED),
                   CAST(EXPRESSION AS CHAR)
            FROM information_schema.STATISTICS
            WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND COLUMN_NAME IS NULL
            "#,
        )
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await?;
        for (name, rank, expression) in found {
            let expression = catalog_expression(&expression.unwrap_or_default(), false);
            expressions.insert((name, rank), expression);
        }
    }

    let mut indexes: Vec<TableIndex> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut is_plain = true;
    for (name, column, non_unique, rank, index_type, length, collation) in rows {
        if rank == FIRST {
            finish(&mut indexes, &mut parts, &mut is_plain, database, table);
            indexes.push(TableIndex {
                is_unique: non_unique == 0,
                is_primary: name == "PRIMARY",
                index_type: index_type.map(|kind| kind.to_lowercase()),
                name: name.clone(),
                ..Default::default()
            });
        }
        let Some(index) = indexes.last_mut() else {
            continue;
        };
        let full_text = matches!(index.index_type.as_deref(), Some("fulltext" | "spatial"));
        let mut part = match &column {
            Some(column) => quote(column),
            None => format!(
                "({})",
                expressions
                    .get(&(name.clone(), rank))
                    .map_or("", String::as_str)
            ),
        };
        if column.is_none() {
            is_plain = false;
        }
        if let Some(length) = length.filter(|_| !full_text) {
            part.push_str(&format!("({length})"));
            is_plain = false;
        }
        if collation.as_deref() == Some("D") {
            part.push_str(" DESC");
            is_plain = false;
        }
        index.columns.push(column.unwrap_or_else(|| part.clone()));
        parts.push(part);
    }
    finish(&mut indexes, &mut parts, &mut is_plain, database, table);
    Ok(indexes)
}

/// Closes the last index: the server has no statement for one, so the parts
/// that its columns do not say are written out here.
fn finish(
    indexes: &mut [TableIndex],
    parts: &mut Vec<String>,
    is_plain: &mut bool,
    database: &str,
    table: &str,
) {
    if let Some(index) = indexes.last_mut()
        && !*is_plain
        && !index.is_primary
    {
        index.definition = Some(format!(
            "CREATE {}INDEX {} ON {}.{} ({})",
            if index.is_unique { "UNIQUE " } else { "" },
            quote(&index.name),
            quote(database),
            quote(table),
            parts.join(", ")
        ));
    }
    parts.clear();
    *is_plain = true;
}

fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// Expressions come wrapped in parentheses, and MySQL escapes their quotes as
/// if they stood in a string.
fn catalog_expression(text: &str, is_mariadb: bool) -> String {
    let mut text = text.trim().to_string();
    if !is_mariadb {
        let mut unescaped = String::with_capacity(text.len());
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            unescaped.push(match c {
                '\\' => chars.next().unwrap_or('\\'),
                c => c,
            });
        }
        text = unescaped;
    }
    text = without_backslash_escapes(&text);
    let mut depth = 0i32;
    let mut quote = None;
    for (index, c) in text.char_indices() {
        match (quote, c) {
            (Some(open), _) if open == c => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            let whole = index + c.len_utf8() == text.len() && text.starts_with('(');
            return if whole {
                text[1..text.len() - 1].to_string()
            } else {
                text
            };
        }
    }
    text
}

/// The catalogs escape text with backslashes whatever the session, and ours
/// takes a backslash for itself (`NO_BACKSLASH_ESCAPES`).
fn without_backslash_escapes(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\'' | '"'), '\\') => match chars.next() {
                Some('n') => plain.push('\n'),
                Some('r') => plain.push('\r'),
                Some('0') => plain.push('\0'),
                Some(escaped) => {
                    if quote == Some(escaped) {
                        plain.push(escaped);
                    }
                    plain.push(escaped);
                }
                None => plain.push('\\'),
            },
            _ => {
                match quote {
                    Some(open) if open == c => quote = None,
                    None if matches!(c, '\'' | '"' | '`') => quote = Some(c),
                    _ => {}
                }
                plain.push(c);
            }
        }
    }
    plain
}

/// MySQL reports a literal without its quotes, and tells an expression by its
/// `EXTRA`; MariaDB reports both as they would be written.
///
/// `ON UPDATE CURRENT_TIMESTAMP` follows the default, as it does in the clause.
fn default_expression(
    value: &str,
    data_type: &str,
    extra: &str,
    is_mariadb: bool,
) -> Option<String> {
    let is_now = value.to_ascii_uppercase().starts_with("CURRENT_TIMESTAMP");
    let mut text = if is_mariadb {
        if value.eq_ignore_ascii_case("null") {
            return None;
        }
        without_backslash_escapes(value)
    } else if is_now {
        value.to_string()
    } else if extra.contains("default_generated") {
        format!("({})", catalog_expression(value, false))
    } else if is_numeric(data_type) || is_binary(data_type) && value.starts_with("0x") {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "''"))
    };
    text.extend(on_update(extra));
    Some(text)
}

fn on_update(extra: &str) -> Option<String> {
    let (_, update) = extra.split_once("on update ")?;
    Some(format!(" ON UPDATE {}", update.trim().to_ascii_uppercase()))
}

/// The default of these is reported in hexadecimal, whatever it was.
fn is_binary(data_type: &str) -> bool {
    let data_type = data_type.to_ascii_lowercase();
    data_type.starts_with("binary") || data_type.starts_with("varbinary")
}

fn is_numeric(data_type: &str) -> bool {
    let data_type = data_type.to_ascii_lowercase();
    let name = data_type.split(['(', ' ']).next().unwrap_or_default();
    name.ends_with("int") && name != "point" && name != "multipoint"
        || matches!(
            name,
            "integer" | "decimal" | "numeric" | "float" | "double" | "real" | "bit" | "year"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_read_as_they_would_be_written() {
        let mysql = |value: &str, data_type: &str, extra: &str| {
            default_expression(value, data_type, extra, false).unwrap()
        };
        assert_eq!(mysql("it's", "varchar(20)", ""), "'it''s'");
        assert_eq!(mysql("1.50", "decimal(10,2)", ""), "1.50");
        assert_eq!(mysql("b'101'", "bit(3)", ""), "b'101'");
        assert_eq!(mysql("7", "bigint unsigned", ""), "7");
        assert_eq!(mysql("0x616263", "varbinary(20)", ""), "0x616263");
        assert_eq!(mysql("0x61", "varchar(20)", ""), "'0x61'");
        assert_eq!(mysql("2024-01-01", "date", ""), "'2024-01-01'");
        assert_eq!(
            mysql("CURRENT_TIMESTAMP(3)", "datetime(3)", "default_generated"),
            "CURRENT_TIMESTAMP(3)"
        );
        assert_eq!(
            mysql(
                "CURRENT_TIMESTAMP",
                "timestamp",
                "default_generated on update current_timestamp"
            ),
            "CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP"
        );
        assert_eq!(
            mysql(
                r"concat(_latin1\'a\',\'b\')",
                "varchar(4)",
                "default_generated"
            ),
            "(concat(_latin1'a','b'))"
        );
        assert_eq!(mysql(r"a\b", "varchar(4)", ""), r"'a\b'");
        assert_eq!(
            mysql(
                r"concat(\'b\\\'c\',\'\\\\\')",
                "varchar(4)",
                "default_generated"
            ),
            r"(concat('b''c','\'))"
        );
        assert_eq!(
            default_expression(r"concat('b\'c','\\','it''s\n')", "text", "", true).unwrap(),
            "concat('b''c','\\','it''s\n')"
        );
        assert_eq!(default_expression("NULL", "text", "", true), None);
        assert_eq!(
            default_expression("'it''s'", "text", "", true).unwrap(),
            "'it''s'"
        );
    }

    #[test]
    fn an_expression_loses_its_own_parentheses_only() {
        assert_eq!(catalog_expression("(`a` > 0)", false), "`a` > 0");
        assert_eq!(
            catalog_expression("(`a` <> 3) or (`b` is null)", false),
            "(`a` <> 3) or (`b` is null)"
        );
        assert_eq!(catalog_expression("`a` = ')'", true), "`a` = ')'");
    }
}
