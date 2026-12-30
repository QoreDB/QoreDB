// SPDX-License-Identifier: Apache-2.0

use super::create::{
    check_clause, collation_name, column_clause, comment_statement, create_index,
    foreign_key_clause, is_unique_clause, references_clause, unique_clause,
};
use super::dialect::is_generated_name;
use super::{
    AlterOp, ColumnDef, ColumnDifferences, DdlDialect, DdlScript, TableDefinition, quote_text,
};

/// Writes the changes of [`super::diff_tables`]. `table` is the definition they
/// lead to.
pub fn alter_table(table: &TableDefinition, ops: &[AlterOp], dialect: DdlDialect) -> DdlScript {
    let mut script = DdlScript::default();
    if ops.is_empty() {
        return script;
    }
    if dialect == DdlDialect::ClickHouse {
        for op in ops {
            script.refuse(
                &label(op),
                "alter.driverUnsupported",
                &[("driver", "ClickHouse")],
            );
        }
        return script;
    }
    // The table takes its new name last.
    let renamed = ops.iter().find_map(|op| match op {
        AlterOp::RenameTable { from, .. } => Some(TableDefinition {
            table_name: from.clone(),
            ..table.clone()
        }),
        _ => None,
    });
    let table = renamed.as_ref().unwrap_or(table);
    let mut writer = Writer {
        name: dialect.qualify(&table.namespace, &table.table_name),
        table,
        dialect,
        ops,
        script: &mut script,
    };
    for op in ops {
        writer.write(op);
    }
    script
}

struct Writer<'a> {
    name: String,
    table: &'a TableDefinition,
    dialect: DdlDialect,
    ops: &'a [AlterOp],
    script: &'a mut DdlScript,
}

impl Writer<'_> {
    fn alter(&mut self, change: impl std::fmt::Display) {
        let statement = format!("ALTER TABLE {} {change};", self.name);
        self.script.push(statement);
    }

    fn refuse(&mut self, op: &AlterOp, code: &str, params: &[(&str, &str)]) {
        self.script.refuse(&label(op), code, params);
    }

    fn write(&mut self, op: &AlterOp) {
        let dialect = self.dialect;
        let dropped = match op {
            AlterOp::DropForeignKey { foreign_key } => foreign_key.name.as_deref(),
            AlterOp::DropCheck { check } => check.name.as_deref(),
            AlterOp::DropIndex { index } => Some(index.name.as_str()),
            AlterOp::DropPrimaryKey { name, .. } => name.as_deref(),
            _ => None,
        };
        if let Some(name) = dropped
            && dialect == DdlDialect::SqlServer
            && is_generated_name(name, dialect)
        {
            self.script
                .warn("constraint.generatedName", &[("name", name)]);
        }
        // SQLite rewrites a table to change a constraint, and DuckDB cannot.
        let has_fixed_constraints = matches!(dialect, DdlDialect::Sqlite | DdlDialect::DuckDb);
        let is_sqlite = dialect == DdlDialect::Sqlite;
        match op {
            AlterOp::RenameTable { to, .. } if dialect == DdlDialect::SqlServer => {
                let statement = format!(
                    "EXEC sp_rename {}, {};",
                    quote_text(&self.name),
                    quote_text(to)
                );
                self.script.push(statement);
            }
            AlterOp::RenameTable { to, .. } => {
                self.alter(format!("RENAME TO {}", dialect.quote(to)));
            }
            AlterOp::RenameColumn { from, to } if dialect == DdlDialect::SqlServer => {
                let path = format!("{}.{}", self.name, dialect.quote(from));
                let statement = format!(
                    "EXEC sp_rename {}, {}, 'COLUMN';",
                    quote_text(&path),
                    quote_text(to)
                );
                self.script.push(statement);
            }
            AlterOp::RenameColumn { from, to } => self.alter(format!(
                "RENAME COLUMN {} TO {}",
                dialect.quote(from),
                dialect.quote(to)
            )),
            AlterOp::DropColumn { column } => {
                if dialect == DdlDialect::SqlServer && column.default_text().is_some() {
                    self.drop_sqlserver_default(&column.name);
                }
                self.alter(format!("DROP COLUMN {}", dialect.quote(&column.name)));
            }
            AlterOp::AddColumn { column } => self.add_column(op, column),
            AlterOp::AlterColumn { before, after } => self.alter_column(op, before, after),
            AlterOp::SetTableComment { before, comment } => {
                if dialect.has_inline_comments() {
                    self.alter(format!("COMMENT={}", dialect.comment_literal(comment)));
                } else if dialect.has_comment_statements() {
                    let statement =
                        comment_statement(self.table, None, Some(before), comment, dialect);
                    self.script.push(statement);
                } else {
                    self.refuse_comment(op);
                }
            }
            AlterOp::AddForeignKey { foreign_key }
                if is_sqlite && self.is_on_added_column(&foreign_key.columns) => {}
            AlterOp::AddForeignKey { .. } | AlterOp::DropForeignKey { .. }
                if has_fixed_constraints =>
            {
                let code = match is_sqlite {
                    true => "sqlite.fkInPlaceUnsupported",
                    false => "duckdb.constraintInPlaceUnsupported",
                };
                self.refuse(op, code, &[]);
            }
            AlterOp::AddForeignKey { foreign_key } if !dialect.has_foreign_keys() => {
                self.refuse(op, "fk.unsupported", &[("name", &foreign_key.label())]);
            }
            AlterOp::AddForeignKey { foreign_key } => {
                let clause = foreign_key_clause(foreign_key, self.table, dialect);
                self.alter(format!("ADD {clause}"));
            }
            AlterOp::DropForeignKey { foreign_key } => match &foreign_key.name {
                Some(name) if dialect.is_mysql() => {
                    self.alter(format!("DROP FOREIGN KEY {}", dialect.quote(name)));
                }
                Some(name) => self.alter(format!("DROP CONSTRAINT {}", dialect.quote(name))),
                None => self.refuse(
                    op,
                    "constraint.nameUnknown",
                    &[("name", &foreign_key.label())],
                ),
            },
            AlterOp::AddCheck { .. } | AlterOp::DropCheck { .. } if has_fixed_constraints => {
                let code = match is_sqlite {
                    true => "sqlite.checkInPlaceUnsupported",
                    false => "duckdb.constraintInPlaceUnsupported",
                };
                self.refuse(op, code, &[]);
            }
            AlterOp::AddCheck { check } if !dialect.has_checks() => {
                let name = check.name.as_deref().unwrap_or(&check.expression);
                self.refuse(op, "check.unsupported", &[("name", name)]);
            }
            AlterOp::AddCheck { check } => {
                let clause = check_clause(check.name.as_deref(), &check.expression, dialect);
                self.alter(format!("ADD {clause}"));
            }
            AlterOp::DropCheck { check } => match &check.name {
                Some(name) if dialect == DdlDialect::MySql => {
                    self.alter(format!("DROP CHECK {}", dialect.quote(name)));
                }
                Some(name) => self.alter(format!("DROP CONSTRAINT {}", dialect.quote(name))),
                None => self.refuse(op, "constraint.nameUnknown", &[("name", &check.expression)]),
            },
            AlterOp::AddIndex { index } if index.is_constraint && has_fixed_constraints => {
                self.refuse(
                    op,
                    "constraint.uniqueInPlaceUnsupported",
                    &[("name", &index.name)],
                );
            }
            AlterOp::AddIndex { index } if is_unique_clause(index, dialect) => {
                let clause = unique_clause(index, dialect);
                self.alter(format!("ADD {clause}"));
            }
            AlterOp::AddIndex { index } => create_index(index, &self.name, dialect, self.script),
            AlterOp::DropIndex { index } if index.is_constraint && has_fixed_constraints => {
                self.refuse(
                    op,
                    "constraint.uniqueInPlaceUnsupported",
                    &[("name", &index.name)],
                );
            }
            AlterOp::DropIndex { index } => self.drop_index(&index.name, index.is_constraint),
            AlterOp::AddPrimaryKey { name, columns } => self.add_primary_key(op, name, columns),
            AlterOp::DropPrimaryKey { name, .. } => self.drop_primary_key(op, name.as_deref()),
        }
    }

    fn refuse_comment(&mut self, op: &AlterOp) {
        self.refuse(op, "sqlite.commentsUnsupported", &[]);
    }

    fn drop_index(&mut self, name: &str, is_constraint: bool) {
        let quoted = self.dialect.quote(name);
        let statement = match self.dialect {
            // CockroachDB has the constraint go with its index.
            DdlDialect::Cockroach => format!(
                "DROP INDEX {}@{quoted}{};",
                self.name,
                if is_constraint { " CASCADE" } else { "" }
            ),
            _ if is_constraint => {
                self.alter(format!("DROP CONSTRAINT {quoted}"));
                return;
            }
            // Its name is relative to the table.
            dialect if dialect.is_mysql() || dialect == DdlDialect::SqlServer => {
                format!("DROP INDEX {quoted} ON {};", self.name)
            }
            dialect => format!(
                "DROP INDEX {};",
                dialect.qualify(&self.table.namespace, name)
            ),
        };
        self.script.push(statement);
    }

    fn add_primary_key(&mut self, op: &AlterOp, name: &Option<String>, columns: &[String]) {
        let dialect = self.dialect;
        if dialect == DdlDialect::Sqlite || dialect == DdlDialect::SingleStore {
            self.refuse(op, "pk.alterUnsupported", &[("driver", dialect.label())]);
            return;
        }
        if dialect.is_mysql() && self.is_inline_key(columns) {
            return;
        }
        if self.replaces_key(op) {
            let columns = dialect.quote_list(columns);
            self.alter(format!("DROP PRIMARY KEY, ADD PRIMARY KEY ({columns})"));
            return;
        }
        let constraint = match dialect {
            // T-SQL wants a name here.
            DdlDialect::SqlServer => Some(
                name.clone()
                    .unwrap_or_else(|| format!("PK_{}", self.table.table_name)),
            ),
            DdlDialect::Postgres | DdlDialect::Cockroach => name
                .clone()
                .filter(|name| *name != format!("{}_pkey", self.table.table_name)),
            _ => None,
        };
        let constraint = constraint
            .map(|name| format!("CONSTRAINT {} ", dialect.quote(&name)))
            .unwrap_or_default();
        self.alter(format!(
            "ADD {constraint}PRIMARY KEY ({})",
            dialect.quote_list(columns)
        ));
    }

    fn drop_primary_key(&mut self, op: &AlterOp, name: Option<&str>) {
        let dialect = self.dialect;
        match name {
            _ if matches!(
                dialect,
                DdlDialect::Sqlite | DdlDialect::DuckDb | DdlDialect::SingleStore
            ) =>
            {
                self.refuse(op, "pk.alterUnsupported", &[("driver", dialect.label())]);
            }
            _ if self.replaces_key(op) => {}
            _ if dialect.is_mysql() => self.alter("DROP PRIMARY KEY"),
            Some(name) => self.alter(format!("DROP CONSTRAINT {}", dialect.quote(name))),
            None => self.refuse(
                op,
                "pk.dropRequiresName",
                &[("table", &self.table.table_name)],
            ),
        }
    }

    /// Whether `op` is one of the two halves of a key that MySQL replaces at
    /// once: the column it counts on is never without one.
    fn replaces_key(&self, op: &AlterOp) -> bool {
        self.dialect.is_mysql()
            && self.ops.windows(2).any(|pair| {
                matches!(
                    pair,
                    [
                        AlterOp::DropPrimaryKey { .. },
                        AlterOp::AddPrimaryKey { .. }
                    ]
                ) && pair.contains(op)
            })
    }

    /// Whether the key is on a column of its own that these changes add, and
    /// that the server only accepts with its key.
    fn is_inline_key(&self, key: &[String]) -> bool {
        let [key] = key else { return false };
        self.ops.iter().any(|op| {
            matches!(op, AlterOp::AddColumn { column }
                if column.is_auto_increment && column.name == *key)
        })
    }

    fn is_on_added_column(&self, columns: &[String]) -> bool {
        let [name] = columns else { return false };
        self.ops
            .iter()
            .any(|op| matches!(op, AlterOp::AddColumn { column } if column.name == *name))
    }

    fn add_column(&mut self, op: &AlterOp, column: &ColumnDef) {
        let dialect = self.dialect;
        if dialect == DdlDialect::DuckDb {
            self.add_duckdb_column(op, column);
            return;
        }
        let inline_key = dialect.is_mysql()
            && column.is_auto_increment
            && self.table.key_columns() == [column.name.as_str()];
        let mut clause = column_clause(column, self.table, dialect, inline_key, self.script);
        // The one moment when SQLite accepts a foreign key on a table it has.
        if dialect == DdlDialect::Sqlite {
            for other in self.ops {
                if let AlterOp::AddForeignKey { foreign_key } = other
                    && foreign_key.columns == [column.name.as_str()]
                {
                    clause.push(' ');
                    clause.push_str(&references_clause(foreign_key, self.table, dialect));
                }
            }
        }
        let verb = match dialect {
            DdlDialect::SqlServer => "ADD",
            _ => "ADD COLUMN",
        };
        self.alter(format!("{verb} {clause}"));
        self.comment_column(op, column);
    }

    /// DuckDB adds a column without its constraints, which come after.
    fn add_duckdb_column(&mut self, op: &AlterOp, column: &ColumnDef) {
        if column.generated.is_some() {
            self.refuse(
                op,
                "duckdb.generatedInPlaceUnsupported",
                &[("name", &column.name)],
            );
            return;
        }
        let bare = ColumnDef {
            nullable: true,
            is_unique: false,
            ..column.clone()
        };
        let clause = column_clause(&bare, self.table, self.dialect, false, self.script);
        self.alter(format!("ADD COLUMN {clause}"));
        if !column.nullable {
            let name = self.dialect.quote(&column.name);
            self.alter(format!("ALTER COLUMN {name} SET NOT NULL"));
        }
        self.comment_column(op, column);
    }

    fn comment_column(&mut self, op: &AlterOp, column: &ColumnDef) {
        let Some(comment) = column.comment_text() else {
            return;
        };
        if self.dialect.has_comment_statements() {
            let statement =
                comment_statement(self.table, Some(&column.name), None, comment, self.dialect);
            self.script.push(statement);
        } else if !self.dialect.has_inline_comments() {
            self.refuse_comment(op);
        }
    }

    fn alter_column(&mut self, op: &AlterOp, before: &ColumnDef, after: &ColumnDef) {
        let differences = ColumnDifferences::between(before, after, self.dialect);
        match self.dialect {
            DdlDialect::Sqlite => {
                self.refuse(
                    op,
                    "sqlite.alterColumnUnsupported",
                    &[("name", &after.name)],
                );
            }
            DdlDialect::SqlServer => self.alter_sqlserver_column(op, before, after, differences),
            dialect if dialect.is_mysql() => self.modify_mysql_column(after, differences),
            _ => self.alter_postgres_column(before, after, differences),
        }
    }

    /// `MODIFY COLUMN` replaces the whole column: every change goes at once, or
    /// the second would undo the first.
    fn modify_mysql_column(&mut self, after: &ColumnDef, differences: ColumnDifferences) {
        let only_default = ColumnDifferences {
            default_value: true,
            ..Default::default()
        };
        let name = self.dialect.quote(&after.name);
        if differences == only_default {
            match after.default_text() {
                None => {
                    self.alter(format!("ALTER COLUMN {name} DROP DEFAULT"));
                    return;
                }
                Some(default) if !default.to_ascii_uppercase().contains("CURRENT_TIMESTAMP") => {
                    self.alter(format!("ALTER COLUMN {name} SET DEFAULT {default}"));
                    return;
                }
                Some(_) => {}
            }
        }
        let clause = column_clause(after, self.table, self.dialect, false, self.script);
        self.alter(format!("MODIFY COLUMN {clause}"));
    }

    /// A default is a constraint, whose name is most often made up by the
    /// server: it has to be looked up, in the database where this runs.
    fn drop_sqlserver_default(&mut self, column: &str) {
        let alter = format!("ALTER TABLE {} DROP CONSTRAINT ", self.name);
        self.script.push(format!(
            "DECLARE @drop_default nvarchar(max) = (SELECT N{} + QUOTENAME(name) \
             FROM sys.default_constraints WHERE parent_object_id = OBJECT_ID(N{}) \
             AND COL_NAME(parent_object_id, parent_column_id) = N{}) EXEC (@drop_default);",
            quote_text(&alter),
            quote_text(&self.name),
            quote_text(column)
        ));
    }

    fn alter_sqlserver_column(
        &mut self,
        op: &AlterOp,
        before: &ColumnDef,
        after: &ColumnDef,
        differences: ColumnDifferences,
    ) {
        let name = self.dialect.quote(&after.name);
        let restates = differences.data_type || differences.nullable || differences.collation;
        // It would hold the column back.
        let changes_default = differences.default_value || differences.data_type;
        if changes_default && before.default_text().is_some() {
            self.drop_sqlserver_default(&after.name);
        }
        if restates {
            let mut clause = format!("{name} {}", after.full_type());
            if let Some(collation) = &after.collation {
                clause.push_str(&format!(" COLLATE {collation}"));
            }
            // Left out, it would become nullable.
            clause.push_str(if after.nullable { " NULL" } else { " NOT NULL" });
            self.alter(format!("ALTER COLUMN {clause}"));
        }
        if let Some(default) = after.default_text().filter(|_| changes_default) {
            self.alter(format!("ADD DEFAULT {default} FOR {name}"));
        }
        if differences.auto_increment || differences.identity {
            self.refuse(op, "column.identityUnsupported", &[("name", &after.name)]);
        }
        if differences.comment {
            let statement = comment_statement(
                self.table,
                Some(&after.name),
                before.comment_text(),
                after.comment_text().unwrap_or_default(),
                self.dialect,
            );
            self.script.push(statement);
        }
    }

    /// PostgreSQL, CockroachDB and DuckDB.
    fn alter_postgres_column(
        &mut self,
        before: &ColumnDef,
        after: &ColumnDef,
        differences: ColumnDifferences,
    ) {
        let dialect = self.dialect;
        let name = dialect.quote(&after.name);
        let column = format!("ALTER COLUMN {name}");
        let base = |column: &ColumnDef| {
            let full = column.full_type();
            full.split('(')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let changes_type = differences.data_type || differences.collation;
        let changes_base = base(before) != base(after);
        // The server does not convert a default along with its column.
        let sets_aside_default = changes_type
            && changes_base
            && before.default_text().is_some()
            && dialect.is_postgres();

        if differences.identity && before.identity.is_some() && after.identity.is_none() {
            self.alter(format!("{column} DROP IDENTITY"));
        }
        if sets_aside_default || (differences.default_value && after.default_text().is_none()) {
            self.alter(format!("{column} DROP DEFAULT"));
        }
        if changes_type {
            let data_type = after.full_type();
            let mut clause = format!("{column} TYPE {data_type}");
            if let Some(collation) = &after.collation {
                clause.push_str(&format!(" COLLATE {}", collation_name(collation, dialect)));
            } else if differences.collation && dialect.is_postgres() {
                clause.push_str(" COLLATE \"default\"");
            }
            if changes_base {
                clause.push_str(&format!(" USING {name}::{}", lossless_cast(&data_type)));
            }
            self.alter(clause);
        }
        if let Some(default) = after
            .default_text()
            .filter(|_| differences.default_value || sets_aside_default)
        {
            if default.to_ascii_lowercase().contains("nextval(") {
                self.script
                    .warn("sequence.referenced", &[("name", &after.name)]);
            }
            self.alter(format!("{column} SET DEFAULT {default}"));
        }
        if differences.nullable {
            let verb = if after.nullable { "DROP" } else { "SET" };
            self.alter(format!("{column} {verb} NOT NULL"));
        }
        if let Some(identity) = after.identity.as_deref().filter(|_| differences.identity) {
            if before.identity.is_some() {
                self.alter(format!("{column} SET GENERATED {identity}"));
            } else {
                self.alter(format!("{column} ADD GENERATED {identity} AS IDENTITY"));
                // It would count from 1, whatever the table holds.
                let statement = format!(
                    "SELECT setval(pg_get_serial_sequence({}, {}), \
                     COALESCE((SELECT MAX({name}) FROM {table}), 0) + 1, false);",
                    quote_text(&self.name),
                    quote_text(&after.name),
                    table = self.name
                );
                self.script.push(statement);
            }
        }
        if differences.comment {
            let comment = after.comment_text().unwrap_or_default();
            let previous = before.comment_text();
            let statement =
                comment_statement(self.table, Some(&after.name), previous, comment, dialect);
            self.script.push(statement);
        }
    }
}

/// Names the change in a list of those that could not be written.
fn label(op: &AlterOp) -> String {
    match op {
        AlterOp::DropForeignKey { foreign_key } | AlterOp::AddForeignKey { foreign_key } => {
            foreign_key.label()
        }
        AlterOp::DropCheck { check } | AlterOp::AddCheck { check } => {
            check.name.clone().unwrap_or(check.expression.clone())
        }
        AlterOp::DropIndex { index } | AlterOp::AddIndex { index } => index.name.clone(),
        AlterOp::DropPrimaryKey { columns, .. } | AlterOp::AddPrimaryKey { columns, .. } => {
            format!("PRIMARY KEY ({})", columns.join(", "))
        }
        AlterOp::DropColumn { column } | AlterOp::AddColumn { column } => column.name.clone(),
        AlterOp::AlterColumn { after, .. } => after.name.clone(),
        AlterOp::RenameColumn { to, .. } | AlterOp::RenameTable { to, .. } => to.clone(),
        AlterOp::SetTableComment { .. } => "COMMENT".to_string(),
    }
}

/// The type to convert a value to before it is assigned to `data_type`: a cast
/// to `varchar(5)` truncates in silence, where an assignment is refused.
fn lossless_cast(data_type: &str) -> String {
    let name = data_type.split('(').next().unwrap_or_default();
    let array = if data_type.ends_with("[]") { "[]" } else { "" };
    match name
        .trim_end_matches("[]")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "varchar" | "character varying" | "char" | "character" | "bpchar" => {
            format!("varchar{array}")
        }
        "bit" | "varbit" | "bit varying" => format!("varbit{array}"),
        _ => data_type.to_string(),
    }
}
