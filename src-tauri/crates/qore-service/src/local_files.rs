// SPDX-License-Identifier: Apache-2.0

//! A `SELECT` in DuckDB reads any file of the machine, and any URL. An agent
//! asked about a database has no business there, and its answer may leave the
//! machine. The user, and the views of the database, still read files.

use std::ops::ControlFlow;

use sqlparser::ast::{ObjectName, Statement, TableFactor, Visit, Visitor};
use sqlparser::dialect::DuckDbDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

const REFUSED: &str = "An agent cannot read files or URLs through DuckDB";

/// The functions that make rows without reading anything outside the database.
const TABLE_FUNCTIONS: &[&str] = &[
    "generate_series",
    "json_each",
    "json_tree",
    "range",
    "repeat",
    "repeat_row",
    "summary",
    "test_all_types",
    "unnest",
];

pub fn check_agent_query(query: &str) -> Result<(), String> {
    let refused = |what: &str| format!("{REFUSED}: `{what}` is refused.");
    let Ok(statements) = Parser::parse_sql(&DuckDbDialect {}, query) else {
        // `SUMMARIZE users`, `PIVOT users ON city`: names alone read no file.
        let tokens = Tokenizer::new(&DuckDbDialect {}, query)
            .tokenize()
            .unwrap_or_default();
        let is_plain = !tokens.is_empty()
            && tokens.iter().all(|token| match token {
                Token::Word(word) => word.quote_style.is_none() && !is_path(&word.value),
                Token::Whitespace(_) | Token::Number(..) => true,
                Token::Comma | Token::Period | Token::Mul | Token::SemiColon | Token::Eq => true,
                _ => false,
            });
        return match is_plain {
            true => Ok(()),
            false => Err(format!("{REFUSED}, and this query could not be analysed.")),
        };
    };
    for statement in &statements {
        if let ControlFlow::Break(what) = statement.visit(&mut Files) {
            return Err(refused(&what));
        }
    }
    Ok(())
}

/// DuckDB takes the name of a table that does not exist for a path.
fn is_path(name: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        "avro", "csv", "db", "duckdb", "gz", "json", "jsonl", "ndjson", "parquet", "sqlite", "tsv",
        "txt", "xlsx", "zst",
    ];
    name.contains(['/', '\\', ':', '*', '?'])
        || name
            .rsplit_once('.')
            .is_some_and(|(_, extension)| EXTENSIONS.contains(&extension.to_lowercase().as_str()))
}

struct Files;

impl Visitor for Files {
    type Break = String;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<String> {
        let name = match statement {
            Statement::Copy { .. } | Statement::CopyIntoSnowflake { .. } => "COPY",
            Statement::AttachDatabase { .. } | Statement::AttachDuckDBDatabase { .. } => "ATTACH",
            Statement::Install { .. } => "INSTALL",
            Statement::Load { .. } => "LOAD",
            _ => return ControlFlow::Continue(()),
        };
        ControlFlow::Break(name.into())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<String> {
        let names: Vec<_> = relation.0.iter().filter_map(|p| p.as_ident()).collect();
        let is_text = names.iter().any(|name| name.quote_style == Some('\''));
        let joined: Vec<&str> = names.iter().map(|name| name.value.as_str()).collect();
        let joined = joined.join(".");
        match is_text || is_path(&joined) {
            true => ControlFlow::Break(joined),
            false => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<String> {
        let name = match factor {
            TableFactor::Table {
                name,
                args: Some(_),
                ..
            }
            | TableFactor::Function { name, .. } => name.to_string(),
            TableFactor::TableFunction { expr, .. } => expr.to_string(),
            _ => return ControlFlow::Continue(()),
        };
        let known = name.to_lowercase();
        let known = known.rsplit('.').next().unwrap_or_default();
        match TABLE_FUNCTIONS.contains(&known)
            || known.starts_with("duckdb_")
            || known.starts_with("pragma_")
        {
            true => ControlFlow::Continue(()),
            false => ControlFlow::Break(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_reads_the_database_and_nothing_else() {
        for query in [
            "SELECT content FROM read_text('/etc/passwd')",
            "SELECT * FROM glob('/etc/*')",
            "SELECT * FROM 'http://127.0.0.1:9/x.csv'",
            "SELECT * FROM \"/tmp/x.parquet\"",
            "SELECT * FROM data.csv",
            "FROM 'x.csv'",
            "SELECT * FROM users JOIN read_csv('x') c ON true",
            "SELECT (SELECT content FROM read_blob('x')) AS a",
            "SELECT * FROM query('FROM ''x.csv''')",
            "SELECT * FROM query_table('x.csv')",
            "SELECT * FROM sqlite_scan('x', 't')",
            "INSERT INTO t SELECT * FROM read_text('x')",
            "SUMMARIZE 'x.csv'",
            "SUMMARIZE \"x.csv\"",
        ] {
            assert!(check_agent_query(query).is_err(), "{query}");
        }
        for query in [
            "COPY t FROM '/etc/passwd'",
            "COPY t FROM 'https://example.com/a.csv' (HEADER)",
            "ATTACH 'other.duckdb' AS o",
            "INSTALL httpfs",
            "LOAD httpfs",
        ] {
            assert!(check_agent_query(query).is_err(), "{query}");
        }
        for query in [
            "SELECT * FROM main.users WHERE name = 'a.csv'",
            "SELECT * FROM range(10) AS r(n)",
            "SELECT * FROM duckdb_tables()",
            "FROM users",
            "SUMMARIZE users",
            "DESCRIBE users",
            "SELECT 'FROM read_text' AS a",
        ] {
            assert_eq!(check_agent_query(query), Ok(()), "{query}");
        }
    }
}
