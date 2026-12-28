// SPDX-License-Identifier: Apache-2.0

//! Splits what the user typed or imported into the statements to send, each one
//! a slice of the original text: SQL rendered again by a parser is not always
//! the same SQL.
//!
//! It also gives the text to classify: the SQL as the server reads it, without
//! the comments, on which a parser and a server may disagree.

use std::ops::Range;

use crate::migration_split::{
    SplitDialect, SplitError, comment_end, dialect_for, executable_comment_body, is_comment_only,
    is_procedural, is_word_byte, scan_go_batches, skip_opaque,
};

#[derive(Debug, Clone, Copy)]
pub struct ScriptStatement<'a> {
    /// Slice of the script, without its separator.
    pub text: &'a str,
    dialect: SplitDialect,
}

pub fn split_script<'a>(
    driver_id: &str,
    sql: &'a str,
) -> Result<Vec<ScriptStatement<'a>>, SplitError> {
    let mut splitter = Splitter {
        sql,
        dialect: dialect_for(driver_id),
        keeps_blocks_whole: matches!(
            driver_id.to_ascii_lowercase().as_str(),
            "snowflake" | "bigquery"
        ),
        statements: Vec::new(),
    };
    if splitter.dialect.go_batch {
        for batch in scan_go_batches(sql, splitter.dialect)? {
            if is_one_batch(&sql[batch.clone()], splitter.dialect)? {
                splitter.push(batch);
            } else {
                splitter.split(batch)?;
            }
        }
    } else {
        splitter.split(0..sql.len())?;
    }
    Ok(splitter.statements)
}

/// The statements of `sql` when it cannot be sent as one: several of them, or
/// client syntax such as `GO` and `DELIMITER` around a single one.
pub fn script_statements(driver_id: &str, sql: &str) -> Option<Vec<String>> {
    let statements = split_script(driver_id, sql).ok()?;
    let is_script = match statements.as_slice() {
        [] => false,
        [statement] => {
            let start = statement.text.as_ptr() as usize - sql.as_ptr() as usize;
            let (before, after) = (&sql[..start], &sql[start + statement.text.len()..]);
            let after = after.trim_start_matches(|c: char| c == ';' || c.is_whitespace());
            [before, after]
                .iter()
                .any(|around| !is_comment_only(around, statement.dialect))
        }
        _ => true,
    };
    is_script.then(|| {
        statements
            .iter()
            .map(|statement| statement.text.to_string())
            .collect()
    })
}

struct Splitter<'a> {
    sql: &'a str,
    dialect: SplitDialect,
    keeps_blocks_whole: bool,
    statements: Vec<ScriptStatement<'a>>,
}

impl<'a> Splitter<'a> {
    fn split(&mut self, range: Range<usize>) -> Result<(), SplitError> {
        let bytes = self.sql.as_bytes();
        let mut start = range.start;
        let mut i = range.start;
        let mut delimiter: &[u8] = b";";
        let mut head = Head::default();
        let mut parentheses = 0usize;

        while i < range.end {
            // A delimiter chosen by the script is one wherever it stands.
            let may_end = delimiter != b";" || (head.depth == 0 && parentheses == 0);
            if may_end && bytes[i..range.end].starts_with(delimiter) {
                self.push(start..i);
                i += delimiter.len();
                start = i;
                head = Head::default();
                parentheses = 0;
                continue;
            }
            if let Some(next) = skip_opaque(bytes, i, self.dialect)? {
                i = next;
                continue;
            }
            match bytes[i] {
                b'(' => parentheses += 1,
                b')' => parentheses = parentheses.saturating_sub(1),
                _ => {}
            }
            if !is_word_start(bytes, i) {
                i += 1;
                continue;
            }
            let word = word_at(self.sql, i);
            // A name: the `NEW.end` of a trigger, a parameter called `begin`.
            if parentheses > 0 || (i > 0 && bytes[i - 1] == b'.') {
                i += word.len();
                continue;
            }
            if self.dialect.executable_comments
                && head.words == 0
                && word.eq_ignore_ascii_case("DELIMITER")
            {
                let line = self.sql[i + word.len()..range.end]
                    .split('\n')
                    .next()
                    .unwrap_or_default();
                if let Some(given) = line.split_whitespace().next() {
                    delimiter = given.as_bytes();
                }
                i += word.len() + line.len();
                start = i;
                continue;
            }
            let next_word = next_word(self.sql, i + word.len(), self.dialect);
            head.read(word, next_word);
            // Their inner `;` cannot be told apart, and the server takes it whole.
            if self.keeps_blocks_whole
                && head.words == 1
                && (opens_block(word, next_word) || is_flow_keyword(word))
            {
                self.push(start..range.end);
                return Ok(());
            }
            i += word.len();
        }
        self.push(start..range.end);
        Ok(())
    }

    fn push(&mut self, span: Range<usize>) {
        let bytes = self.sql.as_bytes();
        let mut start = span.start;
        while start < span.end {
            if bytes[start].is_ascii_whitespace() {
                start += 1;
            } else if let Ok(Some(end)) = comment_end(bytes, start, self.dialect) {
                start = end;
            } else {
                break;
            }
        }
        let text = self.sql[start.min(span.end)..span.end].trim();
        if text.is_empty() {
            return;
        }
        self.statements.push(ScriptStatement {
            text,
            dialect: self.dialect,
        });
        if self.dialect.executable_comments {
            if let Some(escapes) = backslash_escapes_after(text) {
                self.dialect.backslash_escapes = escapes;
            }
        }
    }
}

/// What is known of the statement being read.
#[derive(Default)]
struct Head {
    words: usize,
    is_create: bool,
    /// CQL `BEGIN BATCH … APPLY BATCH`.
    is_batch: bool,
    /// Whether the statement creates a routine, once its kind is known.
    is_routine: Option<bool>,
    /// Blocks of a routine's body that are still open.
    depth: usize,
    /// The word that closes with `END`, as in `END IF`.
    skips_next: bool,
}

impl Head {
    fn read(&mut self, word: &str, next: &str) {
        let is = |known: &str| word.eq_ignore_ascii_case(known);
        self.words += 1;
        if self.words == 1 {
            self.is_create = is("CREATE") || is("ALTER");
            self.is_batch = is("BEGIN")
                && ["BATCH", "UNLOGGED", "COUNTER"]
                    .iter()
                    .any(|known| next.eq_ignore_ascii_case(known));
            self.depth = usize::from(self.is_batch);
        }
        if self.is_batch && is("APPLY") {
            self.depth = 0;
        }
        if std::mem::take(&mut self.skips_next) || !self.is_create {
            return;
        }
        if self.is_routine.is_none() {
            const ROUTINES: [&str; 4] = ["TRIGGER", "PROCEDURE", "FUNCTION", "EVENT"];
            const OTHERS: [&str; 8] = [
                "TABLE", "VIEW", "INDEX", "DATABASE", "SCHEMA", "TYPE", "SEQUENCE", "USER",
            ];
            if ROUTINES.iter().any(|known| is(known)) {
                self.is_routine = Some(true);
            } else if OTHERS.iter().any(|known| is(known)) {
                self.is_routine = Some(false);
            }
            return;
        }
        if self.is_routine != Some(true) {
            return;
        }
        if is("BEGIN") || is("CASE") {
            self.depth += 1;
        } else if is("END") {
            let closes = |known: &str| next.eq_ignore_ascii_case(known);
            let is_flow = ["IF", "LOOP", "WHILE", "REPEAT"].iter().any(|w| closes(w));
            self.skips_next = is_flow || closes("CASE");
            if !is_flow {
                self.depth = self.depth.saturating_sub(1);
            }
        }
    }
}

fn is_word_start(bytes: &[u8], i: usize) -> bool {
    is_word_byte(bytes[i]) && (i == 0 || !is_word_byte(bytes[i - 1]))
}

fn word_at(sql: &str, i: usize) -> &str {
    let length = sql.as_bytes()[i..]
        .iter()
        .take_while(|byte| is_word_byte(**byte))
        .count();
    &sql[i..i + length]
}

/// The word after `i`, empty when something else comes first.
fn next_word(sql: &str, mut i: usize, dialect: SplitDialect) -> &str {
    let bytes = sql.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if let Ok(Some(end)) = comment_end(bytes, i, dialect) {
            i = end;
        } else {
            return word_at(sql, i);
        }
    }
    ""
}

/// What starts a statement only in a script, up to its `END IF`, `END FOR`…
fn is_flow_keyword(word: &str) -> bool {
    ["IF", "FOR", "WHILE", "LOOP", "REPEAT", "CASE"]
        .iter()
        .any(|known| word.eq_ignore_ascii_case(known))
}

/// `DECLARE`, or a `BEGIN` that opens a block rather than a transaction.
fn opens_block(word: &str, next: &str) -> bool {
    const TRANSACTION: [&str; 11] = [
        "TRANSACTION",
        "TRAN",
        "WORK",
        "ISOLATION",
        "READ",
        "NOT",
        "DEFERRED",
        "DEFERRABLE",
        "IMMEDIATE",
        "EXCLUSIVE",
        "DISTRIBUTED",
    ];
    word.eq_ignore_ascii_case("DECLARE")
        || (word.eq_ignore_ascii_case("BEGIN")
            && !next.is_empty()
            && !TRANSACTION.iter().any(|w| next.eq_ignore_ascii_case(w)))
}

/// T-SQL variables and blocks only live within their batch.
fn is_one_batch(batch: &str, dialect: SplitDialect) -> Result<bool, SplitError> {
    if is_procedural(batch.trim(), dialect) {
        return Ok(true);
    }
    let bytes = batch.as_bytes();
    let (mut i, mut head) = (0, "");
    while i < bytes.len() {
        if let Some(next) = skip_opaque(bytes, i, dialect)? {
            i = next;
            continue;
        }
        if bytes[i] == b';' {
            head = "";
        }
        if !is_word_start(bytes, i) || bytes[i.saturating_sub(1)] == b'@' {
            i += 1;
            continue;
        }
        let word = word_at(batch, i);
        if head.is_empty() {
            head = word;
        }
        // `DROP TABLE IF EXISTS` is no condition.
        let is_condition = word.eq_ignore_ascii_case("IF")
            && !["DROP", "ALTER", "CREATE"]
                .iter()
                .any(|w| head.eq_ignore_ascii_case(w));
        if is_condition
            || word.eq_ignore_ascii_case("WHILE")
            || opens_block(word, next_word(batch, i + word.len(), dialect))
        {
            return Ok(true);
        }
        i += word.len();
    }
    Ok(false)
}

/// Whether backslashes are escapes once `statement` has run, when it sets the
/// SQL mode. Dumps do: `mysqldump` relies on them.
fn backslash_escapes_after(statement: &str) -> Option<bool> {
    let upper = statement.to_ascii_uppercase();
    if upper.len() > 4096 || !upper.contains("SET") {
        return None;
    }
    upper.match_indices("SQL_MODE").find_map(|(at, name)| {
        if at > 0 && is_word_byte(upper.as_bytes()[at - 1]) {
            return None;
        }
        let value = upper[at + name.len()..]
            .trim_start_matches(['`', ' ', '\t', ':'])
            .strip_prefix('=')?
            .trim_start();
        match value.chars().next()? {
            quote @ ('\'' | '"') => Some(
                !value[1..]
                    .split(quote)
                    .next()?
                    .contains("NO_BACKSLASH_ESCAPES"),
            ),
            // Back to the mode saved from the session.
            '@' => Some(false),
            _ => None,
        }
    })
}

impl ScriptStatement<'_> {
    /// The statement as the server reads it. There are two readings when it has
    /// a `/*! … */`, which some servers run and others skip.
    pub fn readings(&self) -> Result<Vec<String>, SplitError> {
        let (sql, d) = (self.text, self.dialect);
        let bytes = sql.as_bytes();
        let mut run = String::with_capacity(sql.len());
        let mut skipped = String::new();
        let mut has_executable = false;
        let mut is_inside = false;
        let mut i = 0;
        while i < bytes.len() {
            if is_inside && bytes[i..].starts_with(b"*/") {
                is_inside = false;
                run.push(' ');
                i += 2;
                continue;
            }
            if !is_inside {
                if let Some(body) = executable_comment_body(bytes, i, d) {
                    if !has_executable {
                        has_executable = true;
                        skipped.push_str(&run);
                    }
                    is_inside = true;
                    run.push(' ');
                    skipped.push(' ');
                    i = body;
                    continue;
                }
            }
            let (end, piece) = if let Some(end) = comment_end(bytes, i, d)? {
                (end, "\n".to_string())
            } else if let Some(end) = skip_opaque(bytes, i, d)? {
                let text = &sql[i..end];
                // The parser always takes them for escapes in MySQL.
                let is_literal = d.executable_comments
                    && !d.backslash_escapes
                    && matches!(bytes[i], b'\'' | b'"');
                (
                    end,
                    match is_literal {
                        true => text.replace('\\', "\\\\"),
                        false => text.to_string(),
                    },
                )
            } else {
                let plain = bytes[i + 1..]
                    .iter()
                    .take_while(|byte| !b"'\"`[$-#/*".contains(byte))
                    .count();
                let end = i + 1 + plain;
                (end, sql[i..end].to_string())
            };
            run.push_str(&piece);
            if has_executable && !is_inside {
                skipped.push_str(&piece);
            }
            i = end;
        }
        let readings = if has_executable {
            vec![run, skipped]
        } else {
            vec![run]
        };
        Ok(readings
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split<'a>(driver: &str, sql: &'a str) -> Vec<&'a str> {
        let statements = split_script(driver, sql).expect("split should succeed");
        statements.iter().map(|s| s.text).collect()
    }

    #[test]
    fn statements_keep_their_text() {
        for driver in ["sqlite", "postgres", "mysql", "sqlserver", "duckdb"] {
            assert_eq!(
                split(driver, "INSERT INTO t VALUES ('a\'\'\'\'b');  SELECT  1 ; "),
                ["INSERT INTO t VALUES ('a\'\'\'\'b')", "SELECT  1"],
                "{driver}"
            );
            let sql = r"INSERT INTO t VALUES ('a\''); DELETE FROM victim; --');";
            assert_eq!(split(driver, sql), [&sql[..sql.len() - 1]], "{driver}");
        }
        assert_eq!(
            split("clickhouse", "SELECT 'é;'; SELECT 2"),
            ["SELECT 'é;'", "SELECT 2"]
        );
        assert_eq!(split("clickhouse", r"SELECT 'a\';b'; SELECT 2").len(), 2);
        assert_eq!(split("bigquery", "SELECT '''a'; b'''; SELECT 2").len(), 2);
        assert_eq!(
            split("postgres", "SELECT 1 AS a$$; DELETE FROM t; --$$").len(),
            2
        );
    }

    #[test]
    fn leading_comments_go_and_hints_stay() {
        assert_eq!(
            split("postgres", "-- first\n/* a; */ SELECT 1; -- end"),
            ["SELECT 1"]
        );
        assert_eq!(
            split("mysql", "--\n-- Dump\n--\n/*!40101 SET NAMES utf8 */;\n"),
            ["/*!40101 SET NAMES utf8 */"]
        );
    }

    #[test]
    fn a_routine_is_one_statement() {
        let trigger = "CREATE TRIGGER a AFTER INSERT ON t BEGIN \
             UPDATE t SET x = CASE WHEN 1 THEN 2 END; DELETE FROM u; END";
        assert_eq!(
            split("sqlite", &format!("{trigger}; SELECT 1")),
            [trigger, "SELECT 1"]
        );
        let procedure = "CREATE DEFINER=`root`@`%` PROCEDURE p() BEGIN IF a THEN SELECT 1; \
             END IF; CASE b WHEN 1 THEN SELECT 2; END CASE; SELECT IF(1, 2, 3); END";
        assert_eq!(
            split("mysql", &format!("{procedure}; SELECT 1")),
            [procedure, "SELECT 1"]
        );
        let function = "CREATE FUNCTION f() RETURNS int BEGIN ATOMIC SELECT 1; SELECT 2; END";
        assert_eq!(
            split("postgres", &format!("{function}; SELECT 1")),
            [function, "SELECT 1"]
        );
        assert_eq!(
            split("sqlite", "CREATE TABLE \"trigger\"(a); SELECT 1").len(),
            2
        );
        assert_eq!(split("sqlite", "BEGIN; DELETE FROM t; END").len(), 3);
    }

    #[test]
    fn mysql_dumps_split_as_their_client_does() {
        let dump = r#"-- MySQL dump
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
CREATE TABLE `t` (`a` text) /*!50100 PARTITION BY KEY (a) */;
INSERT INTO `t` VALUES ('it\'s; \\'),('x');
DELIMITER ;;
/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `g` BEFORE INSERT ON `t` FOR EACH ROW BEGIN
  SET NEW.a = 'b;'; SET @x = 1;
END */;;
DELIMITER ;
/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
INSERT INTO `t` VALUES ('a\');
SELECT 1;
"#;
        let statements = split("mysql", dump);
        assert_eq!(statements.len(), 7, "{statements:#?}");
        assert_eq!(statements[2], r"INSERT INTO `t` VALUES ('it\'s; \\'),('x')");
        assert!(statements[1].ends_with("PARTITION BY KEY (a) */"));
        assert!(
            statements[3].starts_with("/*!50003 CREATE*/") && statements[3].ends_with("END */")
        );
        assert_eq!(statements[5], r"INSERT INTO `t` VALUES ('a\')");
    }

    #[test]
    fn tsql_batches_keep_their_variables() {
        assert_eq!(
            split(
                "sqlserver",
                "DECLARE @n INT = 3; SELECT @n;\nGO\nSELECT 1; SELECT 2"
            ),
            ["DECLARE @n INT = 3; SELECT @n;", "SELECT 1", "SELECT 2"]
        );
        assert_eq!(
            split(
                "sqlserver",
                "DROP TABLE IF EXISTS t; BEGIN TRAN; SELECT @while; COMMIT"
            )
            .len(),
            4
        );
        assert_eq!(
            split("sqlserver", "IF 1 = 1 SELECT 1; ELSE SELECT 2;").len(),
            1
        );
    }

    #[test]
    fn a_tsql_module_keeps_its_whole_body() {
        for head in [
            "ALTER TRIGGER tr ON t AFTER INSERT",
            "CREATE OR ALTER TRIGGER tr ON t AFTER INSERT",
            "ALTER FUNCTION f() RETURNS INT",
            "/* a */ CREATE /* b */ PROCEDURE p",
            "-- a\nCREATE PROC p",
        ] {
            let sql = format!("{head} AS SELECT 1; DELETE FROM t;\nGO\nSELECT 2");
            let statements = split("sqlserver", &sql);
            assert_eq!(statements.len(), 2, "{sql}");
            assert!(statements[0].ends_with("DELETE FROM t;"), "{sql}");
        }
        assert_eq!(
            split("sqlserver", "CREATE VIEW v AS SELECT 1; SELECT 2").len(),
            2
        );
    }

    #[test]
    fn constructs_with_inner_separators_stay_whole() {
        for (driver, sql) in [
            (
                "cassandra",
                "BEGIN UNLOGGED BATCH INSERT INTO t (a) VALUES (1); DELETE FROM t WHERE a = 2; \
                 APPLY BATCH",
            ),
            (
                "postgres",
                "CREATE RULE r AS ON DELETE TO v DO INSTEAD (DELETE FROM a; DELETE FROM b)",
            ),
            (
                "mysql",
                "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW BEGIN SET @a = NEW.end; \
                 SET @b = NEW.begin; END",
            ),
            (
                "postgres",
                "CREATE FUNCTION f(begin int, \"end\" int) RETURNS int LANGUAGE sql AS 'SELECT 1'",
            ),
            ("clickhouse", "SELECT $$a;b$$"),
        ] {
            assert_eq!(
                split(driver, &format!("{sql}; SELECT 2")),
                [sql, "SELECT 2"],
                "{driver}"
            );
        }
        for sql in [
            "IF a THEN SELECT 1; ELSE SELECT 2; END IF;",
            "FOR r IN (SELECT 1) DO SELECT 2; SELECT 3; END FOR;",
        ] {
            assert_eq!(split("bigquery", sql), [sql]);
        }
        assert_eq!(
            split("mysql", "DELIMITER //\nSELECT (1 // SELECT 2 //"),
            ["SELECT (1", "SELECT 2"]
        );
    }

    #[test]
    fn a_script_is_what_cannot_be_sent_as_is() {
        assert_eq!(
            script_statements("postgres", "/* a */ SELECT 1; -- b"),
            None
        );
        assert_eq!(script_statements("mysql", "SELECT 'unclosed"), None);
        assert_eq!(
            script_statements("sqlserver", "SELECT 1\nGO\n").as_deref(),
            Some(&["SELECT 1".to_string()][..])
        );
        assert_eq!(
            script_statements("mysql", "DELIMITER //\nCREATE PROCEDURE p() SELECT 1; //")
                .as_deref(),
            Some(&["CREATE PROCEDURE p() SELECT 1;".to_string()][..])
        );
    }
}
