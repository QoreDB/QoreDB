// SPDX-License-Identifier: Apache-2.0

use qore_core::types::Namespace;

use super::dialect::{is_default_method, is_generated_name};
use super::{
    ColumnDef, DdlDialect, DdlScript, ForeignKeyDef, IndexDef, TableDefinition, quote_text,
};

/// Creates the table with everything its definition says.
pub fn create_table(table: &TableDefinition, dialect: DdlDialect) -> DdlScript {
    let mut script = DdlScript::default();
    let name = dialect.qualify(&table.namespace, &table.table_name);
    let key = table.key_columns();
    let key_name = table
        .primary_key_name
        .as_deref()
        .filter(|name| is_chosen_key_name(name, table, dialect));
    let key_is_inline = key.len() == 1 && key_name.is_none();

    let mut lines = Vec::new();
    for column in &table.columns {
        lines.push(column_clause(
            column,
            table,
            dialect,
            key_is_inline && column.is_primary_key,
            &mut script,
        ));
        if column.comment_text().is_some()
            && !dialect.has_inline_comments()
            && !dialect.has_comment_statements()
        {
            script.warn("comments.columnUnsupported", &[("name", &column.name)]);
        }
    }
    if !key.is_empty() && !key_is_inline {
        lines.push(format!(
            "{}PRIMARY KEY{} ({})",
            constraint_prefix(key_name, dialect),
            key_storage(table, dialect),
            dialect.quote_list(&key)
        ));
    }

    let mut later = Vec::new();
    for index in &table.indexes {
        if is_unique_clause(index, dialect) {
            lines.push(unique_clause(index, dialect));
        } else if dialect.is_mysql() {
            // Before the foreign keys: one of them needs an index on its
            // columns, and creates it when there is none.
            lines.push(index_clause(index, dialect, &mut script));
        } else {
            later.push(index);
        }
    }
    for check in &table.checks {
        if dialect.has_checks() {
            lines.push(check_clause(
                check.name.as_deref(),
                &check.expression,
                dialect,
            ));
        } else {
            let name = check.name.as_deref().unwrap_or(&check.expression);
            script.warn("check.unsupported", &[("name", name)]);
        }
    }
    for key in &table.foreign_keys {
        if dialect.has_foreign_keys() {
            lines.push(foreign_key_clause(key, table, dialect));
        } else {
            script.warn("fk.unsupported", &[("name", &key.label())]);
        }
    }

    let mut statement = format!("CREATE TABLE {name} (\n  {}\n)", lines.join(",\n  "));
    let comment = table.comment.as_deref().filter(|text| !text.is_empty());
    if let Some(comment) = comment
        && dialect.has_inline_comments()
    {
        let equals = if dialect.is_mysql() { "=" } else { " " };
        statement.push_str(&format!(" COMMENT{equals}{}", quote_text(comment)));
    }
    statement.push(';');
    script.push(statement);

    if let Some(comment) = comment {
        if dialect.has_comment_statements() {
            script.push(comment_statement(table, None, None, comment, dialect));
        } else if !dialect.has_inline_comments() {
            script.warn("comments.tableUnsupported", &[]);
        }
    }
    if dialect.has_comment_statements() {
        for column in &table.columns {
            if let Some(comment) = column.comment_text() {
                script.push(comment_statement(
                    table,
                    Some(&column.name),
                    None,
                    comment,
                    dialect,
                ));
            }
        }
    }
    for index in later {
        create_index(index, &name, dialect, &mut script);
    }
    script
}

pub fn drop_table(namespace: &Namespace, table: &str, dialect: DdlDialect) -> String {
    format!("DROP TABLE {};", dialect.qualify(namespace, table))
}

/// A primary key takes the clustered index for itself, unless told that another
/// one has it.
fn key_storage(table: &TableDefinition, dialect: DdlDialect) -> &'static str {
    let has_clustered = table.indexes.iter().any(|index| {
        let method = index.method.as_deref().unwrap_or_default();
        method.to_ascii_lowercase().starts_with("clustered")
    });
    if has_clustered && dialect == DdlDialect::SqlServer {
        " NONCLUSTERED"
    } else {
        ""
    }
}

/// Whether the name of a primary key says more than the engine would.
fn is_chosen_key_name(name: &str, table: &TableDefinition, dialect: DdlDialect) -> bool {
    match dialect {
        DdlDialect::Postgres | DdlDialect::Cockroach => {
            name != format!("{}_pkey", table.table_name)
        }
        DdlDialect::SqlServer => !is_generated_name(name, dialect),
        _ => false,
    }
}

/// A column as it is written in `CREATE TABLE`, `ADD COLUMN` and, on MySQL,
/// `MODIFY COLUMN`.
pub(super) fn column_clause(
    column: &ColumnDef,
    table: &TableDefinition,
    dialect: DdlDialect,
    inline_key: bool,
    script: &mut DdlScript,
) -> String {
    let mut sql = dialect.quote(&column.name);
    if let Some(generated) = &column.generated
        && dialect == DdlDialect::SqlServer
    {
        sql.push_str(&format!(" AS ({})", generated.expression));
        if generated.stored {
            sql.push_str(" PERSISTED");
            if !column.nullable {
                sql.push_str(" NOT NULL");
            }
        }
        return sql;
    }
    let mut default = column.default_text();
    let mut word = |text: &str| {
        sql.push(' ');
        sql.push_str(text);
    };

    let serial = (dialect == DdlDialect::Postgres)
        .then(|| serial_type(column, &table.table_name))
        .flatten();
    if let Some(serial) = serial {
        word(serial);
        default = None;
    } else {
        word(&column.full_type());
    }
    if let Some(collation) = &column.collation {
        word(&format!("COLLATE {}", collation_name(collation, dialect)));
    }
    if let Some(generated) = &column.generated {
        word(&format!(
            "GENERATED ALWAYS AS ({}) {}",
            generated.expression,
            if generated.stored {
                "STORED"
            } else {
                "VIRTUAL"
            }
        ));
        default = None;
    }
    if let Some(identity) = &column.identity
        && dialect.is_postgres()
    {
        word(&format!("GENERATED {identity} AS IDENTITY"));
        default = None;
    }
    if column.is_auto_increment && dialect == DdlDialect::SqlServer {
        word(&format!(
            "IDENTITY({})",
            column.identity.as_deref().unwrap_or("1,1")
        ));
        default = None;
    }
    if !column.nullable {
        word("NOT NULL");
    } else if dialect.is_mysql() && column.data_type.to_ascii_lowercase().contains("timestamp") {
        // NOT NULL unless told otherwise, on the servers that keep the old rule.
        word("NULL");
    }
    if let Some(default) = default {
        if default.to_ascii_lowercase().contains("nextval(") {
            script.warn("sequence.referenced", &[("name", &column.name)]);
        }
        word(
            &match dialect == DdlDialect::Sqlite && !is_sqlite_literal(default) {
                true => format!("DEFAULT ({default})"),
                false => format!("DEFAULT {default}"),
            },
        );
    }
    if inline_key {
        word("PRIMARY KEY");
        if column.identity.as_deref() == Some("AUTOINCREMENT") && dialect == DdlDialect::Sqlite {
            word("AUTOINCREMENT");
        }
    }
    if column.is_unique && !column.is_primary_key {
        word("UNIQUE");
    }
    if column.is_auto_increment && dialect.is_mysql() {
        word("AUTO_INCREMENT");
    }
    if let Some(comment) = column.comment_text()
        && dialect.has_inline_comments()
    {
        word(&format!("COMMENT {}", quote_text(comment)));
    }
    sql
}

/// SQLite wants parentheses around anything else, and its catalog drops them.
fn is_sqlite_literal(default: &str) -> bool {
    let is_text = |text: &str| {
        text.len() > 1
            && text.starts_with('\'')
            && text.ends_with('\'')
            && !text[1..text.len() - 1].replace("''", "").contains('\'')
    };
    let is_name = [
        "NULL",
        "TRUE",
        "FALSE",
        "CURRENT_TIME",
        "CURRENT_DATE",
        "CURRENT_TIMESTAMP",
    ]
    .iter()
    .any(|name| default.eq_ignore_ascii_case(name));
    let hexadecimal = default.strip_prefix(['x', 'X', '+', '-']);
    is_name
        || is_text(default)
        || hexadecimal.is_some_and(is_text)
        || default.parse::<f64>().is_ok_and(f64::is_finite)
        || (default.starts_with('(') && default.ends_with(')'))
}

/// The pseudo-type of a column whose default is the sequence that PostgreSQL
/// made for it: written out, the default would name a sequence that does not
/// exist elsewhere.
fn serial_type(column: &ColumnDef, table: &str) -> Option<&'static str> {
    let sequence = column
        .default_text()?
        .strip_prefix("nextval('")?
        .strip_suffix("'::regclass)")?
        .replace('"', "");
    let own = format!("{table}_{}_seq", column.name);
    if sequence != own && !sequence.ends_with(&format!(".{own}")) {
        return None;
    }
    match column.data_type.as_str() {
        "smallint" => Some("smallserial"),
        "integer" => Some("serial"),
        "bigint" => Some("bigserial"),
        _ => None,
    }
}

/// The catalog of PostgreSQL gives the name as it is written, with its schema.
pub(super) fn collation_name(collation: &str, dialect: DdlDialect) -> String {
    let is_word = collation
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_');
    if dialect == DdlDialect::Postgres || is_word {
        collation.to_string()
    } else {
        dialect.quote(collation)
    }
}

fn constraint_prefix(name: Option<&str>, dialect: DdlDialect) -> String {
    name.filter(|name| !name.is_empty() && !is_generated_name(name, dialect))
        .map(|name| format!("CONSTRAINT {} ", dialect.quote(name)))
        .unwrap_or_default()
}

pub(super) fn foreign_key_clause(
    key: &ForeignKeyDef,
    table: &TableDefinition,
    dialect: DdlDialect,
) -> String {
    format!(
        "{}FOREIGN KEY ({}) {}",
        constraint_prefix(key.name.as_deref(), dialect),
        dialect.quote_list(&key.columns),
        references_clause(key, table, dialect)
    )
}

pub(super) fn references_clause(
    key: &ForeignKeyDef,
    table: &TableDefinition,
    dialect: DdlDialect,
) -> String {
    let namespace = Namespace {
        database: key
            .ref_database
            .clone()
            .unwrap_or_else(|| table.namespace.database.clone()),
        schema: key
            .ref_schema
            .clone()
            .or_else(|| table.namespace.schema.clone()),
    };
    let mut sql = format!("REFERENCES {}", dialect.qualify(&namespace, &key.ref_table));
    if !key.ref_columns.is_empty() {
        sql.push_str(&format!(" ({})", dialect.quote_list(&key.ref_columns)));
    }
    for (event, action) in [("DELETE", &key.on_delete), ("UPDATE", &key.on_update)] {
        // SQL Server has no RESTRICT, and its NO ACTION refuses all the same.
        let action = action
            .as_deref()
            .filter(|action| dialect != DdlDialect::SqlServer || *action != "RESTRICT");
        if let Some(action) = action.filter(|action| !action.is_empty()) {
            sql.push_str(&format!(" ON {event} {action}"));
        }
    }
    sql
}

pub(super) fn check_clause(name: Option<&str>, expression: &str, dialect: DdlDialect) -> String {
    format!("{}CHECK ({expression})", constraint_prefix(name, dialect))
}

/// PostgreSQL has constraints that the clause cannot say, made from an index.
pub(super) fn is_unique_clause(index: &IndexDef, dialect: DdlDialect) -> bool {
    index.is_constraint && (index.body.is_none() || dialect == DdlDialect::SqlServer)
}

pub(super) fn unique_clause(index: &IndexDef, dialect: DdlDialect) -> String {
    // Given back, a name the engine made up would become a chosen one.
    let is_made_up = dialect == DdlDialect::DuckDb || is_generated_name(&index.name, dialect);
    let name = (!is_made_up).then_some(index.name.as_str());
    let is_clustered = dialect == DdlDialect::SqlServer
        && (index.method.as_deref()).is_some_and(|method| method.eq_ignore_ascii_case("clustered"));
    let columns = match &index.body {
        Some(body) => body.clone(),
        None => format!("({})", dialect.quote_list(&index.columns)),
    };
    format!(
        "{}UNIQUE{} {columns}",
        constraint_prefix(name, dialect),
        if is_clustered { " CLUSTERED" } else { "" },
    )
}

struct IndexParts {
    /// `UNIQUE `, `FULLTEXT ` or nothing.
    kind: String,
    /// What follows the table.
    body: String,
}

fn index_parts(index: &IndexDef, dialect: DdlDialect, script: &mut DdlScript) -> IndexParts {
    let name = [("name", index.name.as_str())];
    let mut kind = String::new();
    if index.unique {
        if dialect.has_unique_indexes() {
            kind.push_str("UNIQUE ");
        } else {
            script.warn("indexes.uniqueDowngraded", &name);
        }
    }
    let mut method = index
        .method
        .as_deref()
        .filter(|method| !is_default_method(method));
    if let Some(special) = method.filter(|method| {
        dialect == DdlDialect::SqlServer && method.to_ascii_lowercase().contains("clustered")
    }) {
        kind.push_str(&format!("{} ", special.to_ascii_uppercase()));
        method = None;
    }
    if let Some(special) = method.filter(|method| {
        dialect.is_mysql()
            && ["fulltext", "spatial"].contains(&method.to_ascii_lowercase().as_str())
    }) {
        kind = format!("{} ", special.to_ascii_uppercase());
        method = None;
    }
    if let Some(body) = &index.body {
        return IndexParts {
            kind,
            body: body.clone(),
        };
    }

    let mut body = format!("({})", dialect.quote_list(&index.columns));
    if let Some(method) = method {
        if !dialect.has_index_methods() {
            script.warn(
                "indexes.methodIgnored",
                &[("name", &index.name), ("method", method)],
            );
        } else if dialect.is_postgres() {
            body = format!("USING {method} {body}");
        } else {
            body.push_str(&format!(" USING {method}"));
        }
    }
    if let Some(predicate) = index.predicate.as_deref().filter(|text| !text.is_empty()) {
        if dialect.has_partial_indexes() {
            body.push_str(&format!(" WHERE {predicate}"));
        } else {
            script.warn("indexes.partialUnsupported", &name);
        }
    }
    IndexParts { kind, body }
}

/// An index inside `CREATE TABLE`, on MySQL.
fn index_clause(index: &IndexDef, dialect: DdlDialect, script: &mut DdlScript) -> String {
    let IndexParts { kind, body } = index_parts(index, dialect, script);
    format!("{kind}KEY {} {body}", dialect.quote(&index.name))
}

/// Creates an index on a table that exists.
pub(super) fn create_index(
    index: &IndexDef,
    table: &str,
    dialect: DdlDialect,
    script: &mut DdlScript,
) {
    let IndexParts { kind, body } = index_parts(index, dialect, script);
    let name = dialect.quote(&index.name);
    let body = format!("{table} {body}");
    script.push(format!("CREATE {kind}INDEX {name} ON {};", body.trim_end()));
    if index.is_constraint && dialect == DdlDialect::Postgres {
        script.push(format!(
            "ALTER TABLE {table} ADD CONSTRAINT {name} UNIQUE USING INDEX {name};"
        ));
    }
}

/// Sets the comment of a table, or of one of its columns. SQL Server has to be
/// told whether there was one.
pub(super) fn comment_statement(
    table: &TableDefinition,
    column: Option<&str>,
    before: Option<&str>,
    comment: &str,
    dialect: DdlDialect,
) -> String {
    let name = dialect.qualify(&table.namespace, &table.table_name);
    if dialect == DdlDialect::SqlServer {
        let unicode = |text: &str| format!("N{}", quote_text(text));
        let (verb, value) = match (before.is_some_and(|text| !text.is_empty()), comment) {
            (_, "") => ("drop", String::new()),
            (true, _) => ("update", format!(", {}", unicode(comment))),
            (false, _) => ("add", format!(", {}", unicode(comment))),
        };
        let schema = table.namespace.schema.as_deref().unwrap_or("dbo");
        let column = column
            .map(|column| format!(", N'COLUMN', {}", unicode(column)))
            .unwrap_or_default();
        return format!(
            "EXEC sys.sp_{verb}extendedproperty N'MS_Description'{value}, \
             N'SCHEMA', {}, N'TABLE', {}{column};",
            unicode(schema),
            unicode(&table.table_name)
        );
    }
    let target = match column {
        Some(column) => format!("COLUMN {name}.{}", dialect.quote(column)),
        None => format!("TABLE {name}"),
    };
    let value = match comment {
        "" => "NULL".to_string(),
        comment => quote_text(comment),
    };
    format!("COMMENT ON {target} IS {value};")
}
