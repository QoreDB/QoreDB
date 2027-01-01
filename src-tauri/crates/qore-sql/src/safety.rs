// SPDX-License-Identifier: Apache-2.0

//! SQL safety classification for read-only and production enforcement.

use lru::LruCache;
use sqlparser::{
    ast::{
        OutputClause, Query, Select, SetExpr, Statement, TransactionAccessMode, TransactionMode,
        UtilityOption,
    },
    dialect::{
        BigQueryDialect, Dialect, DuckDbDialect, GenericDialect, MsSqlDialect, MySqlDialect,
        PostgreSqlDialect, SnowflakeDialect,
    },
    keywords::Keyword,
    parser::Parser,
    tokenizer::{Token, Tokenizer},
};
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};

use crate::script_split::{ScriptStatement, split_script};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SqlOperationKind {
    Select,
    Insert,
    Update,
    Delete,
    Create,
    Alter,
    Drop,
    Truncate,
    Grant,
    Revoke,
    Execute,
    #[default]
    Other,
}

impl SqlOperationKind {
    fn priority(self) -> u8 {
        match self {
            Self::Drop => 10,
            Self::Truncate => 9,
            Self::Delete => 8,
            Self::Update => 7,
            Self::Alter => 6,
            Self::Insert => 5,
            Self::Create => 4,
            Self::Grant | Self::Revoke => 3,
            Self::Execute => 2,
            Self::Other => 1,
            Self::Select => 0,
        }
    }

    fn merge(self, other: Self) -> Self {
        if other.priority() > self.priority() {
            other
        } else {
            self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlSafetyAnalysis {
    pub is_mutation: bool,
    pub is_dangerous: bool,
    pub operation: SqlOperationKind,
}

impl SqlSafetyAnalysis {
    pub const READ: Self = Self {
        is_mutation: false,
        is_dangerous: false,
        operation: SqlOperationKind::Select,
    };

    /// Keeps the strictest of the two.
    pub fn merge(&mut self, other: Self) {
        self.is_mutation |= other.is_mutation;
        self.is_dangerous |= other.is_dangerous;
        self.operation = self.operation.merge(other.operation);
    }
}

type AnalyzeCache = Mutex<LruCache<(String, String), Result<SqlSafetyAnalysis, String>>>;
type ReturnsRowsCache = Mutex<LruCache<(String, String), Result<bool, String>>>;

/// Bounded cache of previously-analyzed (driver, trimmed SQL) pairs. sqlparser
/// is the dominant cost in `analyze_sql` (several ms for large queries) and
/// identical queries are re-run constantly during a session. 256 entries caps
/// memory at a few MB worst-case while covering typical editor/reuse patterns.
fn analyze_cache() -> &'static AnalyzeCache {
    static CACHE: OnceLock<AnalyzeCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(256).expect("non-zero capacity"),
        ))
    })
}

/// Cache for [`returns_rows`]. `query.rs` consults this on every streaming
/// command to decide whether to dispatch via the row-stream or the affected-
/// rows path; identical queries hit it repeatedly. Keyed identically to
/// `analyze_cache` so a query in the editor pays the parse cost only once
/// regardless of which entry-point the caller hits first.
fn returns_rows_cache() -> &'static ReturnsRowsCache {
    static CACHE: OnceLock<ReturnsRowsCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(256).expect("non-zero capacity"),
        ))
    })
}

pub fn analyze_sql(driver_id: &str, sql: &str) -> Result<SqlSafetyAnalysis, String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("Empty SQL".to_string());
    }

    let cache_key = (driver_id.to_string(), trimmed.to_string());
    if let Ok(mut cache) = analyze_cache().lock() {
        if let Some(cached) = cache.get(&cache_key) {
            return cached.clone();
        }
    }

    let result = analyze_sql_uncached(driver_id, trimmed);

    if let Ok(mut cache) = analyze_cache().lock() {
        cache.put(cache_key, result.clone());
    }

    result
}

fn analyze_sql_uncached(driver_id: &str, trimmed: &str) -> Result<SqlSafetyAnalysis, String> {
    let statements = split_script(driver_id, trimmed).map_err(|err| err.to_string())?;
    analyze_statements(driver_id, &statements)
}

/// The strictest of what the statements do, however the server reads them.
pub fn analyze_statements(
    driver_id: &str,
    statements: &[ScriptStatement<'_>],
) -> Result<SqlSafetyAnalysis, String> {
    let mut analysis = SqlSafetyAnalysis::READ;
    for statement in statements {
        for sql in statement.readings().map_err(|err| err.to_string())? {
            // sqlparser fails on much of ClickHouse's dialect (ENGINE clauses,
            // ARRAY JOIN, FINAL, SETTINGS, FORMAT, etc.): valid SQL would be
            // refused. A classifier by keyword is coarser but never does that.
            if driver_id.eq_ignore_ascii_case("clickhouse") {
                analysis.merge(analyze_clickhouse(&sql));
                continue;
            }
            let dialect = dialect_for_driver(driver_id);
            let parsed = Parser::parse_sql(&*dialect, &sql).map_err(|err| err.to_string())?;
            if is_tsql(driver_id) {
                if let Some(operation) = tsql_write_read_as_a_name(&sql, &parsed)? {
                    analysis.merge(SqlSafetyAnalysis {
                        is_mutation: true,
                        is_dangerous: true,
                        operation,
                    });
                }
            }
            for parsed in parsed {
                analysis.merge(SqlSafetyAnalysis {
                    is_mutation: is_mutation_statement(&parsed),
                    is_dangerous: is_dangerous_statement(&parsed),
                    operation: classify_statement_operation(&parsed),
                });
            }
        }
    }
    Ok(analysis)
}

fn is_tsql(driver_id: &str) -> bool {
    matches!(
        driver_id.to_ascii_lowercase().as_str(),
        "sqlserver" | "mssql" | "azuresql" | "synapse"
    )
}

/// T-SQL needs nothing between two statements: the server deletes the rows in
/// `SELECT 1 DELETE FROM t`, where the parser sees a column named `DELETE`. The
/// server never takes these words for a name.
fn tsql_write_read_as_a_name(
    sql: &str,
    parsed: &[Statement],
) -> Result<Option<SqlOperationKind>, String> {
    // The others have these words in their own syntax, or refuse the alias.
    let is_insert = match parsed {
        [Statement::Query(query)] if !query_is_mutation(query) => false,
        [Statement::Insert(_)] => true,
        _ => return Ok(None),
    };
    tsql_write_word(sql, is_insert)
}

/// The first unquoted word of a T-SQL text that can only be there to write.
fn tsql_write_word(sql: &str, is_insert: bool) -> Result<Option<SqlOperationKind>, String> {
    let tokens = Tokenizer::new(&MsSqlDialect {}, sql)
        .tokenize()
        .map_err(|err| err.to_string())?;
    let mut tokens = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .peekable();
    let mut previous = None;
    while let Some(token) = tokens.next() {
        let after_dot = previous == Some(&Token::Period);
        previous = Some(token);
        let Token::Word(word) = token else { continue };
        if word.quote_style.is_some() || after_dot {
            continue;
        }
        let operation = match word.value.to_ascii_uppercase().as_str() {
            "INSERT" if !is_insert => SqlOperationKind::Insert,
            "UPDATE" => SqlOperationKind::Update,
            "DELETE" => SqlOperationKind::Delete,
            "CREATE" => SqlOperationKind::Create,
            "ALTER" => SqlOperationKind::Alter,
            "DROP" => SqlOperationKind::Drop,
            "TRUNCATE" => SqlOperationKind::Truncate,
            "GRANT" | "DENY" => SqlOperationKind::Grant,
            "REVOKE" => SqlOperationKind::Revoke,
            "EXEC" | "EXECUTE" if !is_insert => SqlOperationKind::Execute,
            "BACKUP" | "RESTORE" | "KILL" | "SHUTDOWN" | "RECONFIGURE" | "CHECKPOINT" | "DBCC" => {
                SqlOperationKind::Other
            }
            // A join hint otherwise.
            "MERGE" if matches!(tokens.peek(), Some(Token::Word(next)) if next.keyword != Keyword::JOIN && next.keyword != Keyword::UNION) => {
                SqlOperationKind::Update
            }
            _ => continue,
        };
        return Ok(Some(operation));
    }
    Ok(None)
}

fn analyze_clickhouse(statement: &str) -> SqlSafetyAnalysis {
    use crate::clickhouse_safety::{ClickHouseQueryClass, classify};
    let statement = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    let class = classify(&statement);
    SqlSafetyAnalysis {
        // An unknown statement counts as a write, so that the read-only guard
        // still trips; `prod_require_confirmation` covers it in production.
        is_mutation: class != ClickHouseQueryClass::Read,
        is_dangerous: class == ClickHouseQueryClass::Dangerous,
        operation: classify_clickhouse_operation(&statement),
    }
}

fn classify_clickhouse_operation(stmt: &str) -> SqlOperationKind {
    let stripped = strip_leading_sql_noise(stmt);
    let first = stripped
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    match first.as_str() {
        "SELECT" | "WITH" | "SHOW" | "EXPLAIN" | "DESCRIBE" | "DESC" | "EXISTS" => {
            SqlOperationKind::Select
        }
        "INSERT" => SqlOperationKind::Insert,
        "UPDATE" => SqlOperationKind::Update,
        "DELETE" => SqlOperationKind::Delete,
        "CREATE" => SqlOperationKind::Create,
        "ALTER" | "OPTIMIZE" => SqlOperationKind::Alter,
        "DROP" => SqlOperationKind::Drop,
        "TRUNCATE" => SqlOperationKind::Truncate,
        "GRANT" => SqlOperationKind::Grant,
        "REVOKE" => SqlOperationKind::Revoke,
        _ => SqlOperationKind::Other,
    }
}

/// Whether running `sql` a second time may write a second time. T-SQL that only
/// declares variables before reading does not, and is no mutation to repeat.
pub fn writes_again(driver_id: &str, sql: &str) -> bool {
    analyze_sql(driver_id, sql).map_or(true, |found| {
        let is_declaration = is_tsql(driver_id)
            && found.operation == SqlOperationKind::Other
            && tsql_write_word(sql, false) == Ok(None);
        found.is_mutation && !is_declaration
    })
}

pub fn returns_rows(driver_id: &str, sql: &str) -> Result<bool, String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("Empty SQL".to_string());
    }

    let cache_key = (driver_id.to_string(), trimmed.to_string());
    if let Ok(mut cache) = returns_rows_cache().lock() {
        if let Some(cached) = cache.get(&cache_key) {
            return cached.clone();
        }
    }

    let result = returns_rows_uncached(driver_id, trimmed);

    if let Ok(mut cache) = returns_rows_cache().lock() {
        cache.put(cache_key, result.clone());
    }

    result
}

fn returns_rows_uncached(driver_id: &str, trimmed: &str) -> Result<bool, String> {
    let statements = split_script(driver_id, trimmed).map_err(|err| err.to_string())?;
    let last = statements.last().ok_or_else(|| "Empty SQL".to_string())?;
    let readings = last.readings().map_err(|err| err.to_string())?;
    let sql = readings
        .first()
        .ok_or_else(|| "Empty SQL".to_string())?
        .trim();

    if driver_id.eq_ignore_ascii_case("clickhouse") {
        use crate::clickhouse_safety::{ClickHouseQueryClass, classify};
        return Ok(matches!(classify(sql), ClickHouseQueryClass::Read));
    }

    // The parser rejects names in parentheses, as in `PRAGMA table_info(users)`.
    if driver_id.eq_ignore_ascii_case("sqlite")
        && sql
            .get(..6)
            .is_some_and(|keyword| keyword.eq_ignore_ascii_case("pragma"))
    {
        return Ok(true);
    }

    let dialect = dialect_for_driver(driver_id);
    let statements = Parser::parse_sql(&*dialect, sql).map_err(|err| err.to_string())?;

    let last = statements.last().ok_or_else(|| "Empty SQL".to_string())?;
    let is_duckdb_dialect =
        driver_id.eq_ignore_ascii_case("duckdb") || driver_id.eq_ignore_ascii_case("motherduck");
    Ok(statement_returns_rows(last)
        || (is_duckdb_dialect && matches!(last, Statement::Call(_) | Statement::Pragma { .. })))
}

/// The statements of a script, each one as it was written.
pub fn split_sql_statements(driver_id: &str, sql: &str) -> Result<Vec<String>, String> {
    let statements = split_script(driver_id, sql).map_err(|err| err.to_string())?;
    if statements.is_empty() {
        return Err("Empty SQL".to_string());
    }
    Ok(statements
        .iter()
        .map(|statement| statement.text.to_string())
        .collect())
}

/// What a statement does to the transaction of its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionControl {
    Begin,
    Commit,
    Rollback,
}

/// `None` for what leaves the transaction open, such as `ROLLBACK TO` and
/// `COMMIT AND CHAIN`, and for a `BEGIN` that opens a block.
pub fn transaction_control(driver_id: &str, sql: &str) -> Option<TransactionControl> {
    let statements = split_script(driver_id, sql).ok()?;
    let [statement] = statements.as_slice() else {
        return None;
    };
    let reading = statement.readings().ok()?.into_iter().next()?;
    let words: Vec<String> = reading
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .take(16)
        .map(str::to_ascii_uppercase)
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (first, mut rest) = words.split_first()?;
    let is_tsql = is_tsql(driver_id);
    let is_named = matches!(rest.first(), Some(&("TRANSACTION" | "TRAN" | "WORK")));
    if is_named {
        rest = &rest[1..];
    }
    match *first {
        "START" if is_named => Some(TransactionControl::Begin),
        "BEGIN" => {
            // `BEGIN TRANSACTION name` in T-SQL.
            let has_options = |word: &str| {
                matches!(
                    word,
                    "ISOLATION"
                        | "READ"
                        | "NOT"
                        | "DEFERRABLE"
                        | "DEFERRED"
                        | "IMMEDIATE"
                        | "EXCLUSIVE"
                        | "PRIORITY"
                        | "AS"
                )
            };
            let is_begin = if is_tsql {
                rest.is_empty() || (is_named && names_a_tsql_transaction(rest))
            } else {
                rest.is_empty() || has_options(rest[0])
            };
            is_begin.then_some(TransactionControl::Begin)
        }
        "COMMIT" | "END" => (rest.is_empty()
            || rest == ["AND", "NO", "CHAIN"]
            || (is_tsql && is_named && *first == "COMMIT" && names_a_tsql_transaction(rest)))
        .then_some(TransactionControl::Commit),
        "ROLLBACK" | "ABORT" => (rest.is_empty() || rest == ["AND", "NO", "CHAIN"])
            .then_some(TransactionControl::Rollback),
        _ => None,
    }
}

/// Whether `sql`, a script included, opens or ends a transaction, or cannot be
/// read well enough to tell.
pub fn touches_transaction(driver_id: &str, sql: &str) -> bool {
    let is_tsql = is_tsql(driver_id);
    let touches = |reading: String| {
        let reading = reading.to_ascii_uppercase();
        let mut words = reading
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|word| !word.is_empty());
        match words.next() {
            Some("BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK" | "ABORT") => true,
            Some("PREPARE") => words.next() == Some("TRANSACTION"),
            // Nothing has to separate the statements of a batch.
            Some(_) if is_tsql => {
                words.any(|word| matches!(word, "TRAN" | "TRANSACTION" | "COMMIT" | "ROLLBACK"))
            }
            _ => false,
        }
    };
    let Ok(statements) = split_script(driver_id, sql) else {
        return true;
    };
    statements.iter().any(|statement| {
        statement
            .readings()
            .map_or(true, |readings| readings.into_iter().any(touches))
    })
}

/// The words of `sql` that are neither quoted nor in a comment.
pub fn bare_words(driver_id: &str, sql: &str) -> Result<Vec<String>, String> {
    use sqlparser::tokenizer::{Token, Tokenizer};
    let dialect = dialect_for_driver(driver_id);
    let tokens = Tokenizer::new(dialect.as_ref(), sql)
        .tokenize()
        .map_err(|error| error.to_string())?;
    Ok(tokens
        .into_iter()
        .filter_map(|token| match token {
            Token::Word(word) if word.quote_style.is_none() => Some(word.value),
            _ => None,
        })
        .collect())
}

/// Whether the server ends the open transaction to run `sql`: MySQL does before
/// a change of schema or of rights.
pub fn commits_implicitly(driver_id: &str, sql: &str) -> bool {
    if !matches!(
        driver_id,
        "mysql" | "mariadb" | "planetscale" | "tidb" | "singlestore"
    ) {
        return false;
    }
    let commits = |reading: String| {
        let reading = reading.to_ascii_uppercase();
        let mut words = reading
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|word| !word.is_empty());
        match words.next() {
            Some("CREATE" | "DROP") => words.next() != Some("TEMPORARY"),
            Some(
                "ALTER" | "ANALYZE" | "CACHE" | "CHECK" | "FLUSH" | "GRANT" | "INSTALL" | "LOCK"
                | "OPTIMIZE" | "RENAME" | "REPAIR" | "RESET" | "REVOKE" | "TRUNCATE" | "UNINSTALL"
                | "UNLOCK",
            ) => true,
            Some("SET") => words.any(|word| matches!(word, "AUTOCOMMIT" | "PASSWORD")),
            _ => false,
        }
    };
    split_script(driver_id, sql).map_or(true, |statements| {
        statements.iter().any(|statement| {
            statement
                .readings()
                .map_or(true, |readings| readings.into_iter().any(commits))
        })
    })
}

/// The first of `statements` to end a transaction opened before them all.
///
/// T-SQL counts the transactions opened inside another one, and `ROLLBACK` ends
/// them all. The body of a routine is not run by what creates it.
pub fn ends_outer_transaction(driver_id: &str, statements: &[&str]) -> Option<usize> {
    if !is_tsql(driver_id) {
        return statements
            .iter()
            .position(|statement| touches_transaction(driver_id, statement));
    }
    let dialect = crate::migration_split::dialect_for(driver_id);
    let mut open = 0;
    let mut opened_at = 0;
    let ends = statements.iter().enumerate().position(|(at, statement)| {
        if crate::migration_split::is_procedural(statement, dialect) {
            return false;
        }
        // A column named `[commit]` or the text of a `PRINT` ends nothing.
        let Ok(words) = bare_words(driver_id, statement) else {
            return true;
        };
        let words: Vec<String> = words.iter().map(|w| w.to_ascii_uppercase()).collect();
        words.iter().enumerate().any(|(i, word)| {
            let next = words.get(i + 1).map(String::as_str);
            match word.as_str() {
                "ROLLBACK" => true,
                "BEGIN" if matches!(next, Some("TRAN" | "TRANSACTION")) => {
                    open += 1;
                    opened_at = at;
                    false
                }
                "COMMIT" if open == 0 => true,
                "COMMIT" => {
                    open -= 1;
                    false
                }
                _ => false,
            }
        })
    });
    // Left open, it would keep the transaction around it from being saved.
    ends.or((open > 0).then_some(opened_at))
}

/// What `PRAGMA foreign_keys = …` sets, for a statement that is one.
pub fn sqlite_foreign_keys_setting(sql: &str) -> Option<bool> {
    let text = strip_leading_sql_noise(sql).to_ascii_uppercase();
    let words: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect();
    let value = match words.as_slice() {
        ["PRAGMA", "FOREIGN_KEYS", value] | ["PRAGMA", "MAIN", "FOREIGN_KEYS", value] => *value,
        _ => return None,
    };
    Some(matches!(value, "ON" | "TRUE" | "YES" | "1"))
}

/// Whether the foreign keys of SQLite can make `sql` change other tables.
pub fn sqlite_may_cascade(sql: &str) -> bool {
    let text = strip_leading_sql_noise(sql).to_ascii_uppercase();
    let mut words = text.split(|c: char| !c.is_ascii_alphabetic());
    match words.next() {
        Some("CREATE" | "ALTER" | "PRAGMA" | "SELECT") => false,
        Some("INSERT") => words.find(|word| !word.is_empty()) == Some("OR"),
        _ => true,
    }
}

/// What follows `BEGIN TRAN` is its name and its options, unless it is the next
/// statement of the batch: nothing has to separate them.
fn names_a_tsql_transaction(rest: &[&str]) -> bool {
    const STATEMENTS: [&str; 6] = [
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "RETURN",
        "CHECKPOINT",
        "SHUTDOWN",
    ];
    match rest {
        [] => true,
        ["WITH", option, ..] | [_, "WITH", option, ..] => {
            *option == "MARK" || option.starts_with('(')
        }
        [name] => !STATEMENTS.contains(name),
        _ => false,
    }
}

pub fn is_select_prefix(sql: &str) -> bool {
    let trimmed = sql.trim_start().to_ascii_uppercase();
    trimmed.starts_with("SELECT")
        || trimmed.starts_with("WITH")
        || trimmed.starts_with("SHOW")
        || trimmed.starts_with("EXPLAIN")
        || trimmed.starts_with("DESCRIBE")
}

/// Wire-compatible drivers must resolve to their family's parser, not to
/// `GenericDialect`: this dialect decides how the statement is tokenized before
/// `analyze_sql` classifies it as a mutation, so a driver that falls through to
/// the generic parser is classified on a best-effort tokenization.
pub fn dialect_for_driver(driver_id: &str) -> Box<dyn Dialect> {
    match driver_id.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" | "cockroachdb" | "cockroach" | "supabase" | "neon"
        | "timescaledb" | "yugabytedb" => Box::new(PostgreSqlDialect {}),
        "mysql" | "mariadb" | "planetscale" | "tidb" | "starrocks" | "doris" | "singlestore" => {
            Box::new(MySqlDialect {})
        }
        "duckdb" | "motherduck" => Box::new(DuckDbDialect {}),
        "sqlserver" | "mssql" | "azuresql" | "synapse" => Box::new(MsSqlDialect {}),
        "snowflake" => Box::new(SnowflakeDialect {}),
        "bigquery" => Box::new(BigQueryDialect {}),
        _ => Box::new(GenericDialect {}),
    }
}

fn is_mutation_statement(statement: &Statement) -> bool {
    match statement {
        Statement::Query(query) => query_is_mutation(query),
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } => {
            runs_what_it_explains(*analyze, options.as_deref()) && is_mutation_statement(statement)
        }
        Statement::StartTransaction { modes, .. } => {
            modes.contains(&TransactionMode::AccessMode(
                TransactionAccessMode::ReadWrite,
            )) || inner_statements(statement)
                .into_iter()
                .any(is_mutation_statement)
        }
        Statement::Set(_) => set_changes_more_than_the_session(statement),
        Statement::ExplainTable { .. }
        | Statement::ShowFunctions { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowSchemas { .. }
        | Statement::ShowCharset(_)
        | Statement::ShowObjects(_)
        | Statement::ShowTables { .. }
        | Statement::ShowViews { .. }
        | Statement::ShowCollation { .. }
        | Statement::Use(_)
        | Statement::Commit { .. }
        | Statement::Rollback { .. }
        | Statement::Savepoint { .. }
        | Statement::ReleaseSavepoint { .. } => false,
        _ => true,
    }
}

/// `EXPLAIN ANALYZE`, also written `EXPLAIN (ANALYZE, BUFFERS)`.
fn runs_what_it_explains(analyze: bool, options: Option<&[UtilityOption]>) -> bool {
    analyze
        || options.unwrap_or_default().iter().any(|option| {
            let is_off = option.arg.as_ref().is_some_and(|value| {
                let value = value.to_string().to_ascii_lowercase();
                matches!(value.trim_matches('\''), "false" | "off" | "0")
            });
            option.name.value.eq_ignore_ascii_case("analyze") && !is_off
        })
}

/// `SET GLOBAL` reaches every client, and a read-only session must stay so.
fn set_changes_more_than_the_session(statement: &Statement) -> bool {
    let sql = statement.to_string().to_ascii_uppercase();
    // Each assignment has its own: `SET @a = 1, GLOBAL b = 2`.
    let has_wide_scope = sql
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|word| matches!(word, "GLOBAL" | "PERSIST" | "PERSIST_ONLY"));
    has_wide_scope
        || sql.split_whitespace().nth(1) == Some("PASSWORD")
        || ["@@GLOBAL.", "@@PERSIST", "READ_ONLY", "READ WRITE"]
            .iter()
            .any(|text| sql.contains(text))
}

fn statement_returns_rows(statement: &Statement) -> bool {
    match statement {
        Statement::Insert(insert) => insert
            .returning
            .as_ref()
            .is_some_and(|items| !items.is_empty()),
        Statement::Update(update) => update
            .returning
            .as_ref()
            .is_some_and(|items| !items.is_empty()),
        Statement::Delete(delete) => delete
            .returning
            .as_ref()
            .is_some_and(|items| !items.is_empty()),
        // What follows a `WITH` may write.
        Statement::Query(query) => match query.body.as_ref() {
            SetExpr::Insert(write)
            | SetExpr::Update(write)
            | SetExpr::Delete(write)
            | SetExpr::Merge(write) => statement_returns_rows(write),
            _ => true,
        },
        Statement::Merge { output, .. } => output.as_ref().is_some_and(|output| {
            !matches!(
                output,
                OutputClause::Output {
                    into_table: Some(_),
                    ..
                }
            )
        }),
        Statement::Explain { .. }
        | Statement::ExplainTable { .. }
        | Statement::ShowFunctions { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowSchemas { .. }
        | Statement::ShowCharset(_)
        | Statement::ShowObjects(_)
        | Statement::ShowTables { .. }
        | Statement::ShowViews { .. }
        | Statement::ShowCollation { .. } => true,
        _ => false,
    }
}

/// The statements a block runs, some of them under a condition.
fn inner_statements(statement: &Statement) -> Vec<&Statement> {
    match statement {
        Statement::If(statement) => std::iter::once(&statement.if_block)
            .chain(&statement.elseif_blocks)
            .chain(&statement.else_block)
            .flat_map(|block| block.statements())
            .collect(),
        Statement::While(statement) => statement.while_block.statements().iter().collect(),
        Statement::Case(statement) => statement
            .when_blocks
            .iter()
            .chain(&statement.else_block)
            .flat_map(|block| block.statements())
            .collect(),
        Statement::StartTransaction {
            statements,
            exception,
            ..
        } => statements
            .iter()
            .chain(exception.iter().flatten().flat_map(|when| &when.statements))
            .collect(),
        _ => Vec::new(),
    }
}

fn is_dangerous_statement(statement: &Statement) -> bool {
    match statement {
        Statement::Query(query) => query_is_dangerous(query),
        Statement::Drop { .. }
        | Statement::DropFunction(_)
        | Statement::DropDomain(_)
        | Statement::DropProcedure { .. }
        | Statement::Truncate(_)
        | Statement::AlterTable(_)
        | Statement::AlterSchema(_)
        | Statement::AlterIndex { .. }
        | Statement::AlterView { .. }
        | Statement::AlterType(_)
        | Statement::AlterRole { .. }
        | Statement::AlterPolicy { .. }
        | Statement::AlterConnector { .. }
        | Statement::AlterSession { .. }
        | Statement::AlterUser(_) => true,
        Statement::Update(update) => update.selection.is_none(),
        Statement::Delete(delete) => delete.selection.is_none(),
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } => {
            runs_what_it_explains(*analyze, options.as_deref()) && is_dangerous_statement(statement)
        }
        _ => inner_statements(statement)
            .into_iter()
            .any(is_dangerous_statement),
    }
}

fn query_is_dangerous(query: &Query) -> bool {
    if let Some(with) = &query.with {
        if with
            .cte_tables
            .iter()
            .any(|cte| query_is_dangerous(&cte.query))
        {
            return true;
        }
    }
    set_expr_is_dangerous(&query.body)
}

fn set_expr_is_dangerous(expr: &SetExpr) -> bool {
    match expr {
        SetExpr::Query(query) => query_is_dangerous(query),
        SetExpr::SetOperation { left, right, .. } => {
            set_expr_is_dangerous(left) || set_expr_is_dangerous(right)
        }
        SetExpr::Update(stmt)
        | SetExpr::Delete(stmt)
        | SetExpr::Insert(stmt)
        | SetExpr::Merge(stmt) => is_dangerous_statement(stmt),
        SetExpr::Select(_) | SetExpr::Values(_) | SetExpr::Table(_) => false,
    }
}

fn classify_statement_operation(statement: &Statement) -> SqlOperationKind {
    match statement {
        Statement::Query(query) => classify_query_operation(query),
        Statement::Insert(_) => SqlOperationKind::Insert,
        Statement::Update(_) => SqlOperationKind::Update,
        Statement::Delete(_) => SqlOperationKind::Delete,
        Statement::Truncate(_) => SqlOperationKind::Truncate,
        Statement::Drop { .. }
        | Statement::DropFunction(_)
        | Statement::DropDomain(_)
        | Statement::DropProcedure { .. }
        | Statement::DropExtension { .. }
        | Statement::DropSecret { .. }
        | Statement::DropPolicy { .. }
        | Statement::DropConnector { .. }
        | Statement::DropTrigger { .. } => SqlOperationKind::Drop,
        Statement::AlterTable(_)
        | Statement::AlterSchema(_)
        | Statement::AlterIndex { .. }
        | Statement::AlterView { .. }
        | Statement::AlterType(_)
        | Statement::AlterRole { .. }
        | Statement::AlterPolicy { .. }
        | Statement::AlterConnector { .. }
        | Statement::AlterSession { .. }
        | Statement::AlterUser(_) => SqlOperationKind::Alter,
        Statement::CreateTable(_)
        | Statement::CreateView { .. }
        | Statement::CreateIndex(_)
        | Statement::CreateSchema { .. }
        | Statement::CreateDatabase { .. }
        | Statement::CreateFunction(_)
        | Statement::CreateProcedure { .. }
        | Statement::CreateTrigger { .. }
        | Statement::CreateType { .. }
        | Statement::CreateSequence { .. }
        | Statement::CreateRole { .. }
        | Statement::CreateDomain(_)
        | Statement::CreateExtension { .. }
        | Statement::CreateMacro { .. }
        | Statement::CreatePolicy { .. }
        | Statement::CreateSecret { .. }
        | Statement::CreateServer(_)
        | Statement::CreateStage { .. }
        | Statement::CreateUser(_)
        | Statement::CreateVirtualTable { .. }
        | Statement::CreateConnector(_) => SqlOperationKind::Create,
        Statement::Grant { .. } => SqlOperationKind::Grant,
        Statement::Revoke { .. } => SqlOperationKind::Revoke,
        Statement::Execute { .. } | Statement::Call(_) => SqlOperationKind::Execute,
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } => {
            if runs_what_it_explains(*analyze, options.as_deref()) {
                classify_statement_operation(statement)
            } else {
                SqlOperationKind::Select
            }
        }
        Statement::ExplainTable { .. }
        | Statement::ShowFunctions { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowSchemas { .. }
        | Statement::ShowCharset(_)
        | Statement::ShowObjects(_)
        | Statement::ShowTables { .. }
        | Statement::ShowViews { .. }
        | Statement::ShowCollation { .. } => SqlOperationKind::Select,
        _ => inner_statements(statement)
            .into_iter()
            .map(classify_statement_operation)
            .fold(SqlOperationKind::Other, SqlOperationKind::merge),
    }
}

fn classify_query_operation(query: &Query) -> SqlOperationKind {
    let mut op = classify_set_expr_operation(&query.body);
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            op = op.merge(classify_query_operation(&cte.query));
        }
    }
    op
}

fn classify_set_expr_operation(expr: &SetExpr) -> SqlOperationKind {
    match expr {
        SetExpr::Query(query) => classify_query_operation(query),
        SetExpr::SetOperation { left, right, .. } => {
            classify_set_expr_operation(left).merge(classify_set_expr_operation(right))
        }
        SetExpr::Insert(_) => SqlOperationKind::Insert,
        SetExpr::Update(_) | SetExpr::Merge(_) => SqlOperationKind::Update,
        SetExpr::Delete(_) => SqlOperationKind::Delete,
        SetExpr::Select(_) | SetExpr::Values(_) | SetExpr::Table(_) => SqlOperationKind::Select,
    }
}

pub fn query_is_mutation(query: &Query) -> bool {
    // A data-modifying CTE (`WITH x AS (UPDATE … RETURNING *) SELECT * FROM x`)
    // keeps a SELECT on the surface but mutates rows inside `query.with`. The
    // body alone classifies it as read-only, so inspect each CTE body too.
    if let Some(with) = &query.with {
        if with
            .cte_tables
            .iter()
            .any(|cte| query_is_mutation(&cte.query))
        {
            return true;
        }
    }
    set_expr_is_mutation(&query.body)
}

fn set_expr_is_mutation(expr: &SetExpr) -> bool {
    match expr {
        SetExpr::Select(select) => select_has_into(select),
        SetExpr::Query(query) => query_is_mutation(query),
        SetExpr::SetOperation { left, right, .. } => {
            set_expr_is_mutation(left) || set_expr_is_mutation(right)
        }
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => true,
        SetExpr::Values(_) | SetExpr::Table(_) => false,
    }
}

fn select_has_into(select: &Select) -> bool {
    select.into.is_some()
}

/// Why a DuckDB statement was flagged dangerous. Returned by
/// [`classify_duckdb_dangerous`] so callers can produce a precise error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuckDbDanger {
    /// `INSTALL <ext>` — installs an extension (httpfs, postgres_scanner, …).
    Install,
    /// `LOAD <ext>` — loads an extension into the session.
    Load,
    /// `ATTACH '…'` — attaches an arbitrary database (file, HTTP, postgres).
    Attach,
    /// `COPY … TO '<path>'` — writes query results to an arbitrary path.
    CopyTo,
    /// `PRAGMA enable_external_access` — toggles network / file egress.
    EnableExternalAccess,
}

impl DuckDbDanger {
    pub fn reason(self) -> &'static str {
        match self {
            DuckDbDanger::Install => "INSTALL is blocked (extensions can fetch remote code)",
            DuckDbDanger::Load => {
                "LOAD is blocked (loading extensions enables network/file egress)"
            }
            DuckDbDanger::Attach => {
                "ATTACH is blocked (can mount arbitrary databases, including HTTP)"
            }
            DuckDbDanger::CopyTo => "COPY ... TO is blocked (writes to arbitrary filesystem paths)",
            DuckDbDanger::EnableExternalAccess => {
                "PRAGMA enable_external_access is blocked (toggles network/file egress)"
            }
        }
    }
}

/// Classifies a single DuckDB statement and returns the reason if it would
/// give the user filesystem or network egress beyond the open database.
///
/// Designed to be cheap and conservative: it inspects the leading keyword
/// after stripping comments and whitespace, so an editor pasting a benign
/// `SELECT 1` is unaffected.
pub fn classify_duckdb_dangerous(sql: &str) -> Option<DuckDbDanger> {
    let trimmed = strip_leading_sql_noise(sql);
    let upper = trimmed.to_ascii_uppercase();

    if upper.starts_with("INSTALL") && next_char_is_separator(&trimmed, "INSTALL".len()) {
        return Some(DuckDbDanger::Install);
    }
    if upper.starts_with("LOAD") && next_char_is_separator(&trimmed, "LOAD".len()) {
        return Some(DuckDbDanger::Load);
    }
    if upper.starts_with("ATTACH") && next_char_is_separator(&trimmed, "ATTACH".len()) {
        return Some(DuckDbDanger::Attach);
    }
    if upper.starts_with("PRAGMA") {
        let rest = &upper["PRAGMA".len()..];
        if rest.trim_start().starts_with("ENABLE_EXTERNAL_ACCESS") {
            return Some(DuckDbDanger::EnableExternalAccess);
        }
    }
    if upper.starts_with("COPY") && next_char_is_separator(&trimmed, "COPY".len()) {
        // Block only `COPY … TO '<path>'`. `COPY <table> FROM '…'` imports
        // a local file the user already controls — the normal way to load
        // CSV/Parquet into DuckDB.
        if has_copy_to_clause(&upper) {
            return Some(DuckDbDanger::CopyTo);
        }
    }

    None
}

/// Classifies every statement in a DuckDB SQL script. DuckDB's native
/// `prepare` API executes all statements before the final one, so checking
/// only the leading statement would allow `SELECT 1; INSTALL ...` to bypass
/// the single-statement guard.
pub fn classify_duckdb_script_dangerous(sql: &str) -> Option<DuckDbDanger> {
    match split_script("duckdb", sql) {
        Ok(statements) => statements
            .iter()
            .find_map(|statement| classify_duckdb_dangerous(statement.text)),
        Err(_) => sql.split(';').find_map(classify_duckdb_dangerous),
    }
}

pub fn strip_leading_sql_noise(sql: &str) -> &str {
    let mut s = sql.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            if let Some(nl) = rest.find('\n') {
                s = rest[nl + 1..].trim_start();
                continue;
            } else {
                return "";
            }
        }
        if let Some(rest) = s.strip_prefix("/*") {
            if let Some(end) = rest.find("*/") {
                s = rest[end + 2..].trim_start();
                continue;
            } else {
                return "";
            }
        }
        return s;
    }
}

fn next_char_is_separator(s: &str, idx: usize) -> bool {
    match s.as_bytes().get(idx) {
        None => true,
        Some(b) => matches!(*b, b' ' | b'\t' | b'\n' | b'\r' | b'(' | b';'),
    }
}

/// Why a SQLite statement was flagged dangerous. Returned by
/// [`classify_sqlite_dangerous`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqliteDanger {
    /// `ATTACH DATABASE '/path'` — mounts an arbitrary file/URI into the
    /// session, bypassing the read-only flag on the main database.
    Attach,
    /// `PRAGMA writable_schema = …` — toggles direct edits to `sqlite_master`,
    /// can corrupt the schema.
    WritableSchema,
    /// `PRAGMA journal_mode = OFF` — disables durability (crash = corruption).
    JournalModeOff,
    /// `PRAGMA foreign_keys = OFF` — disables referential integrity.
    ForeignKeysOff,
}

impl SqliteDanger {
    pub fn reason(self) -> &'static str {
        match self {
            SqliteDanger::Attach => {
                "ATTACH DATABASE is blocked (can mount arbitrary files outside the session policy)"
            }
            SqliteDanger::WritableSchema => {
                "PRAGMA writable_schema is blocked (allows direct edits to sqlite_master)"
            }
            SqliteDanger::JournalModeOff => {
                "PRAGMA journal_mode = OFF is blocked (disables durability)"
            }
            SqliteDanger::ForeignKeysOff => {
                "PRAGMA foreign_keys = OFF is blocked (disables referential integrity)"
            }
        }
    }
}

/// Classifies a single SQLite statement and returns the reason if it would
/// silently weaken the database (corrupt schema, disable durability, or
/// mount an arbitrary file).
///
/// Read-only PRAGMA inspections (`PRAGMA table_info`, `PRAGMA foreign_key_list`,
/// `PRAGMA database_list`, …) are not affected — only the specific assignments
/// that flip safety guarantees are blocked.
pub fn classify_sqlite_dangerous(sql: &str) -> Option<SqliteDanger> {
    let trimmed = strip_leading_sql_noise(sql);
    let upper = trimmed.to_ascii_uppercase();

    if upper.starts_with("ATTACH") && next_char_is_separator(&trimmed, "ATTACH".len()) {
        return Some(SqliteDanger::Attach);
    }
    if upper.starts_with("PRAGMA") {
        let rest = upper["PRAGMA".len()..].trim_start();
        // Strip a leading `<dbname>.` qualifier (e.g. `PRAGMA main.writable_schema`).
        let rest = match rest.find('.') {
            Some(idx) => {
                let before_dot = &rest[..idx];
                if !before_dot.is_empty()
                    && before_dot
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    rest[idx + 1..].trim_start()
                } else {
                    rest
                }
            }
            None => rest,
        };
        if rest.starts_with("WRITABLE_SCHEMA") && has_assignment(rest) {
            return Some(SqliteDanger::WritableSchema);
        }
        if rest.starts_with("JOURNAL_MODE")
            && has_assignment(rest)
            && pragma_argument_is(rest, "OFF")
        {
            return Some(SqliteDanger::JournalModeOff);
        }
        if rest.starts_with("FOREIGN_KEYS")
            && has_assignment(rest)
            && pragma_argument_is(rest, "OFF")
        {
            return Some(SqliteDanger::ForeignKeysOff);
        }
    }
    None
}

/// True iff `s` (an already-uppercased PRAGMA tail) contains an `=` or `(` —
/// i.e. it's an assignment / call form rather than a bare read.
fn has_assignment(s: &str) -> bool {
    s.contains('=') || s.contains('(')
}

/// Best-effort check that a PRAGMA's argument matches `expected` (already
/// uppercase). Accepts both `PRAGMA x = OFF` and `PRAGMA x(OFF)`. We deliberately
/// only block the *specific* dangerous values so that swapping `journal_mode`
/// to `WAL` or `MEMORY` from the editor remains possible.
fn pragma_argument_is(s: &str, expected: &str) -> bool {
    let after = s.find(['=', '(']).map(|i| &s[i + 1..]).unwrap_or("");
    let arg = after
        .trim()
        .trim_end_matches(';')
        .trim()
        .trim_end_matches(')')
        .trim();
    arg == expected
}

fn has_copy_to_clause(upper: &str) -> bool {
    // Looks for a ` TO ` keyword followed by a quoted/identifier target.
    // We intentionally search anywhere after the leading `COPY` since DuckDB
    // accepts forms like `COPY (subquery) TO 'path'` and `COPY tbl TO 'p'`.
    let after_copy = &upper["COPY".len()..];
    // Crude but effective: require ` TO ` separated by whitespace and then a
    // quote-like character ('"`) before a newline / end.
    let mut idx = 0;
    while let Some(pos) = after_copy[idx..].find(" TO") {
        let abs = idx + pos;
        let after = abs + " TO".len();
        let next = after_copy.as_bytes().get(after).copied().unwrap_or(b' ');
        if matches!(next, b' ' | b'\t' | b'\n' | b'\r') {
            // Look ahead for a quote on the rest of the line.
            let tail = &after_copy[after..];
            if tail.contains('\'') || tail.contains('"') {
                return true;
            }
        }
        idx = after;
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn mysql_commits_before_a_change_of_schema() {
        for sql in [
            "CREATE INDEX i ON t (a)",
            "SELECT 1; truncate t",
            "/*!50000 DROP TABLE t */",
            "SET @a = 1, autocommit = 1",
        ] {
            assert!(super::commits_implicitly("mysql", sql), "{sql}");
            assert!(!super::commits_implicitly("postgres", sql), "{sql}");
        }
        for sql in [
            "CREATE TEMPORARY TABLE t (a int)",
            "UPDATE t SET a = 'DROP'",
        ] {
            assert!(!super::commits_implicitly("mysql", sql), "{sql}");
        }
    }

    use super::*;

    #[test]
    fn wire_compatible_drivers_parse_with_their_family_dialect() {
        // Backtick identifiers are MySQL's; the classifier must still see the
        // UPDATE behind them rather than choke on the quoting.
        for driver in ["mysql", "mariadb", "planetscale", "tidb", "singlestore"] {
            let analysis = analyze_sql(driver, "UPDATE `users` SET `name` = 'x'")
                .unwrap_or_else(|e| panic!("{driver} should parse: {e}"));
            assert!(analysis.is_mutation, "{driver}");
            assert!(analysis.is_dangerous, "{driver}: UPDATE without WHERE");
        }

        // Snowflake's `QUALIFY` is not generic SQL; the statement must still be
        // classified rather than rejected as unparseable.
        let analysis = analyze_sql(
            "snowflake",
            "SELECT * FROM t QUALIFY ROW_NUMBER() OVER (PARTITION BY a ORDER BY b) = 1",
        )
        .expect("snowflake should parse");
        assert!(!analysis.is_mutation);

        // Bracketed identifiers are T-SQL; the Azure identities must resolve to
        // the same parser as SQL Server, not to the generic fallback.
        for driver in ["sqlserver", "mssql", "azuresql", "synapse"] {
            let analysis = analyze_sql(driver, "UPDATE [dbo].[users] SET [name] = 'x'")
                .unwrap_or_else(|e| panic!("{driver} should parse: {e}"));
            assert!(analysis.is_mutation, "{driver}");
            assert!(analysis.is_dangerous, "{driver}: UPDATE without WHERE");
        }

        // A data-modifying CTE keeps a SELECT on the surface: every managed
        // Postgres identity must still classify it as a mutation.
        for driver in [
            "postgres",
            "cockroachdb",
            "supabase",
            "neon",
            "timescaledb",
            "yugabytedb",
        ] {
            let analysis = analyze_sql(
                driver,
                "WITH d AS (DELETE FROM users WHERE id = 1 RETURNING *) SELECT * FROM d",
            )
            .unwrap_or_else(|e| panic!("{driver} should parse: {e}"));
            assert!(analysis.is_mutation, "{driver}: write CTE is a mutation");
        }
    }

    #[test]
    fn postgres_cte_select_is_read_only() {
        let analysis = analyze_sql(
            "postgres",
            "WITH cte AS (SELECT * FROM users) SELECT * FROM cte",
        )
        .expect("should parse");

        assert!(!analysis.is_mutation);
        assert!(!analysis.is_dangerous);
    }

    #[test]
    fn postgres_write_cte_is_mutation() {
        // A data-modifying CTE keeps a SELECT on the surface; the classifier
        // must still flag it as a mutation so read-only mode blocks it.
        let analysis = analyze_sql(
            "postgres",
            "WITH x AS (UPDATE users SET name = 'x' WHERE id = 1 RETURNING *) SELECT * FROM x",
        )
        .expect("should parse");

        assert!(analysis.is_mutation);
        assert!(!analysis.is_dangerous);
        assert_eq!(analysis.operation, SqlOperationKind::Update);
    }

    #[test]
    fn postgres_delete_cte_is_mutation() {
        let analysis = analyze_sql(
            "postgres",
            "WITH d AS (DELETE FROM users WHERE id = 1 RETURNING *) SELECT * FROM d",
        )
        .expect("should parse");

        assert!(analysis.is_mutation);
        assert!(!analysis.is_dangerous);
        assert_eq!(analysis.operation, SqlOperationKind::Delete);
    }

    #[test]
    fn postgres_delete_cte_without_where_is_dangerous() {
        let analysis = analyze_sql(
            "postgres",
            "WITH d AS (DELETE FROM users RETURNING *) SELECT * FROM d",
        )
        .expect("should parse");

        assert!(analysis.is_mutation);
        assert!(analysis.is_dangerous);
        assert_eq!(analysis.operation, SqlOperationKind::Delete);
    }

    #[test]
    fn postgres_update_cte_without_where_is_dangerous() {
        let analysis = analyze_sql(
            "postgres",
            "WITH u AS (UPDATE users SET name = 'x' RETURNING *) SELECT * FROM u",
        )
        .expect("should parse");

        assert!(analysis.is_mutation);
        assert!(analysis.is_dangerous);
        assert_eq!(analysis.operation, SqlOperationKind::Update);
    }

    #[test]
    fn postgres_multi_statement_flags_mutation() {
        let analysis = analyze_sql(
            "postgres",
            "SELECT 1; UPDATE users SET name = 'x' WHERE id = 1;",
        )
        .expect("should parse");

        assert!(analysis.is_mutation);
        assert!(!analysis.is_dangerous);
    }

    #[test]
    fn postgres_update_without_where_is_dangerous() {
        let analysis =
            analyze_sql("postgres", "UPDATE users SET name = 'x'").expect("should parse");

        assert!(analysis.is_mutation);
        assert!(analysis.is_dangerous);
    }

    #[test]
    fn mysql_delete_without_where_is_dangerous() {
        let analysis = analyze_sql("mysql", "DELETE FROM users").expect("should parse");

        assert!(analysis.is_mutation);
        assert!(analysis.is_dangerous);
    }

    #[test]
    fn select_into_is_mutation() {
        let analysis = analyze_sql("postgres", "SELECT * INTO new_table FROM old_table")
            .expect("should parse");

        assert!(analysis.is_mutation);
        assert!(!analysis.is_dangerous);
    }

    #[test]
    fn alter_table_is_dangerous() {
        let analysis =
            analyze_sql("postgres", "ALTER TABLE users ADD COLUMN age INT").expect("should parse");

        assert!(analysis.is_mutation);
        assert!(analysis.is_dangerous);
    }

    #[test]
    fn mysql_show_tables_is_read_only() {
        let analysis = analyze_sql("mysql", "SHOW TABLES").expect("should parse");

        assert!(!analysis.is_mutation);
        assert!(!analysis.is_dangerous);
    }

    #[test]
    fn splits_postgres_multi_statement() {
        let statements = split_sql_statements(
            "postgres",
            "CREATE TABLE a (id INT); CREATE TABLE b (id INT);",
        )
        .expect("should parse");

        assert_eq!(statements.len(), 2);
        assert!(
            statements[0]
                .to_ascii_uppercase()
                .starts_with("CREATE TABLE")
        );
        assert!(
            statements[1]
                .to_ascii_uppercase()
                .starts_with("CREATE TABLE")
        );
    }

    #[test]
    fn clickhouse_engine_clause_classifies_without_parse_error() {
        // sqlparser GenericDialect chokes on ENGINE = MergeTree(); the bypass
        // must still classify this as a mutation, not bubble a parse error.
        let analysis = analyze_sql(
            "clickhouse",
            "CREATE TABLE events (id UInt64, ts DateTime) ENGINE = MergeTree() ORDER BY (ts, id)",
        )
        .expect("ch should not parse-error");
        assert!(analysis.is_mutation);
        assert!(!analysis.is_dangerous);
    }

    #[test]
    fn clickhouse_select_is_read_only() {
        let analysis = analyze_sql(
            "clickhouse",
            "SELECT count() FROM events WHERE ts >= now() - INTERVAL 1 DAY",
        )
        .expect("ok");
        assert!(!analysis.is_mutation);
        assert!(!analysis.is_dangerous);
    }

    #[test]
    fn clickhouse_drop_table_is_dangerous() {
        let analysis = analyze_sql("clickhouse", "DROP TABLE events").expect("ok");
        assert!(analysis.is_mutation);
        assert!(analysis.is_dangerous);
    }

    #[test]
    fn clickhouse_alter_update_is_mutation() {
        let analysis = analyze_sql(
            "clickhouse",
            "ALTER TABLE events UPDATE name = 'x' WHERE id = 1",
        )
        .expect("ok");
        assert!(analysis.is_mutation);
        assert!(!analysis.is_dangerous);
    }

    #[test]
    fn clickhouse_optimize_final_is_dangerous() {
        let analysis = analyze_sql("clickhouse", "OPTIMIZE TABLE events FINAL").expect("ok");
        assert!(analysis.is_dangerous);
    }

    #[test]
    fn clickhouse_returns_rows_only_for_reads() {
        assert_eq!(returns_rows("clickhouse", "SELECT 1"), Ok(true));
        assert_eq!(
            returns_rows("clickhouse", "INSERT INTO t VALUES (1)"),
            Ok(false)
        );
        assert_eq!(returns_rows("clickhouse", "EXPLAIN SELECT 1"), Ok(true));
    }

    #[test]
    fn dml_returning_and_duckdb_table_calls_return_rows() {
        assert_eq!(
            returns_rows("duckdb", "INSERT INTO t VALUES (1) RETURNING *"),
            Ok(true)
        );
        assert_eq!(
            returns_rows("duckdb", "UPDATE t SET value = 2 RETURNING value"),
            Ok(true)
        );
        assert_eq!(
            returns_rows("duckdb", "DELETE FROM t RETURNING id"),
            Ok(true)
        );
        assert_eq!(returns_rows("duckdb", "CALL pragma_version()"), Ok(true));
        assert_eq!(returns_rows("duckdb", "PRAGMA database_size"), Ok(true));
        assert_eq!(
            returns_rows("duckdb", "INSERT INTO t VALUES (1)"),
            Ok(false)
        );
        assert_eq!(
            returns_rows("motherduck", "CALL pragma_version()"),
            Ok(true)
        );
        assert_eq!(returns_rows("motherduck", "PRAGMA database_size"), Ok(true));
        assert_eq!(
            returns_rows("sqlite", "-- columns\nPRAGMA table_info(t)"),
            Ok(true)
        );
        assert_eq!(returns_rows("mysql", "CALL refresh()"), Ok(false));
        for (write, expected) in [
            ("UPDATE t SET a = 1", false),
            ("INSERT INTO t SELECT * FROM c", false),
            ("DELETE FROM t RETURNING a", true),
            ("SELECT * FROM c", true),
        ] {
            let sql = format!("WITH c AS (SELECT 1 AS a) {write}");
            assert_eq!(returns_rows("postgres", &sql), Ok(expected), "{sql}");
        }
        for (output, expected) in [("", false), (" OUTPUT $action, inserted.a", true)] {
            let sql = format!(
                "WITH c AS (SELECT 1 AS a) MERGE INTO t USING c ON t.a = c.a \
                 WHEN NOT MATCHED THEN INSERT (a) VALUES (c.a){output}"
            );
            assert_eq!(returns_rows("sqlserver", &sql), Ok(expected), "{sql}");
        }
        assert_eq!(
            returns_rows("motherduck", "INSERT INTO t VALUES (1); SELECT * FROM t"),
            Ok(true)
        );
    }

    #[test]
    fn clickhouse_split_respects_string_literals() {
        let stmts =
            split_sql_statements("clickhouse", "INSERT INTO t VALUES ('a;b', 'c'); SELECT 1;")
                .expect("ok");
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].contains("'a;b'"));
        assert!(stmts[1].to_ascii_uppercase().starts_with("SELECT"));
    }

    #[test]
    fn clickhouse_unknown_first_keyword_is_treated_as_mutation() {
        // `USE db` doesn't fit either Read or Mutation lists; classified as
        // Unknown → bypass treats it as a mutation so read-only mode blocks.
        let analysis = analyze_sql("clickhouse", "USE metrics").expect("ok");
        assert!(analysis.is_mutation);
    }

    #[test]
    fn duckdb_install_is_flagged() {
        assert_eq!(
            classify_duckdb_dangerous("INSTALL httpfs"),
            Some(DuckDbDanger::Install)
        );
        assert_eq!(
            classify_duckdb_dangerous("  install postgres_scanner"),
            Some(DuckDbDanger::Install)
        );
    }

    #[test]
    fn duckdb_load_is_flagged() {
        assert_eq!(
            classify_duckdb_dangerous("LOAD httpfs"),
            Some(DuckDbDanger::Load)
        );
    }

    #[test]
    fn duckdb_attach_is_flagged() {
        assert_eq!(
            classify_duckdb_dangerous("ATTACH 'http://x.com/db.duckdb' AS evil"),
            Some(DuckDbDanger::Attach)
        );
    }

    #[test]
    fn duckdb_copy_to_is_flagged() {
        assert_eq!(
            classify_duckdb_dangerous("COPY (SELECT * FROM t) TO '/tmp/leak.csv'"),
            Some(DuckDbDanger::CopyTo)
        );
        assert_eq!(
            classify_duckdb_dangerous("COPY tbl TO '/tmp/x.parquet' (FORMAT PARQUET)"),
            Some(DuckDbDanger::CopyTo)
        );
    }

    #[test]
    fn duckdb_pragma_external_access_is_flagged() {
        assert_eq!(
            classify_duckdb_dangerous("PRAGMA enable_external_access = true"),
            Some(DuckDbDanger::EnableExternalAccess)
        );
    }

    #[test]
    fn duckdb_safe_statements_pass() {
        assert_eq!(classify_duckdb_dangerous("SELECT 1"), None);
        assert_eq!(classify_duckdb_dangerous("INSERT INTO t VALUES (1)"), None);
        // COPY FROM is the normal data import path — should not be blocked.
        assert_eq!(classify_duckdb_dangerous("COPY t FROM '/data/x.csv'"), None);
        // PRAGMA other than enable_external_access is allowed (table_info,
        // database_size, etc. are common metadata helpers).
        assert_eq!(classify_duckdb_dangerous("PRAGMA database_size"), None);
        // Comment-only or empty input must not crash.
        assert_eq!(classify_duckdb_dangerous(""), None);
        assert_eq!(classify_duckdb_dangerous("-- INSTALL httpfs"), None);
    }

    #[test]
    fn duckdb_dangerous_statement_is_detected_anywhere_in_script() {
        assert_eq!(
            classify_duckdb_script_dangerous("SELECT ';' AS safe; INSTALL httpfs"),
            Some(DuckDbDanger::Install)
        );
        assert_eq!(
            classify_duckdb_script_dangerous("SELECT 1; COPY (SELECT 'a;b') TO '/tmp/leak.csv'"),
            Some(DuckDbDanger::CopyTo)
        );
    }

    #[test]
    fn duckdb_keyword_prefix_is_not_enough() {
        // `INSTALLED` is not `INSTALL`. The classifier must require a word
        // boundary so identifiers starting with the keyword don't trip it.
        assert_eq!(classify_duckdb_dangerous("INSTALLED_VIEW"), None);
        assert_eq!(classify_duckdb_dangerous("LOADER"), None);
    }

    #[test]
    fn sqlite_attach_is_flagged() {
        assert_eq!(
            classify_sqlite_dangerous("ATTACH DATABASE '/etc/passwd' AS x"),
            Some(SqliteDanger::Attach)
        );
        assert_eq!(
            classify_sqlite_dangerous("attach 'remote.db' as r"),
            Some(SqliteDanger::Attach)
        );
    }

    #[test]
    fn sqlite_pragma_writable_schema_assignment_is_flagged() {
        assert_eq!(
            classify_sqlite_dangerous("PRAGMA writable_schema = 1"),
            Some(SqliteDanger::WritableSchema)
        );
        assert_eq!(
            classify_sqlite_dangerous("PRAGMA writable_schema(ON)"),
            Some(SqliteDanger::WritableSchema)
        );
        // Bare read is informational and stays allowed.
        assert_eq!(classify_sqlite_dangerous("PRAGMA writable_schema"), None);
    }

    #[test]
    fn sqlite_pragma_journal_mode_off_is_flagged() {
        assert_eq!(
            classify_sqlite_dangerous("PRAGMA journal_mode = OFF"),
            Some(SqliteDanger::JournalModeOff)
        );
        // Other journal modes stay allowed.
        assert_eq!(classify_sqlite_dangerous("PRAGMA journal_mode = WAL"), None);
        assert_eq!(
            classify_sqlite_dangerous("PRAGMA journal_mode = MEMORY"),
            None
        );
    }

    #[test]
    fn sqlite_pragma_foreign_keys_off_is_flagged() {
        assert_eq!(
            classify_sqlite_dangerous("PRAGMA foreign_keys = OFF"),
            Some(SqliteDanger::ForeignKeysOff)
        );
        assert_eq!(classify_sqlite_dangerous("PRAGMA foreign_keys = ON"), None);
    }

    #[test]
    fn sqlite_pragma_with_db_qualifier_is_still_caught() {
        assert_eq!(
            classify_sqlite_dangerous("PRAGMA main.foreign_keys = OFF"),
            Some(SqliteDanger::ForeignKeysOff)
        );
    }

    #[test]
    fn sqlite_safe_pragmas_pass() {
        assert_eq!(classify_sqlite_dangerous("PRAGMA table_info(users)"), None);
        assert_eq!(
            classify_sqlite_dangerous("PRAGMA foreign_key_list(orders)"),
            None
        );
        assert_eq!(classify_sqlite_dangerous("PRAGMA index_list(users)"), None);
        assert_eq!(classify_sqlite_dangerous("SELECT 1"), None);
    }

    #[test]
    fn transaction_statements_are_recognised() {
        use TransactionControl::*;
        for (driver, sql, expected) in [
            ("sqlite", "BEGIN", Some(Begin)),
            (
                "sqlite",
                "-- note\nbegin immediate transaction",
                Some(Begin),
            ),
            ("postgres", "START TRANSACTION", Some(Begin)),
            ("mysql", "BEGIN", Some(Begin)),
            ("sqlserver", "BEGIN TRANSACTION", Some(Begin)),
            ("sqlite", "END", Some(Commit)),
            ("postgres", "COMMIT", Some(Commit)),
            ("mysql", "ROLLBACK", Some(Rollback)),
            ("postgres", "ROLLBACK TO SAVEPOINT a", None),
            (
                "postgres",
                "BEGIN ISOLATION LEVEL SERIALIZABLE",
                Some(Begin),
            ),
            ("mysql", "START TRANSACTION READ ONLY", Some(Begin)),
            ("sqlserver", "BEGIN TRAN refund WITH MARK", Some(Begin)),
            ("sqlserver", "COMMIT TRAN refund", Some(Commit)),
            (
                "sqlserver",
                "BEGIN TRAN\nUPDATE t SET a = 1 WHERE id = 1\nCOMMIT",
                None,
            ),
            ("sqlserver", "COMMIT TRAN\nDELETE FROM t WHERE id = 1", None),
            ("sqlserver", "BEGIN TRAN COMMIT", None),
            ("postgres", "COMMIT PREPARED 'a'", None),
            ("postgres", "COMMIT AND CHAIN", None),
            ("sqlserver", "ROLLBACK TRAN step", None),
            ("sqlserver", "BEGIN TRY SELECT 1 END TRY", None),
            ("snowflake", "BEGIN DELETE FROM t; END", None),
            ("postgres", "SELECT 'BEGIN'", None),
            ("sqlserver", "BEGIN SELECT 1; END", None),
        ] {
            assert_eq!(
                transaction_control(driver, sql),
                expected,
                "{driver}: {sql}"
            );
        }
    }

    #[test]
    fn a_write_is_seen_however_it_is_wrapped() {
        for (driver, sql) in [
            ("postgres", "EXPLAIN (ANALYZE, COSTS OFF) DELETE FROM users"),
            ("postgres", "EXPLAIN (ANALYZE true) DELETE FROM users"),
            ("mysql", "/*!50000 DELETE FROM users */"),
            ("mysql", "SELECT 1; /*!DELETE FROM users*/"),
            ("mariadb", "/*M!100100 DROP TABLE users */"),
            ("mysql", "/*!99999 SELECT 1 */ DELETE FROM users"),
            // The sessions QoreDB opens read a backslash as itself.
            ("mysql", r"SET @a = '\'; DELETE FROM users; -- '"),
            // SQLite has no nested comments.
            ("sqlite", "SELECT 1 /* /* */ ; DELETE FROM users; -- */"),
            ("clickhouse", "DROP/**/TABLE users"),
            ("snowflake", "BEGIN DELETE FROM users; END"),
        ] {
            let analysis = analyze_sql(driver, sql);
            assert!(
                analysis
                    .as_ref()
                    .map_or(true, |a| a.is_mutation && a.is_dangerous),
                "{driver}: {sql} -> {analysis:?}"
            );
        }
        for (driver, sql) in [
            ("mysql", "SET GLOBAL max_connections = 5"),
            ("mysql", "SET SESSION TRANSACTION READ WRITE"),
            ("postgres", "SET default_transaction_read_only = off"),
            ("mysql", "START TRANSACTION READ WRITE"),
            ("sqlite", "PRAGMA query_only = OFF"),
        ] {
            assert!(
                analyze_sql(driver, sql).map_or(true, |a| a.is_mutation),
                "{driver}: {sql}"
            );
        }
    }

    #[test]
    fn a_read_stays_one() {
        for (driver, sql) in [
            ("postgres", "EXPLAIN (COSTS OFF) DELETE FROM users"),
            ("postgres", "EXPLAIN (ANALYZE false) DELETE FROM users"),
            ("postgres", "EXPLAIN (ANALYZE) SELECT 1"),
            ("postgres", "SET search_path = app"),
            ("mysql", r"SELECT 'C:\'"),
            ("mysql", "SELECT 1 /*! + 1 */"),
            ("mysql", "--\nSELECT 1"),
            ("sqlite", "SELECT '; DELETE FROM users' -- DELETE"),
            ("sqlserver", "SELECT 1 /* a /* b */ c */"),
            ("postgres", "BEGIN READ ONLY"),
        ] {
            let analysis = analyze_sql(driver, sql);
            assert!(
                analysis.as_ref().is_ok_and(|a| !a.is_mutation),
                "{driver}: {sql} -> {analysis:?}"
            );
        }
    }

    #[test]
    fn a_transaction_is_seen_wherever_it_is_touched() {
        for (driver, sql) in [
            ("postgres", "SELECT 1; COMMIT"),
            ("postgres", "COMMIT AND CHAIN"),
            ("postgres", "/* a */ rollback to savepoint a"),
            ("postgres", "PREPARE TRANSACTION 'a'"),
            ("mysql", "SELECT 1; /*!50000 COMMIT */"),
            ("mysql", "START TRANSACTION; SELECT 1"),
            ("sqlserver", "SELECT 1 COMMIT"),
            ("sqlserver", "IF 1 = 1 ROLLBACK TRAN"),
        ] {
            assert!(touches_transaction(driver, sql), "{driver}: {sql}");
        }
        for (driver, sql) in [
            ("postgres", "SELECT 'COMMIT'; SELECT 1"),
            ("postgres", "PREPARE p AS SELECT 1"),
            ("mysql", "UPDATE t SET a = 1"),
            ("sqlserver", "SELECT a FROM committed"),
        ] {
            assert!(!touches_transaction(driver, sql), "{driver}: {sql}");
        }
    }

    #[test]
    fn what_hides_a_write_is_seen() {
        for (driver, sql) in [
            ("clickhouse", "/* /* */ SELECT 1 */ DROP TABLE t"),
            ("clickhouse", "SELECT 1; /* /* */ SELECT 1 */ DROP TABLE t"),
            ("sqlserver", "SELECT 1 DELETE FROM t"),
            ("sqlserver", "SELECT a FROM t DROP TABLE t"),
            ("sqlserver", "SELECT 1 a\nEXEC p"),
            ("mysql", "SET @a = 1, GLOBAL max_connections = 151"),
            ("mysql", "SET GLOBAL max_connections = 151"),
            ("tidb", "EXPLAIN /*T! ANALYZE */ DELETE FROM t"),
            ("tidb", "/*T![ttl] DELETE FROM t */"),
        ] {
            // What cannot be read is refused on a read-only connection.
            assert!(
                analyze_sql(driver, sql).map_or(true, |analysis| analysis.is_mutation),
                "{sql}"
            );
        }
        for (sql, operation) in [
            ("IF 1 = 1 DELETE FROM t", SqlOperationKind::Delete),
            (
                "IF 1 = 1 SELECT 1 ELSE DROP TABLE t",
                SqlOperationKind::Drop,
            ),
            (
                "WHILE 1 = 1 BEGIN DELETE FROM t; END",
                SqlOperationKind::Delete,
            ),
            (
                "INSERT INTO t SELECT 1 DELETE FROM u",
                SqlOperationKind::Delete,
            ),
        ] {
            let analysis = analyze_sql("sqlserver", sql).unwrap();
            assert!(analysis.is_dangerous, "{sql}");
            assert_eq!(analysis.operation, operation, "{sql}");
        }
    }

    #[test]
    fn reads_and_plain_writes_are_not_suspected() {
        for sql in [
            "SELECT [delete], t.[update], 'DROP' FROM t",
            "SELECT a FROM t LEFT JOIN u ON t.id = u.id",
            "SELECT a FROM t -- DELETE",
        ] {
            assert!(!analyze_sql("sqlserver", sql).unwrap().is_mutation, "{sql}");
        }
        for sql in [
            "INSERT INTO t (a) VALUES (1)",
            "WITH x AS (SELECT 1 a) DELETE FROM t WHERE a IN (SELECT a FROM x)",
            "IF 1 = 1 DELETE FROM t WHERE id = 1",
        ] {
            assert!(
                !analyze_sql("sqlserver", sql).unwrap().is_dangerous,
                "{sql}"
            );
        }
        assert!(!analyze_sql("mysql", "SET @a = 1").unwrap().is_mutation);
    }
}
