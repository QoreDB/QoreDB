// SPDX-License-Identifier: Apache-2.0

//! The copy is a new database, filled table by table from the source attached
//! in read-only mode. A copy of the file would carry the original values in its
//! free pages, its indexes and its statistics.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::TryStreamExt;
use sqlx::sqlite::{SqliteArguments, SqliteConnectOptions, SqliteRow};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, Row, Sqlite, SqliteConnection};

use super::compare::{ChangeRow, Comparison, Syntax};
use super::{
    CANCELLED, CHANGE_KINDS, mask_of, mask_refused, quote_ident, quote_text, substituted_groups,
};
use crate::drivers::sqlite::SqliteDriver;
use qore_core::branch::{
    BranchEngine, BranchTable, Cell, ChangeCounts, CopyObserver, CopyProgress, CopyReport,
    CopyRequest, DiffColumn, DiffRequest, MaskKind, MaskStrategy, RowChange, RowLink,
    SkippedObject, TableRef,
};
use qore_core::error::{EngineError, EngineResult};
use qore_core::substitution::{decode_hex, encode_hex};
use qore_core::types::{Namespace, SessionId};

const SOURCE: &str = "qoredb_source";
const BASE: &str = "qoredb_base";
const VALUES_AT_ONCE: usize = 400;
const KEYS_AT_ONCE: usize = 200;
/// Instructions of the engine between two looks at the cancellation.
const PROGRESS_STEP: i32 = 20_000;
/// SQLITE_CONSTRAINT_CHECK
const CHECK_FAILED: &str = "275";

fn failed(error: sqlx::Error) -> EngineError {
    match &error {
        // SQLITE_INTERRUPT: only the observer interrupts these connections.
        sqlx::Error::Database(cause) if cause.code().as_deref() == Some("9") => {
            EngineError::validation(CANCELLED)
        }
        _ => EngineError::execution_error(error.to_string()),
    }
}

async fn run(conn: &mut SqliteConnection, sql: &str) -> Result<u64, sqlx::Error> {
    Ok(sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(conn)
        .await?
        .rows_affected())
}

async fn execute(conn: &mut SqliteConnection, sql: &str) -> EngineResult<u64> {
    run(conn, sql).await.map_err(failed)
}

async fn fetch(conn: &mut SqliteConnection, sql: &str) -> EngineResult<Vec<SqliteRow>> {
    sqlx::query(AssertSqlSafe(sql))
        .fetch_all(conn)
        .await
        .map_err(failed)
}

async fn fetch_number(conn: &mut SqliteConnection, sql: &str) -> EngineResult<i64> {
    sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_one(conn)
        .await
        .map_err(failed)
}

fn get<'r, T>(row: &'r SqliteRow, index: usize) -> EngineResult<T>
where
    T: sqlx::Decode<'r, Sqlite> + sqlx::Type<Sqlite>,
{
    row.try_get(index).map_err(failed)
}

/// Neither the queries nor their values reach the logs: they hold the content
/// of the source.
async fn open(path: &Path, writable: bool) -> EngineResult<SqliteConnection> {
    SqliteConnectOptions::new()
        .filename(path)
        .read_only(!writable)
        .create_if_missing(writable)
        .foreign_keys(false)
        .busy_timeout(Duration::from_secs(30))
        .disable_statement_logging()
        .connect()
        .await
        .map_err(|error| EngineError::connection_failed(error.to_string()))
}

/// `file:` URI, the only way to attach a database in read-only mode.
fn read_only_uri(path: &Path) -> EngineResult<String> {
    let path =
        std::path::absolute(path).map_err(|error| EngineError::internal(error.to_string()))?;
    let text = path
        .to_str()
        .ok_or_else(|| EngineError::validation("The path of the database is not valid Unicode"))?;
    let mut uri = String::from("file:");
    #[cfg(windows)]
    let text = {
        let text = text
            .strip_prefix(r"\\?\")
            .unwrap_or(text)
            .replace('\\', "/");
        if text.starts_with("//") {
            uri.push_str("//");
        } else {
            uri.push_str("///");
        }
        text
    };
    for byte in text.bytes() {
        match byte {
            b'%' | b'?' | b'#' => uri.push_str(&format!("%{byte:02X}")),
            0x21..=0x7e => uri.push(byte as char),
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri.push_str("?mode=ro");
    Ok(uri)
}

async fn attach(conn: &mut SqliteConnection, path: &Path, name: &str) -> EngineResult<()> {
    let uri = read_only_uri(path)?;
    execute(conn, &format!("ATTACH {} AS {name}", quote_text(&uri))).await?;
    Ok(())
}

/// One text per value: a letter for its type, then its exact content.
fn cell_sql(value: &str) -> String {
    format!(
        "CASE typeof({value}) WHEN 'null' THEN NULL WHEN 'integer' THEN 'I' || {value} \
         WHEN 'real' THEN 'R' || quote({value}) WHEN 'blob' THEN 'B' || hex({value}) \
         ELSE CASE WHEN instr({value}, char(0)) > 0 THEN 'Z' || hex({value}) \
         ELSE 'T' || {value} END END"
    )
}

fn read_cell(row: &SqliteRow, index: usize) -> EngineResult<Cell> {
    let text = match row.try_get::<Option<String>, _>(index) {
        Ok(None) => return Ok(Cell::Null),
        Ok(Some(text)) => text,
        // Not valid UTF-8, which SQLite never checks.
        Err(_) => {
            let bytes: Vec<u8> = row.try_get_unchecked(index).map_err(failed)?;
            return Ok(Cell::RawText(encode_hex(
                bytes.get(1..).unwrap_or_default(),
            )));
        }
    };
    let content = text.get(1..).unwrap_or_default().to_string();
    Ok(match text.as_bytes().first() {
        Some(b'I' | b'R') => Cell::Number(content),
        Some(b'B') => Cell::Blob(content.to_ascii_lowercase()),
        Some(b'Z') => Cell::RawText(content.to_ascii_lowercase()),
        _ => Cell::Text(content),
    })
}

fn read_cells(row: &SqliteRow, from: usize, count: usize) -> EngineResult<Vec<Cell>> {
    (from..from + count)
        .map(|index| read_cell(row, index))
        .collect()
}

fn literal(cell: &Cell) -> String {
    match cell {
        Cell::Null => "NULL".to_string(),
        Cell::Number(text) => text.clone(),
        Cell::Text(text) => quote_text(text),
        Cell::Blob(hex) => format!("X'{hex}'"),
        Cell::RawText(hex) => format!("CAST(X'{hex}' AS TEXT)"),
    }
}

fn bind_cell<'q>(
    query: sqlx::query::Query<'q, Sqlite, SqliteArguments>,
    cell: Cell,
) -> sqlx::query::Query<'q, Sqlite, SqliteArguments> {
    match cell {
        Cell::Null => query.bind(None::<String>),
        Cell::Number(text) => match text.parse::<i64>() {
            Ok(integer) => query.bind(integer),
            Err(_) => query.bind(text.parse::<f64>().unwrap_or_default()),
        },
        Cell::Text(text) => query.bind(text),
        Cell::Blob(hex) | Cell::RawText(hex) => query.bind(decode_hex(&hex).unwrap_or_default()),
    }
}

struct SourceTable {
    name: String,
    sql: String,
    without_rowid: bool,
    is_virtual: bool,
}

struct SourceColumn {
    name: String,
    nullable: bool,
}

struct Copy<'a> {
    conn: &'a mut SqliteConnection,
    request: &'a CopyRequest,
    /// Rank of each group in the names of the temporary tables.
    groups: Vec<String>,
    report: CopyReport,
}

impl Copy<'_> {
    async fn tables(&mut self) -> EngineResult<Vec<SourceTable>> {
        let rows = fetch(
            self.conn,
            &format!(
                "SELECT l.name, m.sql, l.wr, l.type FROM pragma_table_list l \
                 JOIN {SOURCE}.sqlite_schema m ON m.name = l.name AND m.type = 'table' \
                 WHERE l.schema = '{SOURCE}' AND l.type IN ('table', 'virtual') \
                 AND l.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY m.rowid"
            ),
        )
        .await?;
        rows.iter()
            .map(|row| {
                Ok(SourceTable {
                    name: get(row, 0)?,
                    sql: get(row, 1)?,
                    without_rowid: get::<i64>(row, 2)? != 0,
                    is_virtual: get::<String>(row, 3)? == "virtual",
                })
            })
            .collect()
    }

    /// Columns that can be written, and a name for the rowid when nothing else
    /// holds it.
    async fn columns(
        &mut self,
        table: &SourceTable,
    ) -> EngineResult<(Vec<SourceColumn>, Option<&'static str>)> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT name, hidden, pk, upper(type), \"notnull\" \
             FROM pragma_table_xinfo(?, '{SOURCE}')"
        )))
        .bind(&table.name)
        .fetch_all(&mut *self.conn)
        .await
        .map_err(failed)?;
        let mut columns = Vec::new();
        let mut names = Vec::new();
        let mut keys = Vec::new();
        for row in &rows {
            let name: String = get(row, 0)?;
            let (hidden, key): (i64, i64) = (get(row, 1)?, get(row, 2)?);
            names.push(name.to_ascii_lowercase());
            if key > 0 {
                keys.push(get::<String>(row, 3)?);
            }
            if hidden == 0 {
                columns.push(SourceColumn {
                    name,
                    nullable: get::<i64>(row, 4)? == 0 && key == 0,
                });
            }
        }
        let holds_rowid = keys.len() == 1 && keys[0] == "INTEGER";
        let rowid = (!table.without_rowid && !holds_rowid)
            .then(|| {
                ["rowid", "_rowid_", "oid"]
                    .into_iter()
                    .find(|name| !names.iter().any(|column| column == name))
            })
            .flatten();
        Ok((columns, rowid))
    }

    /// Computes the substitutes of every distinct value of a group.
    async fn prepare_group(&mut self, rank: usize) -> EngineResult<()> {
        let request = self.request;
        let groups = substituted_groups(&request.masks);
        let group = &groups[rank];
        let mask = request.substitution.group(group.name, group.limit);
        let selects: Vec<String> = group
            .columns
            .iter()
            .map(|(table, column)| {
                let column = quote_ident(column);
                format!(
                    "SELECT typeof({column}) AS kind, {column} COLLATE BINARY AS old \
                     FROM {SOURCE}.{} WHERE {column} IS NOT NULL",
                    quote_ident(&table.name)
                )
            })
            .collect();
        let (old, new) = (format!("temp.old_{rank}"), format!("temp.new_{rank}"));
        execute(
            self.conn,
            &format!(
                "CREATE TABLE {old}(id INTEGER PRIMARY KEY, kind TEXT, old); \
                 CREATE TABLE {new}(id INTEGER PRIMARY KEY, new); \
                 INSERT INTO {old}(kind, old) SELECT DISTINCT kind, old COLLATE BINARY \
                 FROM ({});",
                selects.join(" UNION ALL ")
            ),
        )
        .await?;

        let page = format!(
            "SELECT id, {} FROM {old} WHERE id > ? ORDER BY id LIMIT {VALUES_AT_ONCE}",
            cell_sql("old")
        );
        let mut last = 0i64;
        loop {
            let rows = sqlx::query(AssertSqlSafe(page.as_str()))
                .bind(last)
                .fetch_all(&mut *self.conn)
                .await
                .map_err(failed)?;
            if rows.is_empty() {
                break;
            }
            let mut masked = Vec::with_capacity(rows.len());
            for row in &rows {
                last = get(row, 0)?;
                masked.push((last, mask.apply(MaskKind::Dynamic, &read_cell(row, 1)?)));
            }
            let sql = format!(
                "INSERT INTO {new}(id, new) VALUES {}",
                vec!["(?, ?)"; masked.len()].join(", ")
            );
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for (id, cell) in masked {
                query = bind_cell(query.bind(id), cell);
            }
            query.execute(&mut *self.conn).await.map_err(failed)?;
        }
        execute(
            self.conn,
            &format!("CREATE INDEX temp.old_{rank}_value ON old_{rank}(kind, old)"),
        )
        .await?;
        Ok(())
    }

    /// Fills a table. A substitute may break a check of the table: the masked
    /// columns that accept it are then left empty, one before all of them.
    async fn fill(&mut self, table: &SourceTable) -> EngineResult<()> {
        let (columns, rowid) = self.columns(table).await?;
        let reference = TableRef {
            schema: None,
            name: table.name.clone(),
        };
        let request = self.request;
        let masked: Vec<(&SourceColumn, MaskStrategy, &str)> = columns
            .iter()
            .filter_map(|column| {
                mask_of(&request.masks, &reference, &column.name)
                    .map(|mask| (column, mask.strategy, mask.group.as_str()))
            })
            .collect();
        let optional: Vec<&str> = masked
            .iter()
            .filter(|(column, strategy, _)| {
                column.nullable && *strategy == MaskStrategy::Substitute
            })
            .map(|(column, ..)| column.name.as_str())
            .collect();

        let mut attempts: Vec<Vec<&str>> = vec![Vec::new()];
        attempts.extend(optional.iter().map(|column| vec![*column]));
        if optional.len() > 1 {
            attempts.push(optional.clone());
        }
        // The source may hold rows older than its checks.
        execute(
            self.conn,
            &format!(
                "PRAGMA ignore_check_constraints = {}",
                if masked.is_empty() { "ON" } else { "OFF" }
            ),
        )
        .await?;

        let mut refusal = String::new();
        for nulled in attempts {
            let sql = self.insert_sql(table, &columns, rowid, &nulled);
            match run(self.conn, &sql).await {
                Ok(rows) => {
                    self.report.rows += rows;
                    self.report.nulled.extend(
                        nulled
                            .iter()
                            .map(|column| (reference.clone(), column.to_string())),
                    );
                    return Ok(());
                }
                Err(sqlx::Error::Database(cause))
                    if !masked.is_empty() && cause.code().as_deref() == Some(CHECK_FAILED) =>
                {
                    refusal = cause.message().to_string();
                }
                Err(error) => return Err(failed(error)),
            }
        }
        let names: Vec<&str> = masked
            .iter()
            .map(|(column, ..)| column.name.as_str())
            .collect();
        Err(mask_refused(&reference, &names, &refusal))
    }

    fn insert_sql(
        &self,
        table: &SourceTable,
        columns: &[SourceColumn],
        rowid: Option<&str>,
        nulled: &[&str],
    ) -> String {
        let reference = TableRef {
            schema: None,
            name: table.name.clone(),
        };
        let mut names: Vec<String> = rowid.into_iter().map(str::to_string).collect();
        let mut values: Vec<String> = rowid.iter().map(|name| format!("s.{name}")).collect();
        for column in columns {
            let name = quote_ident(&column.name);
            values.push(
                match mask_of(&self.request.masks, &reference, &column.name) {
                    None => format!("s.{name}"),
                    Some(mask)
                        if mask.strategy == MaskStrategy::Null
                            || nulled.contains(&column.name.as_str()) =>
                    {
                        "NULL".to_string()
                    }
                    Some(mask) => {
                        let rank = self
                            .groups
                            .iter()
                            .position(|group| *group == mask.group)
                            .expect("every substituted column has a group");
                        // `+` drops the affinity and the collation of the column.
                        format!(
                            "(SELECT n.new FROM temp.old_{rank} o JOIN temp.new_{rank} n \
                             ON n.id = o.id WHERE o.kind = typeof(s.{name}) AND o.old = +s.{name})"
                        )
                    }
                },
            );
            names.push(name);
        }
        let name = quote_ident(&table.name);
        format!(
            "INSERT INTO main.{name}({}) SELECT {} FROM {SOURCE}.{name} s",
            names.join(", "),
            values.join(", ")
        )
    }

    fn skip(&mut self, kind: &str, name: &str, reason: impl ToString) {
        self.report.skipped.push(SkippedObject {
            kind: kind.to_string(),
            name: name.to_string(),
            reason: reason.to_string(),
        });
    }

    /// A full-text index is rebuilt from the masked table that it covers.
    async fn copy_virtual(&mut self, table: &SourceTable) -> EngineResult<()> {
        if let Err(error) = run(self.conn, &table.sql).await {
            self.skip("table", &table.name, error);
            return Ok(());
        }
        let declaration: String = table
            .sql
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, '\'' | '"' | '`' | '[' | ']'))
            .collect::<String>()
            .to_ascii_lowercase();
        let name = quote_ident(&table.name);
        // `content` may be any of the arguments, the first one included.
        let content = declaration
            .split_once('(')
            .into_iter()
            .flat_map(|(_, arguments)| arguments.split([',', '(', ')']))
            .find_map(|argument| argument.strip_prefix("content="));
        if let Some(content) = content.filter(|_| declaration.contains("usingfts")) {
            if content.is_empty() {
                self.skip("index", &table.name, "contentless full-text index");
                return Ok(());
            }
            let rebuild = format!("INSERT INTO main.{name}({name}) VALUES ('rebuild')");
            if let Err(error) = run(self.conn, &rebuild).await {
                self.skip("index", &table.name, error);
            }
            return Ok(());
        }
        if let Err(error) = self.fill(table).await {
            if is_cancelled(&error) {
                return Err(error);
            }
            self.skip("table", &table.name, error.sanitized_message());
        }
        Ok(())
    }

    /// Indexes, views and triggers. The latter come last: they would otherwise
    /// react to the copy.
    async fn copy_definitions(&mut self) -> EngineResult<()> {
        for kind in ["index", "view", "trigger"] {
            let rows = fetch(
                self.conn,
                &format!(
                    "SELECT name, sql FROM {SOURCE}.sqlite_schema \
                     WHERE type = '{kind}' AND sql IS NOT NULL ORDER BY rowid"
                ),
            )
            .await?;
            for row in &rows {
                let (name, sql): (String, String) = (get(row, 0)?, get(row, 1)?);
                match run(self.conn, &sql).await {
                    Ok(_) => {}
                    Err(error) => match failed(error) {
                        error if is_cancelled(&error) => return Err(error),
                        error => self.skip(kind, &name, error.sanitized_message()),
                    },
                }
            }
        }
        Ok(())
    }

    async fn has_source_table(&mut self, name: &str) -> EngineResult<bool> {
        Ok(fetch_number(
            self.conn,
            &format!("SELECT count(*) FROM {SOURCE}.sqlite_schema WHERE name = '{name}'"),
        )
        .await?
            > 0)
    }

    async fn broken_references(&mut self, schema: &str) -> EngineResult<usize> {
        let tables = fetch(
            self.conn,
            &format!(
                "SELECT replace(name, '\"', '\"\"') FROM {schema}.sqlite_schema \
                 WHERE type = 'table' ORDER BY name"
            ),
        )
        .await?;
        let mut broken = 0;
        for table in &tables {
            let name: String = get(table, 0)?;
            let check = format!("PRAGMA {schema}.foreign_key_check(\"{name}\")");
            match fetch(self.conn, &check).await {
                Ok(rows) => broken += rows.len(),
                Err(error) if is_cancelled(&error) => return Err(error),
                // SQLite accepts a reference to columns without a unique key, or
                // to an absent module, and then checks nothing.
                Err(_) => {}
            }
        }
        Ok(broken)
    }
}

fn is_cancelled(error: &EngineError) -> bool {
    error.to_string().contains(CANCELLED)
}

/// What makes the file itself, to be set before its first table.
async fn copy_settings(source: &Path, conn: &mut SqliteConnection) -> EngineResult<[i64; 2]> {
    let mut reader = open(source, false).await?;
    let encoding: String = sqlx::query_scalar("PRAGMA encoding")
        .fetch_one(&mut reader)
        .await
        .map_err(failed)?;
    let mut settings = [0i64; 4];
    for (value, name) in
        settings
            .iter_mut()
            .zip(["page_size", "auto_vacuum", "user_version", "application_id"])
    {
        *value = fetch_number(&mut reader, &format!("PRAGMA {name}")).await?;
    }
    let _ = reader.close().await;
    let [page_size, auto_vacuum, user_version, application_id] = settings;
    execute(
        conn,
        &format!(
            "PRAGMA encoding = '{encoding}'; PRAGMA page_size = {page_size}; \
             PRAGMA auto_vacuum = {auto_vacuum};"
        ),
    )
    .await?;
    Ok([user_version, application_id])
}

async fn copy(
    source: &Path,
    request: &CopyRequest,
    observer: Arc<dyn CopyObserver>,
) -> EngineResult<CopyReport> {
    let mut conn = open(&request.target, true).await?;
    let [user_version, application_id] = copy_settings(source, &mut conn).await?;
    // A failed copy is deleted as a whole: it needs no protection.
    execute(
        &mut conn,
        "PRAGMA journal_mode = MEMORY; PRAGMA synchronous = OFF;",
    )
    .await?;
    attach(&mut conn, source, SOURCE).await?;
    let watched = Arc::clone(&observer);
    conn.lock_handle()
        .await
        .map_err(failed)?
        .set_progress_handler(PROGRESS_STEP, move || !watched.cancelled());

    // One transaction: every table is read at the same point in time.
    execute(&mut conn, "BEGIN").await?;
    let mut copy = Copy {
        conn: &mut conn,
        request,
        groups: substituted_groups(&request.masks)
            .iter()
            .map(|group| group.name.to_string())
            .collect(),
        report: CopyReport::default(),
    };
    let tables = copy.tables().await?;
    for rank in 0..copy.groups.len() {
        copy.prepare_group(rank).await?;
    }
    for table in tables.iter().filter(|table| !table.is_virtual) {
        execute(copy.conn, &table.sql).await?;
    }
    // Virtual tables last: a full-text index may read one of the others.
    let (stored, virtual_tables): (Vec<_>, Vec<_>) =
        tables.iter().partition(|table| !table.is_virtual);
    for (done, table) in stored.into_iter().chain(virtual_tables).enumerate() {
        // The engine only asks during its long statements.
        if observer.cancelled() {
            return Err(EngineError::validation(CANCELLED));
        }
        observer.progress(CopyProgress {
            table: table.name.clone(),
            done,
            total: tables.len(),
        });
        if table.is_virtual {
            copy.copy_virtual(table).await?;
        } else {
            copy.fill(table).await?;
        }
        copy.report.tables += 1;
    }
    copy.copy_definitions().await?;
    if copy.has_source_table("sqlite_sequence").await? {
        execute(
            copy.conn,
            &format!(
                "DELETE FROM main.sqlite_sequence; \
                 INSERT INTO main.sqlite_sequence SELECT * FROM {SOURCE}.sqlite_sequence;"
            ),
        )
        .await?;
    }
    // Statistics are computed again: their samples hold original values.
    if copy.has_source_table("sqlite_stat1").await? {
        execute(copy.conn, "ANALYZE main").await?;
    }
    let shares_groups = substituted_groups(&request.masks)
        .iter()
        .any(|group| group.columns.len() > 1);
    if shares_groups
        && copy.broken_references("main").await? > copy.broken_references(SOURCE).await?
    {
        return Err(EngineError::validation(format!(
            "{}: foreign keys no longer match",
            super::MASK_REFUSED
        )));
    }
    let report = copy.report;
    execute(
        &mut conn,
        &format!(
            "PRAGMA user_version = {user_version}; PRAGMA application_id = {application_id}; COMMIT;"
        ),
    )
    .await?;
    conn.lock_handle()
        .await
        .map_err(failed)?
        .remove_progress_handler();
    conn.close().await.map_err(failed)?;
    Ok(report)
}

struct SqliteSyntax;

impl Syntax for SqliteSyntax {
    fn cell(&self, value: &str, _data_type: &str) -> String {
        cell_sql(value)
    }

    fn same_key(&self, left: &str, right: &str, _data_type: &str) -> String {
        format!("{left} IS {right}")
    }

    /// `1`, `1.0` and, with some collations, `a` and `A` are equal in SQL.
    fn differs(&self, left: &str, right: &str, _data_type: &str) -> String {
        format!("typeof({left}) IS NOT typeof({right}) OR {left} IS NOT {right} COLLATE BINARY")
    }

    fn differs_from_default(&self, value: &str, default: &str) -> String {
        format!("{value} IS NOT ({default})")
    }

    /// Reads the newer copy and looks up the other: never the reverse.
    fn join(&self) -> &'static str {
        "CROSS JOIN"
    }
}

impl ChangeRow for SqliteRow {
    fn cell(&self, index: usize, _data_type: &str) -> EngineResult<Cell> {
        read_cell(self, index)
    }

    fn flag(&self, index: usize) -> EngineResult<bool> {
        Ok(get::<i64>(self, index)? != 0)
    }
}

fn comparison(request: &DiffRequest) -> Comparison<'_> {
    let table = quote_ident(&request.table.name);
    Comparison {
        request,
        syntax: &SqliteSyntax,
        work: format!("main.{table}"),
        base: format!("{BASE}.{table}"),
    }
}

impl SqliteDriver {
    async fn database_path(&self, session: SessionId) -> EngineResult<PathBuf> {
        let session = self.get_session(session).await?;
        if session.db_path == ":memory:" {
            return Err(EngineError::not_supported(
                "A database in memory has no local branches",
            ));
        }
        Ok(session.pool.connect_options().get_filename().to_path_buf())
    }

    async fn open_pair(&self, session: SessionId, base: &Path) -> EngineResult<SqliteConnection> {
        let mut conn = open(&self.database_path(session).await?, false).await?;
        attach(&mut conn, base, BASE).await?;
        Ok(conn)
    }
}

#[async_trait]
impl BranchEngine for SqliteDriver {
    async fn copy_database(
        &self,
        session: SessionId,
        request: CopyRequest,
        observer: Arc<dyn CopyObserver>,
    ) -> EngineResult<CopyReport> {
        copy(&self.database_path(session).await?, &request, observer).await
    }

    async fn list_tables(&self, session: SessionId) -> EngineResult<Vec<BranchTable>> {
        let mut conn = open(&self.database_path(session).await?, false).await?;
        let rows = fetch(
            &mut conn,
            "SELECT name, type FROM pragma_table_list WHERE schema = 'main' \
             AND type IN ('table', 'virtual') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
             ORDER BY name",
        )
        .await?;
        let _ = conn.close().await;
        rows.iter()
            .map(|row| {
                Ok(BranchTable {
                    table: TableRef {
                        schema: None,
                        name: get(row, 0)?,
                    },
                    namespace: Namespace::new("main"),
                    is_virtual: get::<String>(row, 1)? == "virtual",
                })
            })
            .collect()
    }

    fn mask_kind(&self, _data_type: &str) -> Option<MaskKind> {
        Some(MaskKind::Dynamic)
    }

    fn integer_limit(&self, _data_type: &str) -> Option<u64> {
        Some(i64::MAX as u64)
    }

    async fn count_changes(
        &self,
        session: SessionId,
        base: &Path,
        request: &DiffRequest,
    ) -> EngineResult<ChangeCounts> {
        let mut conn = self.open_pair(session, base).await?;
        let comparison = comparison(request);
        let mut counts = [0u64; 3];
        for (count, kind) in counts.iter_mut().zip(CHANGE_KINDS) {
            *count = fetch_number(&mut conn, &comparison.count(kind)).await? as u64;
        }
        let _ = conn.close().await;
        let [inserted, updated, deleted] = counts;
        Ok(ChangeCounts {
            inserted,
            updated,
            deleted,
        })
    }

    async fn list_changes(
        &self,
        session: SessionId,
        base: &Path,
        request: &DiffRequest,
        offset: u64,
        limit: u64,
    ) -> EngineResult<Vec<RowChange>> {
        let mut conn = self.open_pair(session, base).await?;
        let comparison = comparison(request);
        // The pages must agree with one another.
        execute(&mut conn, "BEGIN").await?;
        let mut changes = Vec::new();
        let mut offset = offset;
        for kind in CHANGE_KINDS {
            let missing = limit.saturating_sub(changes.len() as u64);
            if missing == 0 {
                break;
            }
            let rows = fetch(&mut conn, &comparison.select(kind, offset, missing)).await?;
            offset = if rows.is_empty() && offset > 0 {
                let count = fetch_number(&mut conn, &comparison.count(kind)).await? as u64;
                offset.saturating_sub(count)
            } else {
                0
            };
            for row in &rows {
                changes.push(comparison.read(kind, row)?);
            }
        }
        let _ = conn.close().await;
        Ok(changes)
    }

    async fn content_differs(
        &self,
        session: SessionId,
        base: &Path,
        table: &TableRef,
        columns: &[String],
    ) -> EngineResult<bool> {
        let mut conn = self.open_pair(session, base).await?;
        let name = quote_ident(&table.name);
        let fields: Vec<String> = columns
            .iter()
            .map(|column| {
                let column = quote_ident(column);
                format!("typeof({column}), {column} COLLATE BINARY")
            })
            .collect();
        // Repeated rows are counted: `EXCEPT` alone ignores them.
        let rows = |database: &str| {
            if fields.is_empty() {
                return format!("SELECT count(*) FROM {database}.{name}");
            }
            let ranks: Vec<String> = (1..=fields.len() * 2)
                .map(|rank| rank.to_string())
                .collect();
            format!(
                "SELECT {}, count(*) FROM {database}.{name} GROUP BY {}",
                fields.join(", "),
                ranks.join(", ")
            )
        };
        let (work, base) = (rows("main"), rows(BASE));
        let sql = format!(
            "SELECT EXISTS (SELECT * FROM ({work}) EXCEPT SELECT * FROM ({base})) \
             OR EXISTS (SELECT * FROM ({base}) EXCEPT SELECT * FROM ({work}))"
        );
        let differs = fetch_number(&mut conn, &sql).await? != 0;
        let _ = conn.close().await;
        Ok(differs)
    }

    /// SQLite accepts empty values in a primary key, any number of times.
    async fn has_empty_key(
        &self,
        session: SessionId,
        base: Option<&Path>,
        table: &TableRef,
        key: &[String],
    ) -> EngineResult<bool> {
        let mut conn = open(&self.database_path(session).await?, false).await?;
        let mut databases = vec!["main"];
        if let Some(base) = base {
            attach(&mut conn, base, BASE).await?;
            databases.push(BASE);
        }
        let empty: Vec<String> = key
            .iter()
            .map(|column| format!("{} IS NULL", quote_ident(column)))
            .collect();
        let exists: Vec<String> = databases
            .iter()
            .map(|database| {
                format!(
                    "EXISTS (SELECT 1 FROM {database}.{} WHERE {})",
                    quote_ident(&table.name),
                    empty.join(" OR ")
                )
            })
            .collect();
        let found = fetch_number(&mut conn, &format!("SELECT {}", exists.join(" OR "))).await?;
        let _ = conn.close().await;
        Ok(found != 0)
    }

    async fn held_contents(
        &self,
        session: SessionId,
        table: &TableRef,
        column: &DiffColumn,
        wanted: &HashSet<String>,
    ) -> EngineResult<HashSet<String>> {
        let mut conn = open(&self.database_path(session).await?, false).await?;
        let sql = format!(
            "SELECT {} FROM main.{}",
            cell_sql(&quote_ident(&column.name)),
            quote_ident(&table.name)
        );
        let mut held = HashSet::new();
        {
            let mut rows = sqlx::query(AssertSqlSafe(sql)).fetch(&mut conn);
            while let Some(row) = rows.try_next().await.map_err(failed)? {
                held.extend(
                    read_cell(&row, 0)?
                        .telling()
                        .filter(|text| wanted.contains(text)),
                );
            }
        }
        let _ = conn.close().await;
        Ok(held)
    }

    async fn referencing_rows(
        &self,
        session: SessionId,
        link: &RowLink,
        keys: &[Vec<Cell>],
    ) -> EngineResult<Vec<(usize, Vec<Cell>)>> {
        let mut conn = open(&self.database_path(session).await?, false).await?;
        let names: Vec<String> = (0..link.parent_key.len())
            .map(|rank| format!("k{rank}"))
            .collect();
        let same_key: Vec<String> = link
            .parent_key
            .iter()
            .zip(&names)
            .map(|(column, name)| format!("p.{} IS q.{name}", quote_ident(&column.name)))
            .collect();
        // The collation is that of the referenced column, on the left.
        let references: Vec<String> = link
            .columns
            .iter()
            .map(|(child, parent)| format!("p.{} = c.{}", quote_ident(parent), quote_ident(child)))
            .collect();
        let fields: Vec<String> = link
            .child_key
            .iter()
            .map(|column| {
                format!(
                    ", {}",
                    cell_sql(&format!("c.{}", quote_ident(&column.name)))
                )
            })
            .collect();
        let mut found = Vec::new();
        for (chunk, wanted) in keys.chunks(KEYS_AT_ONCE).enumerate() {
            let values: Vec<String> = wanted
                .iter()
                .enumerate()
                .map(|(rank, cells)| {
                    let cells: Vec<String> = cells.iter().map(literal).collect();
                    format!("({}, {})", chunk * KEYS_AT_ONCE + rank, cells.join(", "))
                })
                .collect();
            let sql = format!(
                "WITH q(rank, {}) AS (VALUES {}) SELECT DISTINCT q.rank{} \
                 FROM q CROSS JOIN main.{} p ON {} CROSS JOIN main.{} c ON {}",
                names.join(", "),
                values.join(", "),
                fields.concat(),
                quote_ident(&link.parent.name),
                same_key.join(" AND "),
                quote_ident(&link.child.name),
                references.join(" AND ")
            );
            for row in &fetch(&mut conn, &sql).await? {
                let rank = get::<i64>(row, 0)? as usize;
                found.push((rank, read_cells(row, 1, link.child_key.len())?));
            }
        }
        let _ = conn.close().await;
        Ok(found)
    }

    async fn read_rows(
        &self,
        session: SessionId,
        table: &TableRef,
        key: &[String],
        columns: &[DiffColumn],
        keys: &[Vec<Cell>],
    ) -> EngineResult<Vec<Option<Vec<Cell>>>> {
        let mut conn = open(&self.database_path(session).await?, false).await?;
        execute(&mut conn, "BEGIN").await?;
        let fields: Vec<String> = columns
            .iter()
            .map(|column| cell_sql(&format!("t.{}", quote_ident(&column.name))))
            .collect();
        let names: Vec<String> = (0..key.len()).map(|rank| format!("k{rank}")).collect();
        let same_key: Vec<String> = key
            .iter()
            .zip(&names)
            .map(|(column, name)| format!("t.{} IS q.{name}", quote_ident(column)))
            .collect();
        let mut found = vec![None; keys.len()];
        for (chunk, wanted) in keys.chunks(KEYS_AT_ONCE).enumerate() {
            let values: Vec<String> = wanted
                .iter()
                .enumerate()
                .map(|(rank, cells)| {
                    let cells: Vec<String> = cells.iter().map(literal).collect();
                    format!("({}, {})", chunk * KEYS_AT_ONCE + rank, cells.join(", "))
                })
                .collect();
            let sql = format!(
                "WITH q(rank, {}) AS (VALUES {}) SELECT q.rank{}{} FROM q CROSS JOIN main.{} t ON {}",
                names.join(", "),
                values.join(", "),
                if fields.is_empty() { "" } else { ", " },
                fields.join(", "),
                quote_ident(&table.name),
                same_key.join(" AND ")
            );
            for row in &fetch(&mut conn, &sql).await? {
                let rank = get::<i64>(row, 0)? as usize;
                found[rank] = Some(read_cells(row, 1, columns.len())?);
            }
        }
        let _ = conn.close().await;
        Ok(found)
    }

    fn literal(&self, cell: &Cell, _data_type: &str) -> Option<String> {
        Some(literal(cell))
    }

    fn quote_table(&self, table: &TableRef) -> String {
        quote_ident(&table.name)
    }
}

#[cfg(test)]
#[path = "sqlite_tests.rs"]
mod tests;
