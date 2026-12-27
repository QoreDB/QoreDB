// SPDX-License-Identifier: Apache-2.0

//! Reads back the parts of a `CREATE TABLE` that SQLite and DuckDB only keep as
//! text: checks, constraint names, computed columns, collations and options.
//!
//! It does not validate anything. The text comes from the engine's own catalog,
//! so what matters is to copy expressions verbatim and never to mistake quoted
//! text, a comment or a nested expression for a clause.

use qore_core::types::{CheckConstraint, GeneratedColumn};

#[derive(Debug, Default, PartialEq)]
pub(crate) struct CreateTable {
    pub columns: Vec<Column>,
    /// Of the columns and of the table, in the order they are written.
    pub checks: Vec<CheckConstraint>,
    pub foreign_keys: Vec<ForeignKeyClause>,
    pub uniques: Vec<UniqueClause>,
    /// What follows the closing parenthesis, such as `WITHOUT ROWID`.
    pub options: String,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Column {
    pub name: String,
    pub generated: Option<GeneratedColumn>,
    pub collation: Option<String>,
    pub autoincrement: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct ForeignKeyClause {
    pub name: Option<String>,
    pub deferrable: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct UniqueClause {
    pub name: Option<String>,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Word,
    /// A quoted identifier, or a string where SQLite accepts one as a name.
    Quoted(String),
    Open,
    Close,
    Comma,
    Other,
}

#[derive(Debug, Clone)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    start: usize,
    end: usize,
}

impl Token<'_> {
    fn is(&self, keyword: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(keyword)
    }

    fn name(&self) -> Option<String> {
        match &self.kind {
            Kind::Word => Some(self.text.to_string()),
            Kind::Quoted(name) => Some(name.clone()),
            _ => None,
        }
    }
}

/// `None` when the text is not a plain `CREATE TABLE name (...)`.
pub(crate) fn parse(sql: &str) -> Option<CreateTable> {
    let tokens = tokenize(sql)?;
    let open = tokens.iter().position(|token| token.kind == Kind::Open)?;
    let head = &tokens[..open];
    if !head.first()?.is("CREATE")
        || !head.iter().any(|token| token.is("TABLE"))
        || head.iter().any(|token| token.is("VIRTUAL"))
    {
        return None;
    }
    let close = matching(&tokens, open)?;

    let mut table = CreateTable {
        options: sql[tokens[close].end..]
            .trim()
            .trim_end_matches(';')
            .trim()
            .to_string(),
        ..Default::default()
    };
    let mut start = open + 1;
    let mut index = start;
    while index <= close {
        match tokens[index].kind {
            Kind::Open => index = matching(&tokens, index)?,
            Kind::Comma | Kind::Close => {
                read_item(sql, &tokens[start..index], &mut table);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    Some(table)
}

/// The condition of a `CREATE INDEX ... WHERE condition`.
pub(crate) fn index_predicate(sql: &str) -> Option<String> {
    let tokens = tokenize(sql)?;
    let mut index = 0;
    while index < tokens.len() {
        if tokens[index].kind == Kind::Open {
            index = matching(&tokens, index)?;
        } else if tokens[index].is("WHERE") {
            let text = sql[tokens[index].end..].trim().trim_end_matches(';');
            return Some(text.trim().to_string());
        }
        index += 1;
    }
    None
}

#[derive(Debug, PartialEq)]
pub(crate) enum IndexItem {
    Column(String),
    /// Anything else, as written: an expression, a sort order, a collation.
    Expression(String),
}

impl IndexItem {
    pub fn into_text(self) -> String {
        match self {
            Self::Column(text) | Self::Expression(text) => text,
        }
    }
}

/// The items of a `CREATE INDEX`.
pub(crate) fn index_items(sql: &str) -> Vec<IndexItem> {
    let items = || {
        let tokens = tokenize(sql)?;
        let open = tokens.iter().position(|token| token.kind == Kind::Open)?;
        let close = matching(&tokens, open)?;
        let mut items = Vec::new();
        let mut start = open + 1;
        let mut index = start;
        while index <= close {
            match tokens[index].kind {
                Kind::Open => index = matching(&tokens, index)?,
                Kind::Comma | Kind::Close => {
                    items.push(match &tokens[start..index] {
                        [token] if token.name().is_some() => {
                            IndexItem::Column(token.name().unwrap_or_default())
                        }
                        _ => IndexItem::Expression(
                            sql[tokens[start - 1].end..tokens[index].start]
                                .trim()
                                .to_string(),
                        ),
                    });
                    start = index + 1;
                }
                _ => {}
            }
            index += 1;
        }
        Some(items)
    };
    items().unwrap_or_default()
}

fn read_item(sql: &str, tokens: &[Token<'_>], table: &mut CreateTable) {
    let Some(first) = tokens.first() else { return };
    let is_constraint = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
        .iter()
        .any(|keyword| first.is(keyword));
    let mut column = (!is_constraint).then(|| Column {
        name: first.name().unwrap_or_default(),
        ..Default::default()
    });

    let mut name = None;
    let mut index = usize::from(!is_constraint);
    while index < tokens.len() {
        let token = &tokens[index];
        let next = tokens.get(index + 1);
        // The parenthesised group that directly follows, and its last token.
        let group = next
            .filter(|next| next.kind == Kind::Open)
            .and_then(|_| matching(tokens, index + 1))
            .map(|close| (&tokens[index + 2..close], close));
        let text = |group: &(&[Token<'_>], usize)| {
            sql[tokens[index + 1].end..tokens[group.1].start]
                .trim()
                .to_string()
        };

        if token.is("CONSTRAINT") {
            name = next.and_then(Token::name);
            index += 2;
            continue;
        } else if let (true, Some(group)) = (token.is("CHECK"), &group) {
            table.checks.push(CheckConstraint {
                name: name.take(),
                expression: text(group),
            });
        } else if let (true, Some(group), Some(column)) = (token.is("AS"), &group, column.as_mut())
        {
            column.generated = Some(GeneratedColumn {
                expression: text(group),
                stored: tokens.get(group.1 + 1).is_some_and(|t| t.is("STORED")),
            });
            name = None;
        } else if token.is("COLLATE") {
            if let Some(column) = column.as_mut() {
                column.collation = next.and_then(Token::name);
            }
        } else if token.is("AUTOINCREMENT") {
            if let Some(column) = column.as_mut() {
                column.autoincrement = true;
            }
        } else if token.is("UNIQUE") {
            let columns = match (&column, &group) {
                (Some(column), _) => vec![column.name.clone()],
                (None, Some((columns, _))) => names(columns),
                _ => Vec::new(),
            };
            table.uniques.push(UniqueClause {
                name: name.take(),
                columns,
            });
        } else if token.is("PRIMARY") || token.is("NOT") {
            // Their name is not reported anywhere else.
            name = None;
        } else if token.is("REFERENCES") {
            table.foreign_keys.push(ForeignKeyClause {
                name: name.take(),
                deferrable: false,
            });
        } else if token.is("DEFERRABLE")
            && !(index > 0 && tokens[index - 1].is("NOT"))
            && let Some(key) = table.foreign_keys.last_mut()
        {
            key.deferrable = true;
        }

        index = match group {
            Some((_, close)) => close + 1,
            None => index + 1,
        };
    }
    table.columns.extend(column);
}

/// The first name of each item of a column list, without its sort order.
fn names(tokens: &[Token<'_>]) -> Vec<String> {
    tokens
        .split(|token| token.kind == Kind::Comma)
        .filter_map(|item| item.first().and_then(Token::name))
        .collect()
}

fn matching(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.kind {
            Kind::Open => depth += 1,
            Kind::Close => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// `None` when a quote or a comment never closes.
fn tokenize(sql: &str) -> Option<Vec<Token<'_>>> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        let kind = match bytes[at] {
            byte if byte.is_ascii_whitespace() => {
                at += 1;
                continue;
            }
            b'-' if bytes.get(at + 1) == Some(&b'-') => {
                at += sql[at..].find('\n').unwrap_or(sql.len() - at);
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at += 4 + sql[at + 2..].find("*/")?;
                continue;
            }
            quote @ (b'"' | b'`' | b'\'' | b'[') => {
                let end = if quote == b'[' { b']' } else { quote };
                let mut name = Vec::new();
                at += 1;
                loop {
                    let byte = *bytes.get(at)?;
                    at += 1;
                    if byte == end {
                        if end == b']' || bytes.get(at) != Some(&end) {
                            break;
                        }
                        at += 1;
                    }
                    name.push(byte);
                }
                Kind::Quoted(String::from_utf8(name).ok()?)
            }
            byte if byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80 => {
                while bytes.get(at).is_some_and(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || *byte >= 0x80
                }) {
                    at += 1;
                }
                Kind::Word
            }
            byte => {
                at += 1;
                match byte {
                    b'(' => Kind::Open,
                    b')' => Kind::Close,
                    b',' => Kind::Comma,
                    _ => Kind::Other,
                }
            }
        };
        tokens.push(Token {
            kind,
            text: &sql[start..at],
            start,
            end: at,
        });
    }
    Some(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: Option<&str>, expression: &str) -> CheckConstraint {
        CheckConstraint {
            name: name.map(Into::into),
            expression: expression.into(),
        }
    }

    #[test]
    fn reads_what_only_the_text_says() {
        let table = parse(
            r#"CREATE TABLE "a, (b" ( -- a comment, with (a comma
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                [odd ]name] TEXT,
                price DECIMAL(10, 2) CONSTRAINT positive CHECK (price > 0 AND note <> ')') DEFAULT (1 + (2)),
                note TEXT COLLATE NOCASE NOT NULL UNIQUE /* , CHECK (no) */,
                total GENERATED ALWAYS AS (price * 2) STORED CHECK (total < 10),
                short TEXT AS (substr(note, 1, 3)),
                'str' INT REFERENCES p (x) DEFERRABLE INITIALLY DEFERRED,
                CONSTRAINT "the ""key""" FOREIGN KEY (a, b) REFERENCES p (a, b) ON DELETE CASCADE NOT DEFERRABLE,
                UNIQUE (price, note COLLATE BINARY DESC),
                CONSTRAINT pk UNIQUE (id), CHECK (price IN (1, 2))
            ) STRICT, WITHOUT ROWID;"#
                .replace("[odd ]name]", "[odd name]")
                .as_str(),
        )
        .unwrap();

        let names: Vec<_> = table.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            ["id", "odd name", "price", "note", "total", "short", "str"]
        );
        assert!(table.columns[0].autoincrement);
        assert_eq!(table.columns[3].collation.as_deref(), Some("NOCASE"));
        assert_eq!(
            table.columns[4].generated,
            Some(GeneratedColumn {
                expression: "price * 2".into(),
                stored: true
            })
        );
        assert_eq!(
            table.columns[5].generated,
            Some(GeneratedColumn {
                expression: "substr(note, 1, 3)".into(),
                stored: false
            })
        );
        assert_eq!(
            table.checks,
            [
                check(Some("positive"), "price > 0 AND note <> ')'"),
                check(None, "total < 10"),
                check(None, "price IN (1, 2)"),
            ]
        );
        assert_eq!(
            table.foreign_keys,
            [
                ForeignKeyClause {
                    name: None,
                    deferrable: true
                },
                ForeignKeyClause {
                    name: Some("the \"key\"".into()),
                    deferrable: false
                },
            ]
        );
        let uniques: Vec<_> = table
            .uniques
            .iter()
            .map(|unique| (unique.name.as_deref(), unique.columns.join("+")))
            .collect();
        assert_eq!(
            uniques,
            [
                (None, "note".to_string()),
                (None, "price+note".to_string()),
                (Some("pk"), "id".to_string()),
            ]
        );
        assert_eq!(table.options, "STRICT, WITHOUT ROWID");
    }

    #[test]
    fn refuses_what_is_not_a_plain_table() {
        for sql in [
            "CREATE VIRTUAL TABLE t USING fts5(a, b)",
            "CREATE TABLE t (a TEXT DEFAULT 'open",
            "CREATE TABLE t (a",
            "SELECT 1",
        ] {
            assert_eq!(parse(sql), None, "{sql}");
        }
    }

    #[test]
    fn tells_the_columns_of_an_index_from_its_expressions() {
        assert_eq!(
            index_items("CREATE INDEX i ON t(\"a, b\", (lower(z)), c DESC)"),
            [
                IndexItem::Column("a, b".into()),
                IndexItem::Expression("(lower(z))".into()),
                IndexItem::Expression("c DESC".into()),
            ]
        );
    }

    #[test]
    fn finds_the_condition_of_an_index() {
        for (sql, expected) in [
            ("CREATE INDEX i ON t(a) WHERE a > 1", Some("a > 1")),
            ("CREATE INDEX \"where\" ON t(a)", None),
            (
                "CREATE INDEX i ON t(a) where (a) IS NOT NULL;",
                Some("(a) IS NOT NULL"),
            ),
        ] {
            assert_eq!(index_predicate(sql).as_deref(), expected);
        }
    }
}
