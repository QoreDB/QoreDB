// SPDX-License-Identifier: Apache-2.0

//! DuckDB locks its files per process: the copy goes through the open session,
//! which attaches the new file. `COPY FROM DATABASE` only brings the schema: it
//! fills the tables in an order that breaks foreign keys.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use duckdb::Connection;
use duckdb::types::Value as DuckValue;

use super::compare::{ChangeRow, Comparison, Syntax};
use super::{
    CANCELLED, CHANGE_KINDS, OTHER_DATABASES, TRANSACTION_OPEN, mask_of, mask_refused, quote_ident,
    quote_text, substituted_groups,
};
use crate::create_table_sql;
use crate::drivers::duckdb::{DuckDbDriver, DuckDbSession};
use qore_core::branch::{
    BranchEngine, BranchTable, Cell, ChangeCounts, CopyObserver, CopyProgress, CopyReport,
    CopyRequest, DiffColumn, DiffRequest, MaskKind, MaskStrategy, RowChange, RowLink, TableRef,
};
use qore_core::error::{EngineError, EngineResult};
use qore_core::types::{Namespace, SessionId};

const COPY: &str = "__qoredb_copy";
const BASE: &str = "__qoredb_base";
/// In memory: holds the substitutes while the tables are filled.
const MASKS: &str = "__qoredb_masks";
const VALUES_AT_ONCE: usize = 50_000;
const KEYS_AT_ONCE: usize = 500;
const CANCEL_POLL: Duration = Duration::from_millis(200);

type Outcome<T> = Result<T, duckdb::Error>;

/// Its messages quote the values that a constraint refused.
fn failed(error: duckdb::Error) -> EngineError {
    let message = error.to_string();
    if message.contains("Constraint Error") {
        return EngineError::execution_error("A constraint refused a row");
    }
    EngineError::execution_error(message)
}

fn rows<T>(
    conn: &Connection,
    sql: &str,
    read: impl FnMut(&duckdb::Row<'_>) -> Outcome<T>,
) -> EngineResult<Vec<T>> {
    let mut statement = conn.prepare(sql).map_err(failed)?;
    let rows = statement.query_map([], read).map_err(failed)?;
    rows.collect::<Outcome<Vec<T>>>().map_err(failed)
}

fn number(conn: &Connection, sql: &str) -> EngineResult<i64> {
    conn.query_row(sql, [], |row| row.get(0)).map_err(failed)
}

fn execute(conn: &Connection, sql: &str) -> EngineResult<()> {
    conn.execute_batch(sql).map_err(failed)
}

/// The database of the session among those that a user may have attached to it.
fn main_database(conn: &Connection, path: &str) -> EngineResult<String> {
    let resolve = |path: &str| std::fs::canonicalize(path).ok();
    let expected = resolve(path);
    let known = rows(
        conn,
        "SELECT database_name, path FROM duckdb_databases() WHERE path IS NOT NULL",
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    known
        .into_iter()
        .find(|(_, path)| expected.is_some() && resolve(path) == expected)
        .map(|(name, _)| name)
        .ok_or_else(|| EngineError::not_supported("A database in memory has no local branches"))
}

fn attach_base(conn: &Connection, path: &Path) -> EngineResult<()> {
    let path = path
        .to_str()
        .ok_or_else(|| EngineError::validation("The path of the branch is not valid Unicode"))?;
    // Left there if the process stopped responding half-way.
    detach(conn, BASE);
    execute(
        conn,
        &format!("ATTACH {} AS {BASE} (READ_ONLY)", quote_text(path)),
    )
}

fn detach(conn: &Connection, name: &str) {
    let _ = conn.execute_batch(&format!("DETACH DATABASE IF EXISTS {name}"));
}

fn base_type(data_type: &str) -> &str {
    data_type.split('(').next().unwrap_or(data_type).trim()
}

fn is_nested(data_type: &str) -> bool {
    data_type.ends_with(']')
}

fn is_text(data_type: &str) -> bool {
    !is_nested(data_type) && matches!(base_type(data_type), "VARCHAR" | "JSON")
}

fn is_number(data_type: &str) -> bool {
    matches!(
        DuckDbSyntax::kind(data_type),
        Some(MaskKind::Integer | MaskKind::Decimal | MaskKind::Float)
    )
}

/// Written with the functions of the core only: the application is built without
/// the JSON and ICU extensions, which DuckDB would try to download.
struct DuckDbSyntax;

impl DuckDbSyntax {
    fn kind(data_type: &str) -> Option<MaskKind> {
        if is_nested(data_type) {
            return None;
        }
        Some(match base_type(data_type) {
            "VARCHAR" => MaskKind::Text,
            "JSON" => MaskKind::Json,
            "TINYINT" | "SMALLINT" | "INTEGER" | "BIGINT" | "HUGEINT" | "UTINYINT"
            | "USMALLINT" | "UINTEGER" | "UBIGINT" | "UHUGEINT" => MaskKind::Integer,
            "DECIMAL" => MaskKind::Decimal,
            "FLOAT" | "DOUBLE" => MaskKind::Float,
            "DATE" => MaskKind::Date,
            "TIMESTAMP"
            | "TIMESTAMP_S"
            | "TIMESTAMP_MS"
            | "TIMESTAMP_NS"
            | "TIMESTAMP WITH TIME ZONE" => MaskKind::Timestamp,
            "UUID" => MaskKind::Uuid,
            "BLOB" => MaskKind::Blob,
            _ => return None,
        })
    }
}

impl Syntax for DuckDbSyntax {
    fn cell(&self, value: &str, data_type: &str) -> String {
        match data_type {
            "BLOB" => format!("lower(hex({value}))"),
            // The text of an instant otherwise depends on the session. `AT TIME
            // ZONE` belongs to an extension.
            "TIMESTAMP WITH TIME ZONE" => format!(
                "CASE WHEN isfinite({value}) \
                 THEN CAST(make_timestamp(epoch_us({value})) AS VARCHAR) || '+00' \
                 ELSE CAST({value} AS VARCHAR) END"
            ),
            _ => format!("CAST({value} AS VARCHAR)"),
        }
    }

    /// With a collation, a primary key accepts `a` and `A`, which `=` then holds
    /// as one.
    fn same_key(&self, left: &str, right: &str, data_type: &str) -> String {
        if is_text(data_type) {
            format!(
                "{left} = {right} AND \
                 encode(CAST({left} AS VARCHAR)) = encode(CAST({right} AS VARCHAR))"
            )
        } else {
            format!("{left} = {right}")
        }
    }

    /// A collation may hold `a` and `A` as equal.
    fn differs(&self, left: &str, right: &str, data_type: &str) -> String {
        if is_text(data_type) {
            // Without its extension, JSON does not become text on its own.
            format!(
                "encode(CAST({left} AS VARCHAR)) IS DISTINCT FROM encode(CAST({right} AS VARCHAR))"
            )
        } else {
            format!("{left} IS DISTINCT FROM {right}")
        }
    }

    fn differs_from_default(&self, value: &str, default: &str) -> String {
        format!("{value} IS DISTINCT FROM ({default})")
    }

    fn join(&self) -> &'static str {
        "JOIN"
    }
}

fn read_cell(row: &duckdb::Row<'_>, index: usize, data_type: &str) -> EngineResult<Cell> {
    let text: Option<String> = row.get(index).map_err(failed)?;
    Ok(match text {
        None => Cell::Null,
        Some(text) if data_type == "BLOB" => Cell::Blob(text),
        Some(text) if is_number(data_type) => Cell::Number(text),
        Some(text) => Cell::Text(text),
    })
}

impl ChangeRow for &duckdb::Row<'_> {
    fn cell(&self, index: usize, data_type: &str) -> EngineResult<Cell> {
        read_cell(self, index, data_type)
    }

    fn flag(&self, index: usize) -> EngineResult<bool> {
        Ok(self.get::<_, i64>(index).map_err(failed)? != 0)
    }
}

fn literal(cell: &Cell, data_type: &str) -> Option<String> {
    // Its text does not tell which member of the union holds the value.
    if data_type.contains("UNION(") {
        return None;
    }
    // A null character ends a statement.
    let quoted = |text: &str| {
        let parts: Vec<String> = text.split('\0').map(quote_text).collect();
        match parts.len() {
            1 => parts[0].clone(),
            _ => format!("({})", parts.join(" || chr(0) || ")),
        }
    };
    Some(match cell {
        Cell::Null => "NULL".to_string(),
        Cell::Number(text)
            if matches!(
                DuckDbSyntax::kind(data_type),
                Some(MaskKind::Integer | MaskKind::Decimal)
            ) =>
        {
            text.clone()
        }
        Cell::Text(text) if data_type == "VARCHAR" => quoted(text),
        Cell::Number(text) | Cell::Text(text) => {
            format!("CAST({} AS {data_type})", quoted(text))
        }
        Cell::Blob(hex) | Cell::RawText(hex) => format!("unhex('{hex}')"),
    })
}

struct SourceColumn {
    name: String,
    data_type: String,
    nullable: bool,
}

struct SourceTable {
    reference: TableRef,
    columns: Vec<SourceColumn>,
    /// Columns that reference this same table, with those they reference.
    self_references: Vec<(Vec<String>, Vec<String>)>,
    parents: HashSet<TableRef>,
}

fn qualified(database: &str, table: &TableRef) -> String {
    format!(
        "{}.{}.{}",
        quote_ident(database),
        quote_ident(table.schema.as_deref().unwrap_or("main")),
        quote_ident(&table.name)
    )
}

/// Tables of the source, each after those that it references.
fn source_tables(conn: &Connection, database: &str) -> EngineResult<Vec<SourceTable>> {
    let filter = format!("database_name = {}", quote_text(database));
    let reference = |row: &duckdb::Row<'_>| -> Outcome<TableRef> {
        Ok(TableRef {
            schema: Some(row.get(0)?),
            name: row.get(1)?,
        })
    };
    let found = rows(
        conn,
        &format!(
            "SELECT schema_name, table_name, sql FROM duckdb_tables() \
             WHERE {filter} AND NOT internal ORDER BY table_oid"
        ),
        |row| Ok((reference(row)?, row.get::<_, Option<String>>(2)?)),
    )?;
    let mut columns: HashMap<TableRef, Vec<SourceColumn>> = HashMap::new();
    for (table, column) in rows(
        conn,
        &format!(
            "SELECT schema_name, table_name, column_name, data_type, is_nullable \
             FROM duckdb_columns() WHERE {filter} AND NOT internal ORDER BY column_index"
        ),
        |row| {
            Ok((
                reference(row)?,
                SourceColumn {
                    name: row.get(2)?,
                    data_type: row.get(3)?,
                    nullable: row.get(4)?,
                },
            ))
        },
    )? {
        columns.entry(table).or_default().push(column);
    }
    let references = rows(
        conn,
        &format!(
            "SELECT schema_name, table_name, referenced_table, \
             constraint_column_names, referenced_column_names \
             FROM duckdb_constraints() WHERE {filter} AND constraint_type = 'FOREIGN KEY'"
        ),
        |row| {
            let list = |index| -> Outcome<Vec<String>> {
                let DuckValue::List(names) = row.get(index)? else {
                    return Ok(Vec::new());
                };
                Ok(names
                    .into_iter()
                    .filter_map(|name| match name {
                        DuckValue::Text(name) => Some(name),
                        _ => None,
                    })
                    .collect())
            };
            Ok((
                reference(row)?,
                row.get::<_, String>(2)?,
                list(3)?,
                list(4)?,
            ))
        },
    )?;

    let mut waiting: Vec<SourceTable> = found
        .into_iter()
        .map(|(reference, sql)| {
            let generated: HashSet<String> = sql
                .as_deref()
                .and_then(create_table_sql::parse)
                .map(|table| table.columns)
                .unwrap_or_default()
                .into_iter()
                .filter(|column| column.generated.is_some())
                .map(|column| column.name)
                .collect();
            let mut table = SourceTable {
                columns: columns.remove(&reference).unwrap_or_default(),
                self_references: Vec::new(),
                parents: HashSet::new(),
                reference,
            };
            table
                .columns
                .retain(|column| !generated.contains(&column.name));
            for (from, to, own, target) in &references {
                if *from != table.reference {
                    continue;
                }
                // A foreign key never leaves its schema.
                if *to == table.reference.name {
                    table.self_references.push((own.clone(), target.clone()));
                } else {
                    table.parents.insert(TableRef {
                        schema: table.reference.schema.clone(),
                        name: to.clone(),
                    });
                }
            }
            table
        })
        .collect();

    let mut placed: HashSet<TableRef> = HashSet::new();
    let mut ordered = Vec::with_capacity(waiting.len());
    while !waiting.is_empty() {
        let ready = waiting
            .iter()
            .position(|table| table.parents.is_subset(&placed))
            // The engine has no way to declare a cycle between two tables.
            .unwrap_or(0);
        let table = waiting.remove(ready);
        placed.insert(table.reference.clone());
        ordered.push(table);
    }
    Ok(ordered)
}

struct Copy<'a> {
    conn: &'a Connection,
    source: String,
    request: &'a CopyRequest,
    groups: Vec<String>,
    observer: &'a dyn CopyObserver,
    report: CopyReport,
}

impl Copy<'_> {
    fn check_cancelled(&self) -> EngineResult<()> {
        if self.observer.cancelled() {
            return Err(EngineError::validation(CANCELLED));
        }
        Ok(())
    }

    /// Computes the substitutes of every distinct value of a group.
    fn prepare_group(&self, rank: usize, tables: &[SourceTable]) -> EngineResult<()> {
        let groups = substituted_groups(&self.request.masks);
        let group = &groups[rank];
        let mask = self.request.substitution.group(group.name, group.limit);
        let mut data_type = "VARCHAR";
        let mut selects = Vec::new();
        for (table, name) in &group.columns {
            let column = tables
                .iter()
                .find(|known| known.reference == **table)
                .and_then(|known| known.columns.iter().find(|column| column.name == *name))
                .ok_or_else(|| {
                    EngineError::validation(format!("Unknown column {}.{name}", table.name))
                })?;
            data_type = &column.data_type;
            let value = quote_ident(name);
            selects.push(format!(
                "SELECT encode({}) AS old FROM {} WHERE {value} IS NOT NULL",
                DuckDbSyntax.cell(&value, data_type),
                qualified(&self.source, table)
            ));
        }
        let kind = DuckDbSyntax::kind(data_type).ok_or_else(|| {
            EngineError::validation(format!("No substitute for the type {data_type}"))
        })?;
        execute(
            self.conn,
            &format!(
                "CREATE TABLE {MASKS}.old_{rank} AS SELECT row_number() OVER () AS id, old \
                 FROM (SELECT DISTINCT old FROM ({})); \
                 CREATE TABLE {MASKS}.new_{rank}(id BIGINT, new VARCHAR);",
                selects.join(" UNION ALL ")
            ),
        )?;
        let total = number(
            self.conn,
            &format!("SELECT count(*) FROM {MASKS}.old_{rank}"),
        )?;
        let mut first = 1i64;
        while first <= total {
            self.check_cancelled()?;
            let last = first + VALUES_AT_ONCE as i64;
            let page = rows(
                self.conn,
                &format!(
                    "SELECT id, decode(old) FROM {MASKS}.old_{rank} \
                     WHERE id >= {first} AND id < {last}"
                ),
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?;
            let mut appender = self
                .conn
                .appender_to_catalog_and_db(&format!("new_{rank}"), MASKS, "main")
                .map_err(failed)?;
            for (id, old) in page {
                let old = match kind {
                    MaskKind::Blob => Cell::Blob(old),
                    MaskKind::Integer | MaskKind::Decimal | MaskKind::Float => Cell::Number(old),
                    _ => Cell::Text(old),
                };
                let (Cell::Text(new) | Cell::Number(new) | Cell::Blob(new)) =
                    mask.apply(kind, &old)
                else {
                    continue;
                };
                appender
                    .append_row(duckdb::params![id, new])
                    .map_err(failed)?;
            }
            appender.flush().map_err(failed)?;
            first = last;
        }
        execute(
            self.conn,
            &format!(
                "CREATE TABLE {MASKS}.map_{rank} AS SELECT o.old, n.new \
                 FROM {MASKS}.old_{rank} o JOIN {MASKS}.new_{rank} n USING (id); \
                 DROP TABLE {MASKS}.old_{rank}; DROP TABLE {MASKS}.new_{rank};"
            ),
        )
    }

    /// Same recourse as for SQLite when a check refuses the substitutes.
    fn fill(&mut self, table: &SourceTable) -> EngineResult<()> {
        let masked: Vec<(&SourceColumn, MaskStrategy)> = table
            .columns
            .iter()
            .filter_map(|column| {
                mask_of(&self.request.masks, &table.reference, &column.name)
                    .map(|mask| (column, mask.strategy))
            })
            .collect();
        let optional: Vec<&str> = masked
            .iter()
            .filter(|(column, strategy)| column.nullable && *strategy == MaskStrategy::Substitute)
            .map(|(column, _)| column.name.as_str())
            .collect();
        let mut attempts: Vec<Vec<&str>> = vec![Vec::new()];
        attempts.extend(optional.iter().map(|column| vec![*column]));
        if optional.len() > 1 {
            attempts.push(optional.clone());
        }

        let levels = self.prepare_levels(table)?;
        for nulled in attempts {
            match self.insert(table, &nulled, levels) {
                Ok(rows) => {
                    self.report.rows += rows;
                    self.report.nulled.extend(
                        nulled
                            .iter()
                            .map(|column| (table.reference.clone(), column.to_string())),
                    );
                    return Ok(());
                }
                Err(error)
                    if !masked.is_empty()
                        && error.to_string().contains("CHECK constraint failed") => {}
                Err(error) => return Err(failed(error)),
            }
        }
        let names: Vec<&str> = masked
            .iter()
            .map(|(column, _)| column.name.as_str())
            .collect();
        Err(mask_refused(
            &table.reference,
            &names,
            "a check refuses the substitutes",
        ))
    }

    /// A row that references another one of its table comes after it. Returns
    /// the number of passes, `None` when the table does not reference itself.
    fn prepare_levels(&self, table: &SourceTable) -> EngineResult<Option<i64>> {
        if table.self_references.is_empty() {
            return Ok(None);
        }
        let source = qualified(&self.source, &table.reference);
        let ready: Vec<String> = table
            .self_references
            .iter()
            .map(|(own, target)| {
                let missing: Vec<String> = own
                    .iter()
                    .map(|column| format!("s.{} IS NULL", quote_ident(column)))
                    .collect();
                let same: Vec<String> = own
                    .iter()
                    .zip(target)
                    .map(|(own, target)| {
                        format!("p.{} = s.{}", quote_ident(target), quote_ident(own))
                    })
                    .collect();
                format!(
                    "({} OR EXISTS (SELECT 1 FROM {source} p JOIN {MASKS}.levels l \
                     ON l.id = p.rowid WHERE {}))",
                    missing.join(" OR "),
                    same.join(" AND ")
                )
            })
            .collect();
        execute(
            self.conn,
            &format!("CREATE OR REPLACE TABLE {MASKS}.levels(id BIGINT, level BIGINT)"),
        )?;
        let total = number(self.conn, &format!("SELECT count(*) FROM {source}"))?;
        let (mut placed, mut level) = (0, 0);
        while placed < total {
            self.check_cancelled()?;
            execute(
                self.conn,
                &format!(
                    "INSERT INTO {MASKS}.levels SELECT s.rowid, {level} FROM {source} s \
                     WHERE s.rowid NOT IN (SELECT id FROM {MASKS}.levels) AND {}",
                    ready.join(" AND ")
                ),
            )?;
            let now = number(self.conn, &format!("SELECT count(*) FROM {MASKS}.levels"))?;
            if now == placed {
                return Err(EngineError::validation(format!(
                    "Rows of {} reference one another in a circle",
                    table.reference.name
                )));
            }
            placed = now;
            level += 1;
        }
        Ok(Some(level))
    }

    fn insert(&self, table: &SourceTable, nulled: &[&str], levels: Option<i64>) -> Outcome<u64> {
        let mut names = Vec::new();
        let mut values = Vec::new();
        let mut joins = String::new();
        for column in &table.columns {
            let name = quote_ident(&column.name);
            values.push(
                match mask_of(&self.request.masks, &table.reference, &column.name) {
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
                        let alias = format!("m{}", names.len());
                        joins.push_str(&format!(
                            " LEFT JOIN {MASKS}.map_{rank} {alias} ON {alias}.old = encode({})",
                            DuckDbSyntax.cell(&format!("s.{name}"), &column.data_type)
                        ));
                        if column.data_type == "BLOB" {
                            format!("unhex({alias}.new)")
                        } else {
                            format!("CAST({alias}.new AS {})", column.data_type)
                        }
                    }
                },
            );
            names.push(name);
        }
        let statement = |level: Option<i64>| {
            let (from, filter) = match level {
                Some(level) => (
                    format!(" JOIN {MASKS}.levels l ON l.id = s.rowid"),
                    format!(" WHERE l.level = {level}"),
                ),
                None => Default::default(),
            };
            // A join gives the rows back in any order.
            let order = if joins.is_empty() && level.is_none() {
                ""
            } else {
                " ORDER BY s.rowid"
            };
            format!(
                "INSERT INTO {}({}) SELECT {} FROM {} s{from}{joins}{filter}{order}",
                qualified(COPY, &table.reference),
                names.join(", "),
                values.join(", "),
                qualified(&self.source, &table.reference),
            )
        };
        match levels {
            None => Ok(self.conn.execute(&statement(None), [])? as u64),
            Some(levels) => (0..levels).try_fold(0, |rows, level| {
                Ok(rows + self.conn.execute(&statement(Some(level)), [])? as u64)
            }),
        }
    }

    fn run(mut self) -> EngineResult<CopyReport> {
        let source = quote_ident(&self.source);
        execute(
            self.conn,
            &format!("COPY FROM DATABASE {source} TO {COPY} (SCHEMA)"),
        )?;
        let tables = source_tables(self.conn, &self.source)?;
        for rank in 0..self.groups.len() {
            self.prepare_group(rank, &tables)?;
        }
        for (done, table) in tables.iter().enumerate() {
            self.check_cancelled()?;
            self.observer.progress(CopyProgress {
                table: table.reference.name.clone(),
                done,
                total: tables.len(),
            });
            self.fill(table)?;
            self.report.tables += 1;
        }
        execute(self.conn, &format!("CHECKPOINT {COPY}"))?;
        Ok(self.report)
    }
}

fn copy(
    conn: &Connection,
    path: &str,
    request: &CopyRequest,
    observer: &dyn CopyObserver,
) -> EngineResult<CopyReport> {
    let source = main_database(conn, path)?;
    let target = request
        .target
        .to_str()
        .ok_or_else(|| EngineError::validation("The path of the branch is not valid Unicode"))?;
    // The file format of the source: a newer type has no place in an older one.
    let version: Option<String> = conn
        .query_row(
            "SELECT tags['storage_version'] FROM duckdb_databases() WHERE database_name = ?",
            [&source],
            |row| row.get(0),
        )
        .unwrap_or_default();
    let version = version
        .as_deref()
        .and_then(|version| version.split([' ', '+']).next())
        .filter(|version| version.starts_with('v'))
        .map(|version| format!(", STORAGE_VERSION {}", quote_text(version)))
        .unwrap_or_default();
    detach(conn, COPY);
    detach(conn, MASKS);
    // It would otherwise write original values beside the source when it runs
    // out of memory.
    let spill = request.target.with_file_name("spill");
    if let Some(spill) = spill.to_str() {
        execute(conn, &format!("SET temp_directory = {}", quote_text(spill)))?;
    }
    let copied = execute(
        conn,
        &format!(
            "ATTACH {} AS {COPY} (READ_WRITE{version}); ATTACH ':memory:' AS {MASKS} (READ_WRITE);",
            quote_text(target)
        ),
    )
    .and_then(|()| {
        Copy {
            conn,
            source,
            request,
            groups: substituted_groups(&request.masks)
                .iter()
                .map(|group| group.name.to_string())
                .collect(),
            observer,
            report: CopyReport::default(),
        }
        .run()
    });
    detach(conn, MASKS);
    detach(conn, COPY);
    copied
}

/// Rows of `VALUES`, each with its rank.
fn key_values(first: usize, keys: &[Vec<Cell>], types: &[&str]) -> EngineResult<Vec<String>> {
    keys.iter()
        .enumerate()
        .map(|(rank, cells)| {
            let cells: Option<Vec<String>> = cells
                .iter()
                .zip(types)
                .map(|(cell, data_type)| literal(cell, data_type))
                .collect();
            let cells = cells.ok_or_else(|| {
                EngineError::not_supported("This type of key cannot be looked up")
            })?;
            Ok(format!("({}, {})", first + rank, cells.join(", ")))
        })
        .collect()
}

fn comparison<'a>(request: &'a DiffRequest, database: &str) -> Comparison<'a> {
    Comparison {
        request,
        syntax: &DuckDbSyntax,
        work: qualified(database, &request.table),
        base: qualified(BASE, &request.table),
    }
}

impl DuckDbDriver {
    /// The session has one connection: nothing else runs, nor sees what is
    /// attached, until `work` returns.
    async fn alone<T: Send + 'static>(
        session: &Arc<DuckDbSession>,
        work: impl FnOnce(&Connection, &str) -> EngineResult<T> + Send + 'static,
    ) -> EngineResult<T> {
        let checked = Arc::clone(session);
        Self::with_conn(session, move |conn| {
            // It would see, and hold, rows that may still be cancelled.
            if checked.in_transaction() {
                return Err(EngineError::validation(TRANSACTION_OPEN));
            }
            work(conn, &checked.db_path)
        })
        .await
    }

    async fn with_base<T: Send + 'static>(
        &self,
        session: SessionId,
        base: &Path,
        work: impl FnOnce(&Connection, &str) -> EngineResult<T> + Send + 'static,
    ) -> EngineResult<T> {
        let session = self.get_session(session).await?;
        let base = base.to_path_buf();
        Self::alone(&session, move |conn, path| {
            let database = main_database(conn, path)?;
            attach_base(conn, &base)?;
            let result = work(conn, &database);
            detach(conn, BASE);
            result
        })
        .await
    }
}

#[async_trait]
impl BranchEngine for DuckDbDriver {
    async fn copy_database(
        &self,
        session: SessionId,
        request: CopyRequest,
        observer: Arc<dyn CopyObserver>,
    ) -> EngineResult<CopyReport> {
        let session = self.get_session(session).await?;
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (watched, running) = (Arc::clone(&observer), Arc::clone(&started));
        let work = Self::alone(&session, move |conn, path| {
            running.store(true, std::sync::atomic::Ordering::SeqCst);
            copy(conn, path, &request, watched.as_ref())
        });
        tokio::pin!(work);
        let result = loop {
            tokio::select! {
                result = &mut work => break result,
                () = tokio::time::sleep(CANCEL_POLL) => {
                    // Before that, it is the query of someone else that runs.
                    if observer.cancelled() && started.load(std::sync::atomic::Ordering::SeqCst) {
                        session.interrupt();
                    }
                }
            }
        };
        match result {
            Err(_) if observer.cancelled() => Err(EngineError::validation(CANCELLED)),
            result => result,
        }
    }

    async fn list_tables(&self, session: SessionId) -> EngineResult<Vec<BranchTable>> {
        let session = self.get_session(session).await?;
        Self::alone(&session, |conn, path| {
            let database = main_database(conn, path)?;
            // The driver describes a table by its schema and its name: one of
            // another database would be mistaken for it.
            let attached = "SELECT count(*) FROM duckdb_databases() WHERE NOT internal";
            if number(conn, attached)? > 1 {
                return Err(EngineError::validation(OTHER_DATABASES));
            }
            rows(
                conn,
                &format!(
                    "SELECT schema_name, table_name FROM duckdb_tables() \
                     WHERE database_name = {} AND NOT internal ORDER BY 1, 2",
                    quote_text(&database)
                ),
                |row| {
                    let schema: String = row.get(0)?;
                    Ok(BranchTable {
                        namespace: Namespace::new(&schema),
                        table: TableRef {
                            schema: Some(schema),
                            name: row.get(1)?,
                        },
                        is_virtual: false,
                    })
                },
            )
        })
        .await
    }

    fn mask_kind(&self, data_type: &str) -> Option<MaskKind> {
        DuckDbSyntax::kind(data_type)
    }

    fn integer_limit(&self, data_type: &str) -> Option<u64> {
        Some(match data_type {
            "TINYINT" => i8::MAX as u64,
            "SMALLINT" => i16::MAX as u64,
            "INTEGER" => i32::MAX as u64,
            "BIGINT" => i64::MAX as u64,
            "UTINYINT" => u8::MAX.into(),
            "USMALLINT" => u16::MAX.into(),
            "UINTEGER" => u32::MAX.into(),
            "UBIGINT" => u64::MAX,
            _ => return None,
        })
    }

    async fn count_changes(
        &self,
        session: SessionId,
        base: &Path,
        request: &DiffRequest,
    ) -> EngineResult<ChangeCounts> {
        let request = request.clone();
        self.with_base(session, base, move |conn, database| {
            let comparison = comparison(&request, database);
            let mut counts = [0u64; 3];
            for (count, kind) in counts.iter_mut().zip(CHANGE_KINDS) {
                *count = number(conn, &comparison.count(kind))? as u64;
            }
            let [inserted, updated, deleted] = counts;
            Ok(ChangeCounts {
                inserted,
                updated,
                deleted,
            })
        })
        .await
    }

    async fn list_changes(
        &self,
        session: SessionId,
        base: &Path,
        request: &DiffRequest,
        offset: u64,
        limit: u64,
    ) -> EngineResult<Vec<RowChange>> {
        let request = request.clone();
        self.with_base(session, base, move |conn, database| {
            let comparison = comparison(&request, database);
            let mut changes = Vec::new();
            let mut offset = offset;
            for kind in CHANGE_KINDS {
                let missing = limit.saturating_sub(changes.len() as u64);
                if missing == 0 {
                    break;
                }
                let sql = comparison.select(kind, offset, missing);
                let mut statement = conn.prepare(&sql).map_err(failed)?;
                let mut rows = statement.query([]).map_err(failed)?;
                let before = changes.len();
                while let Some(row) = rows.next().map_err(failed)? {
                    changes.push(comparison.read(kind, &row)?);
                }
                offset = if changes.len() == before && offset > 0 {
                    let count = number(conn, &comparison.count(kind))? as u64;
                    offset.saturating_sub(count)
                } else {
                    0
                };
            }
            Ok(changes)
        })
        .await
    }

    async fn content_differs(
        &self,
        session: SessionId,
        base: &Path,
        table: &TableRef,
        columns: &[String],
    ) -> EngineResult<bool> {
        let table = table.clone();
        let fields: Vec<String> = columns
            .iter()
            .map(|column| format!("encode(CAST({} AS VARCHAR))", quote_ident(column)))
            .collect();
        let fields = if fields.is_empty() {
            "1".to_string()
        } else {
            fields.join(", ")
        };
        self.with_base(session, base, move |conn, database| {
            let (work, base) = (qualified(database, &table), qualified(BASE, &table));
            // `ALL` counts the repeated rows.
            let sql = format!(
                "SELECT CAST(EXISTS (SELECT {fields} FROM {work} EXCEPT ALL SELECT {fields} FROM {base}) \
                 OR EXISTS (SELECT {fields} FROM {base} EXCEPT ALL SELECT {fields} FROM {work}) \
                 AS BIGINT)"
            );
            Ok(number(conn, &sql)? != 0)
        })
        .await
    }

    async fn held_contents(
        &self,
        session: SessionId,
        table: &TableRef,
        column: &DiffColumn,
        wanted: &HashSet<String>,
    ) -> EngineResult<HashSet<String>> {
        let session = self.get_session(session).await?;
        let (table, column, wanted) = (table.clone(), column.clone(), wanted.clone());
        Self::alone(&session, move |conn, path| {
            let sql = format!(
                "SELECT {} FROM {}",
                DuckDbSyntax.cell(&quote_ident(&column.name), &column.data_type),
                qualified(&main_database(conn, path)?, &table)
            );
            let mut statement = conn.prepare(&sql).map_err(failed)?;
            let mut rows = statement.query([]).map_err(failed)?;
            let mut held = HashSet::new();
            while let Some(row) = rows.next().map_err(failed)? {
                held.extend(
                    read_cell(row, 0, &column.data_type)?
                        .telling()
                        .filter(|text| wanted.contains(text)),
                );
            }
            Ok(held)
        })
        .await
    }

    async fn referencing_rows(
        &self,
        session: SessionId,
        link: &RowLink,
        keys: &[Vec<Cell>],
    ) -> EngineResult<Vec<(usize, Vec<Cell>)>> {
        let session = self.get_session(session).await?;
        let (link, keys) = (link.clone(), keys.to_vec());
        Self::alone(&session, move |conn, path| {
            let database = main_database(conn, path)?;
            let types: Vec<&str> = link
                .parent_key
                .iter()
                .map(|column| column.data_type.as_str())
                .collect();
            let names: Vec<String> = (0..types.len()).map(|rank| format!("k{rank}")).collect();
            let same_key: Vec<String> = link
                .parent_key
                .iter()
                .zip(&names)
                .map(|(column, name)| {
                    let value = format!("p.{}", quote_ident(&column.name));
                    DuckDbSyntax.same_key(&value, &format!("q.{name}"), &column.data_type)
                })
                .collect();
            let references: Vec<String> = link
                .columns
                .iter()
                .map(|(child, parent)| {
                    format!("p.{} = c.{}", quote_ident(parent), quote_ident(child))
                })
                .collect();
            let fields: Vec<String> = link
                .child_key
                .iter()
                .map(|column| {
                    let value = format!("c.{}", quote_ident(&column.name));
                    format!(", {}", DuckDbSyntax.cell(&value, &column.data_type))
                })
                .collect();
            let mut found = Vec::new();
            for (chunk, wanted) in keys.chunks(KEYS_AT_ONCE).enumerate() {
                let sql = format!(
                    "SELECT DISTINCT q.rank{} FROM (VALUES {}) q(rank, {}) \
                     JOIN {} p ON {} JOIN {} c ON {}",
                    fields.concat(),
                    key_values(chunk * KEYS_AT_ONCE, wanted, &types)?.join(", "),
                    names.join(", "),
                    qualified(&database, &link.parent),
                    same_key.join(" AND "),
                    qualified(&database, &link.child),
                    references.join(" AND ")
                );
                let mut statement = conn.prepare(&sql).map_err(failed)?;
                let mut rows = statement.query([]).map_err(failed)?;
                while let Some(row) = rows.next().map_err(failed)? {
                    let key = link
                        .child_key
                        .iter()
                        .enumerate()
                        .map(|(index, column)| read_cell(row, index + 1, &column.data_type))
                        .collect::<EngineResult<Vec<Cell>>>()?;
                    found.push((row.get::<_, i64>(0).map_err(failed)? as usize, key));
                }
            }
            Ok(found)
        })
        .await
    }

    async fn read_rows(
        &self,
        session: SessionId,
        table: &TableRef,
        key: &[String],
        columns: &[DiffColumn],
        keys: &[Vec<Cell>],
    ) -> EngineResult<Vec<Option<Vec<Cell>>>> {
        let session = self.get_session(session).await?;
        let (table, key, columns, keys) =
            (table.clone(), key.to_vec(), columns.to_vec(), keys.to_vec());
        Self::alone(&session, move |conn, path| {
            let database = main_database(conn, path)?;
            let fields: Vec<String> = columns
                .iter()
                .map(|column| {
                    let value = format!("t.{}", quote_ident(&column.name));
                    format!(", {}", DuckDbSyntax.cell(&value, &column.data_type))
                })
                .collect();
            let key_types: Vec<&str> = key
                .iter()
                .map(|name| {
                    columns
                        .iter()
                        .find(|column| column.name == *name)
                        .map_or("VARCHAR", |column| column.data_type.as_str())
                })
                .collect();
            let names: Vec<String> = (0..key.len()).map(|rank| format!("k{rank}")).collect();
            let same_key: Vec<String> = key
                .iter()
                .zip(&names)
                .zip(&key_types)
                .map(|((column, name), data_type)| {
                    let column = format!("t.{}", quote_ident(column));
                    DuckDbSyntax.same_key(&column, &format!("q.{name}"), data_type)
                })
                .collect();
            let mut found = vec![None; keys.len()];
            for (chunk, wanted) in keys.chunks(KEYS_AT_ONCE).enumerate() {
                let values = key_values(chunk * KEYS_AT_ONCE, wanted, &key_types)?;
                let sql = format!(
                    "SELECT q.rank{} FROM (VALUES {}) q(rank, {}) JOIN {} t ON {}",
                    fields.concat(),
                    values.join(", "),
                    names.join(", "),
                    qualified(&database, &table),
                    same_key.join(" AND ")
                );
                let mut statement = conn.prepare(&sql).map_err(failed)?;
                let mut rows = statement.query([]).map_err(failed)?;
                while let Some(row) = rows.next().map_err(failed)? {
                    let rank = row.get::<_, i64>(0).map_err(failed)? as usize;
                    let cells = columns
                        .iter()
                        .enumerate()
                        .map(|(index, column)| read_cell(row, index + 1, &column.data_type))
                        .collect::<EngineResult<Vec<Cell>>>()?;
                    found[rank] = Some(cells);
                }
            }
            Ok(found)
        })
        .await
    }

    fn literal(&self, cell: &Cell, data_type: &str) -> Option<String> {
        literal(cell, data_type)
    }

    fn key_condition(&self, column: &str, literal: &str, data_type: &str) -> String {
        DuckDbSyntax.same_key(column, literal, data_type)
    }

    fn quote_table(&self, table: &TableRef) -> String {
        format!(
            "{}.{}",
            quote_ident(table.schema.as_deref().unwrap_or("main")),
            quote_ident(&table.name)
        )
    }
}

#[cfg(test)]
#[path = "duckdb_tests.rs"]
mod tests;
