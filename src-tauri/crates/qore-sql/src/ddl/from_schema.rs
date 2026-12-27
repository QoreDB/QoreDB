// SPDX-License-Identifier: Apache-2.0

use qore_core::types::{Namespace, TableSchema};

use super::{ColumnDef, ForeignKeyDef, IndexDef, TableDefinition};

impl TableDefinition {
    pub fn from_schema(schema: &TableSchema, namespace: &Namespace, table_name: &str) -> Self {
        let columns = schema
            .columns
            .iter()
            .map(|column| ColumnDef {
                name: column.name.clone(),
                data_type: column.data_type.clone(),
                nullable: column.nullable,
                default_value: column.default_value.clone(),
                is_primary_key: column.is_primary_key,
                is_auto_increment: column.is_auto_increment,
                comment: column.comment.clone(),
                generated: column.generated.clone(),
                identity: column.identity.clone(),
                collation: column.collation.clone(),
                ..Default::default()
            })
            .collect();

        let mut foreign_keys: Vec<ForeignKeyDef> = Vec::new();
        for key in schema.foreign_keys.iter().filter(|key| !key.is_virtual) {
            if key.position > 0
                && let Some(composite) = foreign_keys.last_mut()
            {
                composite.columns.push(key.column.clone());
                composite.ref_columns.push(key.referenced_column.clone());
                continue;
            }
            foreign_keys.push(ForeignKeyDef {
                name: key.constraint_name.clone(),
                columns: vec![key.column.clone()],
                ref_database: key
                    .referenced_database
                    .clone()
                    .filter(|database| *database != namespace.database),
                ref_schema: key.referenced_schema.clone(),
                ref_table: key.referenced_table.clone(),
                // `REFERENCES t`: the key of the other table, whatever it is.
                ref_columns: Some(key.referenced_column.clone())
                    .filter(|column| !column.is_empty())
                    .into_iter()
                    .collect(),
                on_delete: key.on_delete.clone(),
                on_update: key.on_update.clone(),
            });
        }

        let indexes = schema
            .indexes
            .iter()
            // An exclusion constraint is in the gaps: no index can stand for it.
            .filter(|index| !index.is_primary && (index.is_unique || !index.is_constraint))
            .map(|index| IndexDef {
                name: index.name.clone(),
                columns: index.columns.clone(),
                unique: index.is_unique,
                method: index.index_type.clone(),
                predicate: index.predicate.clone(),
                body: index
                    .definition
                    .as_deref()
                    .and_then(index_body)
                    .map(str::to_string),
                is_constraint: index.is_constraint,
            })
            .collect();

        Self {
            namespace: namespace.clone(),
            table_name: table_name.to_string(),
            columns,
            foreign_keys,
            indexes,
            checks: schema.checks.clone(),
            comment: schema.comment.clone().filter(|comment| !comment.is_empty()),
            primary_key_name: schema
                .indexes
                .iter()
                .find(|index| index.is_primary)
                .map(|index| index.name.clone()),
            primary_key: schema.primary_key.clone().unwrap_or_default(),
            gaps: schema.gaps.clone().unwrap_or_default(),
        }
    }
}

/// What follows the name of the table in a `CREATE INDEX`, so that the index can
/// be created on the same table elsewhere.
fn index_body(statement: &str) -> Option<&str> {
    let mut words = Words(statement);
    while !words.next()?.eq_ignore_ascii_case("ON") {}
    let mut rest = words.0.trim_start();
    if rest
        .get(..5)
        .is_some_and(|word| word.eq_ignore_ascii_case("only "))
    {
        rest = &rest[5..];
    }
    let mut words = Words(rest);
    words.next()?;
    while let Some(after_dot) = words.0.trim_start().strip_prefix('.') {
        words.0 = after_dot;
        words.next()?;
    }
    Some(words.0.trim().trim_end_matches(';').trim_end())
}

/// Names and keywords, quoted ones whole.
struct Words<'a>(&'a str);

impl<'a> Iterator for Words<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let text = self.0.trim_start();
        let first = text.chars().next()?;
        let close = match first {
            '"' | '`' => Some(first),
            '[' => Some(']'),
            _ => None,
        };
        let end = match close {
            Some(close) => {
                let mut end = 1;
                loop {
                    end += text[end..].find(close)? + close.len_utf8();
                    if !text[end..].starts_with(close) {
                        break end;
                    }
                    end += close.len_utf8();
                }
            }
            None => text
                .find(|c: char| c.is_whitespace() || matches!(c, '(' | '.' | ';'))
                .unwrap_or(text.len())
                .max(first.len_utf8()),
        };
        let (word, rest) = text.split_at(end);
        self.0 = rest;
        Some(word)
    }
}

#[cfg(test)]
mod tests {
    use super::index_body;

    #[test]
    fn the_body_of_an_index_follows_its_table() {
        for (statement, body) in [
            (
                "CREATE INDEX i ON s.t USING btree (lower(b))",
                "USING btree (lower(b))",
            ),
            (
                "CREATE UNIQUE INDEX \"on x\" ON ONLY \"s \"\"x\".\"t.t\" USING gin (a) WHERE a > 1;",
                "USING gin (a) WHERE a > 1",
            ),
            ("CREATE INDEX i ON t(a DESC)", "(a DESC)"),
            ("CREATE INDEX `i` ON `d`.`t` (`a`(10))", "(`a`(10))"),
            (
                "CREATE INDEX i ON d.s.t USING btree (a ASC)",
                "USING btree (a ASC)",
            ),
        ] {
            assert_eq!(index_body(statement), Some(body));
        }
        assert_eq!(index_body("CREATE INDEX i"), None);
    }
}
