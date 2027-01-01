// SPDX-License-Identifier: Apache-2.0

//! SQLite cannot change most of a table in place, so migrations rebuild it:
//! create the new one, copy, drop the old one, rename. Dropping a table deletes
//! its rows, and the foreign keys pass that on to the tables that refer to it.

use qore_core::{EngineResult, Value};
use sqlparser::ast::{ObjectType, Statement};
use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;

use super::history::{MigrationTarget, sql_str};

/// Why dropping what `sql` drops would change the rows of another table.
pub(crate) async fn refuse_cascading_drop(
    target: &MigrationTarget,
    sql: &str,
) -> EngineResult<Option<String>> {
    for table in dropped_tables(sql) {
        let referring = format!(
            "SELECT DISTINCT m.name FROM sqlite_master m, pragma_foreign_key_list(m.name) f \
             WHERE m.type = 'table' AND lower(f.\"table\") = lower({table}) \
             AND lower(m.name) <> lower({table}) \
             AND f.on_delete IN ('CASCADE', 'SET NULL', 'SET DEFAULT')",
            table = sql_str(&table)
        );
        for row in target.execute(&referring).await?.rows {
            let Some(child) = row.values.first().and_then(Value::as_text) else {
                continue;
            };
            let any = format!("SELECT 1 FROM \"{}\" LIMIT 1", child.replace('"', "\"\""));
            if !target.execute(&any).await?.rows.is_empty() {
                return Ok(Some(format!(
                    "Dropping `{table}` would delete or change the rows of `{child}` that refer \
                     to it. To rebuild the table, start the script with \
                     `PRAGMA foreign_keys = OFF;` and end it with `PRAGMA foreign_keys = ON;`."
                )));
            }
        }
    }
    Ok(None)
}

fn dropped_tables(sql: &str) -> Vec<String> {
    let Ok(statements) = Parser::parse_sql(&SQLiteDialect {}, sql) else {
        return Vec::new();
    };
    statements
        .into_iter()
        .filter_map(|statement| match statement {
            Statement::Drop {
                object_type: ObjectType::Table,
                names,
                ..
            } => Some(names),
            _ => None,
        })
        .flatten()
        .filter_map(|name| Some(name.0.last()?.as_ident()?.value.clone()))
        .collect()
}

/// How many rows refer to a missing one. An older database may already hold some.
pub(crate) async fn broken_references(target: &MigrationTarget) -> EngineResult<i64> {
    let result = target
        .execute("SELECT COUNT(*) FROM pragma_foreign_key_check")
        .await?;
    match result.rows.first().and_then(|row| row.values.first()) {
        Some(Value::Int(count)) => Ok(*count),
        _ => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_table_that_a_statement_drops() {
        for (sql, table) in [
            ("DROP TABLE users", "users"),
            ("-- old\ndrop table if exists main.\"My users\"", "My users"),
            ("DROP TABLE [a]", "a"),
            ("DROP TABLE `a`", "a"),
        ] {
            assert_eq!(dropped_tables(sql), [table], "{sql}");
        }
        assert!(dropped_tables("DROP INDEX i").is_empty());
    }
}
