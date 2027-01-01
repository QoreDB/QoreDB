// SPDX-License-Identifier: BUSL-1.1

//! Agents write their own queries, so on a connection with masking a masked
//! column may only appear as a bare projection: the output keeps the column
//! name and gets masked. Aliases, expressions, filters, sorts, set operations
//! and whole-row serialisation would carry the value out under another name,
//! or let the agent probe it. What cannot be analysed is refused.

use std::collections::HashSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, ForClause, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, ObjectName,
    OrderByKind, Query, Select, SelectItem, SetExpr, Statement, TableAlias, TableFactor, Value,
    Visit, Visitor, WildcardAdditionalOptions,
};
use sqlparser::dialect::{
    ClickHouseDialect, Dialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect,
};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer, Word};

use qore_core::masking::ConnectionMasking;

/// Full-row/document editors must never write display placeholders back to storage.
pub fn check_row_update(
    masking: &ConnectionMasking,
    table: &str,
    primary_key: &qore_core::RowData,
    data: &qore_core::RowData,
) -> Result<(), String> {
    fn contains_masked(
        masking: &ConnectionMasking,
        table: &str,
        value: &serde_json::Value,
    ) -> bool {
        match value {
            serde_json::Value::Object(fields) => fields.iter().any(|(key, value)| {
                masking.mode_for(Some(table), key).is_some()
                    || key
                        .split('.')
                        .any(|part| masking.mode_for(Some(table), part).is_some())
                    || contains_masked(masking, table, value)
            }),
            serde_json::Value::Array(values) => values
                .iter()
                .any(|value| contains_masked(masking, table, value)),
            _ => false,
        }
    }

    for row in [primary_key, data] {
        let object = serde_json::Value::Object(
            row.columns
                .iter()
                .map(|(key, value)| (key.clone(), value.to_json()))
                .collect(),
        );
        if contains_masked(masking, table, &object) {
            return Err("MASKED_FIELD_UPDATE".to_string());
        }
    }
    Ok(())
}

/// PostgreSQL also reads `u.to_jsonb` as `to_jsonb(u)`.
const ROW_SERIALIZERS: &[&str] = &[
    "row_to_json",
    "to_json",
    "to_jsonb",
    "json_agg",
    "jsonb_agg",
    "array_agg",
    "hstore",
    "text",
    "varchar",
];

/// They run SQL, or pick columns, given as text.
const TEXT_RUNNERS: &[&str] = &[
    "columns",
    "connectby",
    "crosstab",
    "external_query",
    "json_execute_serialized_sql",
    "load_extension",
    "opendatasource",
    "openquery",
    "openrowset",
    "query",
    "query_table",
    "result_scan",
    "ts_rewrite",
    "ts_stat",
];

/// Smallest, largest or most frequent values of the table that they are given.
const TABLE_STATISTICS: &[&str] = &[
    "dm_db_stats_histogram",
    "pragma_storage_info",
    "stats_buckets",
    "stats_topn",
    "storage_info",
];

/// Samples of the values of other tables, kept for the query planner.
const STATISTICS: &[&str] = &[
    "column_statistics",
    "pg_statistic",
    "pg_statistic_ext_data",
    "pg_stats",
    "pg_stats_ext",
    "pg_stats_ext_exprs",
    "sqlite_stat3",
    "sqlite_stat4",
];

pub fn check_agent_query(
    driver_id: &str,
    query: &str,
    masking: &ConnectionMasking,
) -> Result<(), String> {
    let is_masked = |name: &str| masking.mode_for(None, name).is_some();

    if !is_sql_driver(driver_id) {
        // Quotes and escapes that the database reads could split the name.
        let read = without_escapes(query);
        let joined = read.replace(['"', '\'', '\\'], "");
        for text in [query, &read, &joined] {
            let masked = text
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .find(|word| !word.is_empty() && is_masked(word));
            if let Some(word) = masked {
                return Err(refusal(word));
            }
        }
        // These turn the names of the fields into values.
        let renames = ["$objectToArray", "$getField"]
            .into_iter()
            .find(|operator| !masking.is_empty() && joined.contains(operator));
        return match renames {
            Some(operator) => Err(format!("{ACTIVE}: `{operator}` is refused.")),
            None => Ok(()),
        };
    }

    let dialect = dialect_for(driver_id);
    let is_mysql = dialect.is::<MySqlDialect>();
    let tokens: Vec<Token> = Tokenizer::new(dialect.as_ref(), query)
        .tokenize()
        .map_err(|_| not_analysed())?
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    // An executable comment, or a name written with escapes, hides what runs.
    let is_hidden = is_mysql && (query.contains("/*!") || query.contains("/*M!"))
        || tokens.windows(3).any(|t| {
            is_kw(&t[0], "U")
                && matches!(t[1], Token::Ampersand)
                && word(&t[2]).is_some_and(|w| w.quote_style.is_some())
        });
    if is_hidden {
        return Err(not_analysed());
    }

    let mentions: Vec<&str> = tokens
        .iter()
        .filter_map(|token| match token {
            Token::Word(word) => Some(word.value.as_str()),
            // A name on a server in ANSI_QUOTES mode.
            Token::DoubleQuotedString(text) if is_mysql => Some(text.as_str()),
            _ => None,
        })
        .filter(|name| is_masked(name))
        .collect();

    let Ok(statements) = Parser::parse_sql(dialect.as_ref(), query) else {
        let is_catalog = tokens.first().is_some_and(|first| {
            ["SHOW", "DESCRIBE", "DESC", "PRAGMA"]
                .iter()
                .any(|keyword| is_kw(first, keyword))
        }) && !tokens.iter().any(|token| is_kw(token, "SELECT"));
        return match mentions.first() {
            Some(name) => Err(refusal(name)),
            None if is_catalog => Ok(()),
            None => Err(not_analysed()),
        };
    };

    if let Some(name) = tokens.iter().find_map(|token| {
        let name = word(token)?.value.to_lowercase();
        TABLE_STATISTICS.contains(&name.as_str()).then_some(name)
    }) {
        return Err(samples(&name));
    }
    // CockroachDB.
    if let [show, what, ..] = tokens.as_slice()
        && is_kw(show, "SHOW")
        && (is_kw(what, "HISTOGRAM") || is_kw(what, "STATISTICS"))
    {
        return Err(samples("SHOW"));
    }

    // Matched by name, so values under one name on both sides can be compared.
    if tokens
        .windows(2)
        .any(|t| is_kw(&t[0], "NATURAL") && word(&t[1]).is_some())
    {
        return Err(format!(
            "{ACTIVE}: NATURAL JOIN is refused, name the columns."
        ));
    }

    let mut relations = Relations::default();
    let mut guard = Guard {
        is_masked: &is_masked,
        is_postgres: dialect.is::<PostgreSqlDialect>(),
        relations: HashSet::new(),
        named: HashSet::new(),
        tested: HashSet::new(),
        bare: HashSet::new(),
        accounted: 0,
    };
    for statement in &statements {
        let _ = statement.visit(&mut relations);
    }
    guard.relations = relations.0;
    for statement in &statements {
        if let ControlFlow::Break(message) = statement.visit(&mut guard) {
            return Err(message);
        }
    }
    // Whatever the walk has not met: `USING (email)`, a column definition, …
    if mentions.len() > guard.accounted {
        return Err(refusal(mentions[0]));
    }
    Ok(())
}

/// Whether a result may hold values of a sensitive column under another name.
pub fn hides_sensitive_values(driver_id: &str, query: &str) -> bool {
    let detected = ConnectionMasking {
        rules: Vec::new(),
        mask_detected_columns: true,
    };
    check_agent_query(driver_id, query, &detected).is_err()
}

/// `text` with `\x65`, `\u0065` and `\u{65}` replaced by what they stand for.
fn without_escapes(text: &str) -> String {
    let mut read = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        read.push_str(&rest[..at]);
        let escape = &rest[at + 1..];
        let (digits, length) = match escape.as_bytes().first() {
            Some(b'x') => (escape.get(1..3), 3),
            Some(b'u') if escape[1..].starts_with('{') => match escape.find('}') {
                Some(end) => (escape.get(2..end), end + 1),
                None => (None, 0),
            },
            Some(b'u') => (escape.get(1..5), 5),
            _ => (None, 0),
        };
        let character = digits
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            .and_then(char::from_u32);
        match character {
            Some(character) => {
                read.push(character);
                rest = &escape[length..];
            }
            None => {
                read.push('\\');
                rest = escape;
                // The second of two is no escape of its own.
                if let Some(after) = rest.strip_prefix('\\') {
                    read.push('\\');
                    rest = after;
                }
            }
        }
    }
    read.push_str(rest);
    read
}

const ACTIVE: &str = "Column masking is active on this connection";

fn samples(source: &str) -> String {
    format!("{ACTIVE}: `{source}` holds samples of the values and is refused.")
}

fn not_analysed() -> String {
    format!("{ACTIVE} and the query could not be analysed; write it as a plain SELECT.")
}

fn dialect_for(driver_id: &str) -> Box<dyn Dialect> {
    match driver_id.to_ascii_lowercase().as_str() {
        "clickhouse" => Box::new(ClickHouseDialect {}),
        "sqlite" | "libsql" | "turso" | "d1" => Box::new(SQLiteDialect {}),
        other => qore_sql::safety::dialect_for_driver(other),
    }
}

/// The names under which a query can designate a whole row.
#[derive(Default)]
struct Relations(HashSet<String>);

impl Relations {
    fn add(&mut self, name: &Ident) {
        self.0.insert(name.value.to_lowercase());
    }
}

impl Visitor for Relations {
    type Break = ();

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        if !matches!(statement, Statement::Query(_) | Statement::Explain { .. }) {
            // `RETURNING new`, `excluded` in an upsert.
            self.0
                .extend(["old", "new", "excluded"].map(str::to_string));
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        for cte in query.with.iter().flat_map(|with| &with.cte_tables) {
            self.add(&cte.alias.name);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        if let Some(name) = relation.0.last().and_then(|part| part.as_ident()) {
            self.add(name);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
        if let Some(alias) = alias_of(factor) {
            self.add(&alias.name);
        }
        ControlFlow::Continue(())
    }
}

fn alias_of(factor: &TableFactor) -> Option<&TableAlias> {
    match factor {
        TableFactor::Table { alias, .. }
        | TableFactor::Derived { alias, .. }
        | TableFactor::TableFunction { alias, .. }
        | TableFactor::Function { alias, .. }
        | TableFactor::UNNEST { alias, .. }
        | TableFactor::JsonTable { alias, .. }
        | TableFactor::OpenJsonTable { alias, .. }
        | TableFactor::NestedJoin { alias, .. }
        | TableFactor::Pivot { alias, .. }
        | TableFactor::Unpivot { alias, .. }
        | TableFactor::MatchRecognize { alias, .. }
        | TableFactor::XmlTable { alias, .. }
        | TableFactor::SemanticView { alias, .. } => alias.as_ref(),
    }
}

/// Nodes are told apart by their address, which lasts as long as the tree.
struct Guard<'a> {
    is_masked: &'a dyn Fn(&str) -> bool,
    is_postgres: bool,
    relations: HashSet<String>,
    /// Queries whose columns keep their name up to the result.
    named: HashSet<*const Query>,
    /// Queries of an `EXISTS`, whose columns are not read.
    tested: HashSet<*const Query>,
    /// The masked columns that may be read.
    bare: HashSet<*const Expr>,
    /// How many of the masked names in the text were found harmless.
    accounted: usize,
}

impl Guard<'_> {
    fn is_relation(&self, name: &Ident) -> bool {
        self.relations.contains(&name.value.to_lowercase())
    }

    fn account<'i>(&mut self, names: impl IntoIterator<Item = &'i Ident>) {
        let is_masked = self.is_masked;
        self.accounted += names.into_iter().filter(|n| is_masked(&n.value)).count();
    }

    /// The masked column that `expr` names, and nothing more.
    fn masked_column<'e>(&self, expr: &'e Expr) -> Option<&'e Ident> {
        let column = match expr {
            Expr::Identifier(column) => column,
            Expr::CompoundIdentifier(path) => path.last()?,
            _ => return None,
        };
        (self.is_masked)(&column.value).then_some(column)
    }

    fn check_wildcard(&mut self, options: &WildcardAdditionalOptions) {
        use sqlparser::ast::{ExceptSelectItem, ExcludeSelectItem};
        match &options.opt_exclude {
            Some(ExcludeSelectItem::Single(name)) => self.account([name]),
            Some(ExcludeSelectItem::Multiple(names)) => self.account(names),
            None => {}
        }
        if let Some(ExceptSelectItem {
            first_element,
            additional_elements,
        }) = &options.opt_except
        {
            self.account([first_element]);
            self.account(additional_elements);
        }
    }

    fn check_select(&mut self, select: &Select, use_: Use) -> ControlFlow<String> {
        let use_ = match select.into.is_some() || select.value_table_mode.is_some() {
            true => Use::Value,
            false => use_,
        };
        let is_star = select.projection.is_empty()
            || select.projection.iter().any(|item| {
                matches!(
                    item,
                    SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
                )
            });
        if is_star && use_ == Use::Value {
            return ControlFlow::Break(format!(
                "{ACTIVE}: `*` is refused in a set operation, a subquery used as a value and a \
                 write. Name the columns."
            ));
        }
        for item in &select.projection {
            let (expr, alias) = match item {
                SelectItem::UnnamedExpr(expr) => (expr, None),
                SelectItem::ExprWithAlias { expr, alias } => (expr, Some(alias)),
                SelectItem::Wildcard(options) | SelectItem::QualifiedWildcard(_, options) => {
                    self.check_wildcard(options);
                    continue;
                }
            };
            let Some(column) = self.masked_column(expr) else {
                continue;
            };
            // `email AS email`: the alias repeats the column name.
            let keeps_name = alias.is_none_or(|a| a.value.eq_ignore_ascii_case(&column.value));
            if use_ == Use::Result && keeps_name {
                self.bare.insert(expr);
                self.account([column]);
                self.account(alias);
            }
        }
        ControlFlow::Continue(())
    }

    fn check_body(&mut self, body: &SetExpr, use_: Use) -> ControlFlow<String> {
        match body {
            SetExpr::Select(select) => self.check_select(select, use_),
            SetExpr::Query(query) => {
                match use_ {
                    Use::Result => self.named.insert(&**query),
                    Use::Test => self.tested.insert(&**query),
                    Use::Value => false,
                };
                ControlFlow::Continue(())
            }
            // Rows are matched by position, and compared.
            SetExpr::SetOperation { left, right, .. } => {
                self.check_body(left, Use::Value)?;
                self.check_body(right, Use::Value)
            }
            SetExpr::Table(_) if use_ == Use::Value => ControlFlow::Break(format!(
                "{ACTIVE}: `TABLE` is refused here. Name the columns."
            )),
            _ => ControlFlow::Continue(()),
        }
    }

    /// `ORDER BY 2` sorts by a masked column without naming it.
    fn check_order(&self, query: &Query) -> ControlFlow<String> {
        let (Some(order), SetExpr::Select(select)) = (&query.order_by, query.body.as_ref()) else {
            return ControlFlow::Continue(());
        };
        let hides = |item: &SelectItem| match item {
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                self.masked_column(expr).is_some()
            }
            _ => true,
        };
        let is_refused = match &order.kind {
            OrderByKind::All(_) => select.projection.iter().any(hides),
            OrderByKind::Expressions(sorts) => sorts.iter().any(|sort| {
                let Expr::Value(value) = &sort.expr else {
                    return false;
                };
                let Value::Number(position, _) = &value.value else {
                    return false;
                };
                // After a `*`, a position designates any column.
                let position = position.to_string().parse().unwrap_or(usize::MAX);
                select.projection.iter().take(position).any(|item| {
                    matches!(
                        item,
                        SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
                    )
                }) || position
                    .checked_sub(1)
                    .and_then(|index| select.projection.get(index))
                    .is_none_or(hides)
            }),
        };
        match is_refused {
            true => ControlFlow::Break(format!(
                "{ACTIVE}: a sort by position may use a masked column. Name the columns to sort by."
            )),
            false => ControlFlow::Continue(()),
        }
    }

    fn check_function(&self, name: &ObjectName) -> ControlFlow<String> {
        let Some(last) = name.0.last().and_then(|part| part.as_ident()) else {
            return ControlFlow::Break(not_analysed());
        };
        let last = last.value.to_lowercase();
        if TEXT_RUNNERS.contains(&last.as_str())
            || last.contains("_to_xml")
            || last.starts_with("dblink")
            || last.starts_with("crosstab")
        {
            return ControlFlow::Break(format!("{ACTIVE}: the function `{last}` is refused."));
        }
        ControlFlow::Continue(())
    }
}

/// What becomes of the columns of a query.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Result,
    Value,
    Test,
}

impl Visitor for Guard<'_> {
    type Break = String;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<String> {
        match statement {
            Statement::Query(query) => {
                self.named.insert(&**query);
                ControlFlow::Continue(())
            }
            Statement::Explain { .. }
            | Statement::ExplainTable { .. }
            | Statement::Pragma { .. }
            | Statement::ShowVariable { .. }
            | Statement::ShowVariables { .. }
            | Statement::ShowStatus { .. }
            | Statement::ShowCreate { .. }
            | Statement::ShowColumns { .. }
            | Statement::ShowTables { .. }
            | Statement::ShowDatabases { .. }
            | Statement::ShowSchemas { .. }
            | Statement::ShowViews { .. }
            | Statement::ShowFunctions { .. }
            | Statement::ShowCollation { .. }
            | Statement::Use(_)
            | Statement::Set(_)
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_)
            | Statement::Merge { .. }
            | Statement::CreateTable(_)
            | Statement::CreateView(_)
            | Statement::CreateIndex(_)
            | Statement::CreateSchema { .. }
            | Statement::CreateDatabase { .. }
            | Statement::AlterTable(_)
            | Statement::AlterIndex { .. }
            | Statement::Drop { .. }
            | Statement::Truncate(_)
            | Statement::Comment { .. }
            | Statement::Analyze(_)
            | Statement::Vacuum(_)
            | Statement::StartTransaction { .. }
            | Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Savepoint { .. }
            | Statement::ReleaseSavepoint { .. } => ControlFlow::Continue(()),
            // It may run SQL given as text, or keep it for later.
            _ => ControlFlow::Break(not_analysed()),
        }
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<String> {
        // The rows come back as one text, or under other names.
        if matches!(
            query.for_clause,
            Some(ForClause::Json { .. } | ForClause::Xml { .. })
        ) || query.format_clause.is_some()
            || !query.pipe_operators.is_empty()
        {
            return ControlFlow::Break(format!(
                "{ACTIVE}: FOR JSON, FOR XML, FORMAT and pipes are refused."
            ));
        }
        for cte in query.with.iter().flat_map(|with| &with.cte_tables) {
            if !cte.alias.columns.is_empty() {
                return ControlFlow::Break(alias_list());
            }
            self.account([&cte.alias.name]);
            self.named.insert(&*cte.query);
        }
        let address: *const Query = query;
        let use_ = if self.named.contains(&address) {
            Use::Result
        } else if self.tested.contains(&address) {
            Use::Test
        } else {
            Use::Value
        };
        self.check_order(query)?;
        self.check_body(&query.body, use_)
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<String> {
        let names: Vec<&Ident> = relation.0.iter().filter_map(|p| p.as_ident()).collect();
        if let Some(table) = names.last()
            && STATISTICS.contains(&table.value.to_lowercase().as_str())
        {
            return ControlFlow::Break(samples(&table.to_string()));
        }
        self.account(names);
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<String> {
        if let Some(alias) = alias_of(factor) {
            if !alias.columns.is_empty() {
                return ControlFlow::Break(alias_list());
            }
            self.account([&alias.name]);
        }
        match factor {
            TableFactor::Derived { subquery, .. } => {
                self.named.insert(&**subquery);
                ControlFlow::Continue(())
            }
            TableFactor::Table {
                name,
                args: Some(_),
                ..
            }
            | TableFactor::Function { name, .. } => self.check_function(name),
            TableFactor::Pivot { .. }
            | TableFactor::Unpivot { .. }
            | TableFactor::MatchRecognize { .. } => ControlFlow::Break(format!(
                "{ACTIVE}: PIVOT, UNPIVOT and MATCH_RECOGNIZE are refused."
            )),
            _ => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<String> {
        if let Some(column) = self.masked_column(expr)
            && !self.bare.contains(&(expr as *const Expr))
        {
            return ControlFlow::Break(refusal(&column.value));
        }
        match expr {
            Expr::Identifier(name) if self.is_relation(name) => {
                ControlFlow::Break(whole_row(&name.value))
            }
            Expr::CompoundIdentifier(path) => {
                let (Some(first), Some(last)) = (path.first(), path.last()) else {
                    return ControlFlow::Continue(());
                };
                let is_qualified = self.is_relation(first);
                let qualifiers = &path[..path.len() - 1];
                let is_row = match is_qualified {
                    true => {
                        self.is_postgres
                            && ROW_SERIALIZERS.contains(&last.value.to_lowercase().as_str())
                    }
                    false => self.is_relation(last),
                };
                if is_row {
                    return ControlFlow::Break(whole_row(&last.value));
                }
                // `email.id` reads the table named email, or a field of the column.
                if is_qualified {
                    self.account(qualifiers);
                } else if let Some(name) = qualifiers.iter().find(|q| (self.is_masked)(&q.value)) {
                    return ControlFlow::Break(refusal(&name.value));
                }
                ControlFlow::Continue(())
            }
            Expr::Wildcard(_) | Expr::QualifiedWildcard(..) => ControlFlow::Break(whole_row("*")),
            Expr::Exists { subquery, .. } => {
                self.tested.insert(&**subquery);
                ControlFlow::Continue(())
            }
            Expr::Function(function) => {
                self.check_function(&function.name)?;
                let is_count = function.name.to_string().eq_ignore_ascii_case("count");
                let FunctionArguments::List(list) = &function.args else {
                    return ControlFlow::Continue(());
                };
                let takes_row = list.args.iter().any(|arg| {
                    let (FunctionArg::Unnamed(value)
                    | FunctionArg::Named { arg: value, .. }
                    | FunctionArg::ExprNamed { arg: value, .. }) = arg;
                    !matches!(value, FunctionArgExpr::Expr(_))
                });
                match takes_row && !is_count {
                    true => ControlFlow::Break(whole_row("*")),
                    false => ControlFlow::Continue(()),
                }
            }
            _ => ControlFlow::Continue(()),
        }
    }
}

fn alias_list() -> String {
    format!(
        "{ACTIVE}: column alias lists on CTEs and table references are refused. Keep the original \
         column names."
    )
}

fn whole_row(name: &str) -> String {
    format!(
        "{ACTIVE}: reading the whole row `{name}` as a value is refused. Select its columns; if \
         `{name}` is a column, write its table before it."
    )
}

fn is_sql_driver(driver_id: &str) -> bool {
    !matches!(
        driver_id.to_ascii_lowercase().as_str(),
        "mongodb"
            | "documentdb"
            | "redis"
            | "valkey"
            | "dragonfly"
            | "keydb"
            | "garnet"
            | "elasticsearch"
            | "opensearch"
    )
}

fn refusal(column: &str) -> String {
    format!(
        "{ACTIVE}: `{column}` may only be selected as a plain \
         column (no alias, expression, filter, sort, join condition or set operation). Its values \
         come back masked."
    )
}

fn word(token: &Token) -> Option<&Word> {
    match token {
        Token::Word(word) => Some(word),
        _ => None,
    }
}

fn is_kw(token: &Token, keyword: &str) -> bool {
    word(token).is_some_and(|w| w.quote_style.is_none() && w.value.eq_ignore_ascii_case(keyword))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qore_core::masking::{MaskMode, MaskingRule};

    fn masking() -> ConnectionMasking {
        ConnectionMasking {
            rules: vec![MaskingRule {
                table: "users".to_string(),
                column: "email".to_string(),
                mode: MaskMode::Partial,
            }],
            mask_detected_columns: false,
        }
    }

    fn check(query: &str) -> Result<(), String> {
        check_agent_query("postgres", query, &masking())
    }

    #[test]
    fn bare_projections_and_unrelated_queries_pass() {
        for query in [
            "SELECT id, email FROM users",
            "SELECT u.email, u.id FROM public.users AS u WHERE u.id = 1",
            "SELECT DISTINCT email FROM users",
            "SELECT email AS email FROM users",
            "SELECT * FROM users ORDER BY id LIMIT 10",
            "SELECT count(*) FROM users",
            "SELECT e.email FROM (SELECT id, email FROM users) e",
            "SELECT 'email' AS label FROM users",
        ] {
            assert!(check(query).is_ok(), "{query}: {:?}", check(query));
        }
    }

    #[test]
    fn masked_columns_outside_a_bare_projection_are_refused() {
        for query in [
            "SELECT email AS contact FROM users",
            "SELECT lower(email) FROM users",
            "SELECT id FROM users WHERE email LIKE 'a%'",
            "SELECT id FROM users ORDER BY email",
            "SELECT id FROM users u JOIN leads l ON l.email = u.email",
            "SELECT name FROM customers UNION SELECT email FROM users",
            "SELECT e FROM (SELECT email AS e FROM users) x",
        ] {
            assert!(check(query).is_err(), "{query} should be refused");
        }
    }

    #[test]
    fn whole_row_serialisation_is_refused() {
        for query in [
            "SELECT row_to_json(u) FROM users u",
            "SELECT json_agg(u.*) FROM users u",
            "SELECT u FROM users u",
            "SELECT users FROM users",
        ] {
            assert!(check(query).is_err(), "{query} should be refused");
        }
    }

    #[test]
    fn a_value_cannot_leave_under_another_name() {
        for (driver, query) in [
            ("postgres", "SELECT u::text AS x FROM users u"),
            ("sqlserver", "SELECT id, email FROM users FOR JSON AUTO"),
            ("sqlserver", "SELECT * FROM users FOR XML PATH"),
            ("bigquery", "SELECT * FROM users |> RENAME email AS e"),
            ("postgres", "SELECT concat(u) FROM users u"),
            ("postgres", "SELECT format('%s', u) FROM users u"),
            ("postgres", "SELECT u.to_jsonb FROM users u"),
            ("postgres", "SELECT (u).email AS x FROM users u"),
            ("postgres", "SELECT x::text FROM (SELECT * FROM users) x"),
            ("postgres", "SELECT ROW(u.*)::text FROM users u"),
            (
                "postgres",
                "SELECT 1 AS a, 'x' AS b UNION ALL SELECT * FROM users",
            ),
            ("postgres", "SELECT 1 AS a, 'x' AS b UNION ALL TABLE users"),
            (
                "postgres",
                "SELECT * FROM users INTERSECT SELECT 1, 'a@b.c'",
            ),
            ("postgres", "SELECT (SELECT email FROM users LIMIT 1) AS x"),
            ("postgres", "SELECT ARRAY(SELECT email FROM users) AS x"),
            (
                "postgres",
                "SELECT (WITH c AS (SELECT * FROM users) SELECT * FROM c) AS x",
            ),
            (
                "postgres",
                "SELECT query_to_xml('select 1', true, false, '')",
            ),
            ("postgres", r#"SELECT U&"\0065mail" AS x FROM users"#),
            (
                "postgres",
                "SELECT most_common_vals FROM pg_catalog.pg_stats",
            ),
            ("duckdb", "SELECT stats FROM pragma_storage_info('users')"),
            ("duckdb", "PRAGMA storage_info('users')"),
            ("duckdb", "CALL pragma_storage_info('users')"),
            (
                "sqlserver",
                "SELECT range_high_key FROM sys.dm_db_stats_histogram(OBJECT_ID('users'), 2)",
            ),
            (
                "sqlserver",
                "DBCC SHOW_STATISTICS('users', 'ix') WITH HISTOGRAM",
            ),
            ("tidb", "SHOW STATS_TOPN"),
            ("cockroachdb", "SHOW HISTOGRAM 123"),
            ("postgres", "SELECT id, email FROM users ORDER BY 2"),
            ("postgres", "SELECT * FROM users ORDER BY 2"),
            (
                "postgres",
                "SELECT id FROM users JOIN (SELECT 'a' AS n) p USING (email)",
            ),
            ("postgres", "SELECT id FROM users NATURAL JOIN probes"),
            (
                "postgres",
                "INSERT INTO notes (body) SELECT email FROM users",
            ),
            ("postgres", "INSERT INTO notes SELECT * FROM users"),
            ("postgres", "CREATE TABLE c AS SELECT * FROM users"),
            ("postgres", "UPDATE users u SET id = 1 RETURNING u::text"),
            ("postgres", "UPDATE users SET id = 1 RETURNING new"),
            ("postgres", "PREPARE p AS SELECT 1"),
            ("mysql", "SELECT /*! email AS */ x FROM users"),
            ("mysql", "PREPARE p FROM 'select 1'"),
            ("mysql", r#"SELECT "email" AS x FROM users"#),
            ("duckdb", "SELECT COLUMNS('ema(.*)') AS x FROM users"),
            ("duckdb", "SELECT u::varchar FROM users u"),
            ("duckdb", "SELECT * RENAME (email AS x) FROM users"),
            ("duckdb", "SELECT email.domain FROM users"),
            ("duckdb", "SUMMARIZE users"),
            ("duckdb", "SELECT * FROM query('select 1')"),
            ("sqlserver", "EXEC('select 1')"),
            ("sqlserver", "SELECT * INTO copy FROM users"),
            ("clickhouse", "SELECT * APPLY(toString) FROM users"),
        ] {
            let checked = check_agent_query(driver, query, &masking());
            assert!(checked.is_err(), "{driver}: {query} should be refused");
        }
    }

    #[test]
    fn what_keeps_the_names_still_runs() {
        for (driver, query) in [
            (
                "postgres",
                "SELECT u.id, u.email FROM users u JOIN orders o ON o.owner = u.id",
            ),
            (
                "postgres",
                "WITH c AS (SELECT * FROM users) SELECT * FROM c ORDER BY id",
            ),
            (
                "postgres",
                "SELECT id FROM users u WHERE EXISTS (SELECT * FROM orders o WHERE o.owner = u.id)",
            ),
            (
                "postgres",
                "SELECT id FROM orders WHERE owner IN (SELECT id FROM users)",
            ),
            (
                "postgres",
                "SELECT id, count(*) AS n FROM orders GROUP BY 1 ORDER BY 2 DESC",
            ),
            ("postgres", "SELECT id FROM a UNION ALL SELECT id FROM b"),
            (
                "postgres",
                "SELECT date_trunc('day', at), sum(total) FROM orders GROUP BY 1",
            ),
            (
                "postgres",
                "UPDATE users SET name = 'x' WHERE id = 1 RETURNING *",
            ),
            (
                "postgres",
                "INSERT INTO orders (owner) SELECT id FROM users",
            ),
            ("postgres", "EXPLAIN SELECT email FROM users"),
            ("mysql", "SHOW TABLES"),
            ("mysql", "DESCRIBE users"),
            ("duckdb", "SELECT * EXCLUDE (email) FROM users"),
            ("duckdb", "FROM users"),
            ("sqlite", "PRAGMA table_info(users)"),
            (
                "sqlserver",
                "SELECT TOP 10 [id], [email] FROM [dbo].[users]",
            ),
            ("clickhouse", "SELECT id, email FROM users LIMIT 10"),
        ] {
            let checked = check_agent_query(driver, query, &masking());
            assert_eq!(checked, Ok(()), "{driver}: {query}");
        }
    }

    #[test]
    fn positional_column_aliases_cannot_bypass_masking() {
        for query in [
            "WITH c(leaked) AS (SELECT email FROM users) SELECT leaked FROM c",
            "WITH RECURSIVE c(leaked) AS (SELECT email FROM users) SELECT * FROM c",
            "WITH c(leaked) AS MATERIALIZED (SELECT email FROM users) SELECT * FROM c",
            "WITH c(leaked) AS NOT MATERIALIZED (SELECT email FROM users) SELECT * FROM c",
            "WITH a AS (SELECT 1), c(id, leaked) AS (SELECT * FROM users) SELECT * FROM c",
            "SELECT leaked FROM (SELECT email FROM users) AS c(leaked)",
            "SELECT * FROM (SELECT * FROM users) c(id, leaked)",
            "SELECT * FROM users AS u(id, leaked)",
            "SELECT * FROM users u(id, leaked)",
        ] {
            assert!(check(query).is_err(), "{query} should be refused");
        }
        assert!(check("WITH c AS (SELECT email FROM users) SELECT email FROM c").is_ok());
        assert!(check("SELECT count(*) AS total FROM users").is_ok());
        // A column of that name, and no cast outside PostgreSQL.
        assert!(check_agent_query("mysql", "SELECT c.text FROM comments c", &masking()).is_ok());
        assert!(check("SELECT count(*) AS materialized FROM users").is_ok());
    }

    #[test]
    fn document_stores_refuse_any_mention_of_a_masked_key() {
        let rules = masking();
        assert!(check_agent_query("mongodb", r#"db.users.find({})"#, &rules).is_ok());
        assert!(
            check_agent_query(
                "mongodb",
                r#"db.users.aggregate([{"$project": {"e": "$email"}}])"#,
                &rules
            )
            .is_err()
        );
        for (driver, query) in [
            ("redis", r#"HGET user:1 "\x65mail""#),
            ("redis", r#"HGET user:1 e"mail""#),
            ("redis", r#"HGET user:1 "\email""#),
            (
                "mongodb",
                r#"db.users.aggregate([{$project: {e: "$\u0065mail"}}])"#,
            ),
            (
                "mongodb",
                r#"db.users.aggregate([{$project: {e: '$\u{65}mail'}}])"#,
            ),
            (
                "mongodb",
                r#"db.users.aggregate([{$project: {e: {$objectToArray: "$$ROOT"}}}])"#,
            ),
        ] {
            assert!(
                check_agent_query(driver, query, &rules).is_err(),
                "{query} should be refused"
            );
        }
        for query in [r#"HGET user:1 "na\x6de""#, r#"SET k "a\\x65mail b é\u""#] {
            assert_eq!(check_agent_query("redis", query, &rules), Ok(()), "{query}");
        }
    }

    #[test]
    fn detection_checks_column_names_but_not_table_names() {
        let detected = ConnectionMasking {
            rules: Vec::new(),
            mask_detected_columns: true,
        };
        assert!(check_agent_query("postgres", "SELECT id FROM email_log", &detected).is_ok());
        assert!(
            check_agent_query(
                "postgres",
                "SELECT id FROM users WHERE phone = '1'",
                &detected
            )
            .is_err()
        );
    }

    #[test]
    fn updates_reject_masked_fields_and_keys_including_nested_documents() {
        use qore_core::{RowData, Value};
        let config = masking();
        let pk = RowData::new().with_column("id", Value::Int(1));
        for data in [
            RowData::new().with_column("email", Value::Text("••••••".into())),
            RowData::new().with_column("EMAIL", Value::Null),
            RowData::new().with_column("profile.email", Value::Text("changed".into())),
            RowData::new().with_column(
                "profile",
                Value::Json(serde_json::json!({"email": "••••••", "city": "Lyon"})),
            ),
            RowData::new().with_column(
                "contacts",
                Value::Json(serde_json::json!([{ "email": "••••••" }])),
            ),
        ] {
            assert!(check_row_update(&config, "public.users", &pk, &data).is_err());
            assert!(check_row_update(&config, "users", &data, &pk).is_err());
            assert!(check_row_update(&config, "other_table", &pk, &data).is_ok());
        }
        assert!(
            check_row_update(
                &config,
                "users",
                &pk,
                &RowData::new().with_column("city", Value::Text("Lyon".into()))
            )
            .is_ok()
        );
        let detected = ConnectionMasking {
            rules: vec![],
            mask_detected_columns: true,
        };
        assert!(
            check_row_update(
                &detected,
                "users",
                &pk,
                &RowData::new().with_column("password", Value::Null)
            )
            .is_err()
        );
    }
}
