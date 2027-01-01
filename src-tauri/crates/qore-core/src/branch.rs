// SPDX-License-Identifier: Apache-2.0

//! What an engine provides so that a database can have local branches: a masked
//! copy, and the comparison of two copies.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::EngineResult;
use crate::substitution::Substitution;
use crate::types::{Namespace, SessionId};

/// Connection option, set to `1` by the backend: opens a database file without
/// touching it. SQLite otherwise switches the file to WAL when it opens it.
pub const UNTOUCHED_FILE_OPTION: &str = "qoredb_untouched_file";

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TableRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct BranchTable {
    pub table: TableRef,
    pub namespace: Namespace,
    /// Backed by a module: a full-text index, a spatial one.
    pub is_virtual: bool,
}

/// One value, exactly as the engine holds it. Decoded for display, a value may
/// lose digits or its type; a comparison or a script cannot afford that.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum Cell {
    Null,
    Number(String),
    /// Also any type without a kind of its own, in the engine's notation.
    Text(String),
    /// Hexadecimal.
    Blob(String),
    /// Hexadecimal bytes of a text that is not valid UTF-8 or that contains a
    /// null character.
    RawText(String),
}

/// Shorter contents are equal by chance.
const TELLING_LENGTH: usize = 3;

impl Cell {
    /// Its content in a form that columns of different types share: `1.50` and
    /// `1.5` are one number. `None` when it is too short to tell where it comes
    /// from, or when it is not written as text.
    pub fn telling(&self) -> Option<String> {
        let text = match self {
            Cell::Text(text) => text.as_str(),
            Cell::Number(text) if text.contains('.') && !text.contains(['e', 'E']) => {
                text.trim_end_matches('0').trim_end_matches('.')
            }
            Cell::Number(text) => text.as_str(),
            Cell::Null | Cell::Blob(_) | Cell::RawText(_) => return None,
        };
        (text.trim_start_matches('-').len() >= TELLING_LENGTH).then(|| text.to_string())
    }
}

/// How a masked column is replaced, from its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskKind {
    /// The engine types values and not columns.
    Dynamic,
    Text,
    Integer,
    Decimal,
    Float,
    Date,
    Timestamp,
    Uuid,
    Json,
    Blob,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskStrategy {
    Substitute,
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnMask {
    pub table: TableRef,
    pub column: String,
    pub strategy: MaskStrategy,
    /// Shared by the columns that reference one another.
    pub group: String,
    /// Largest integer that every column of the group can hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

pub struct CopyRequest {
    /// Must not exist yet. The engine may leave temporary files beside it, that
    /// the caller deletes.
    pub target: std::path::PathBuf,
    pub masks: Vec<ColumnMask>,
    pub substitution: Substitution,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyProgress {
    pub table: String,
    pub done: usize,
    pub total: usize,
}

/// Follows a copy, and may ask it to stop.
pub trait CopyObserver: Send + Sync {
    fn progress(&self, progress: CopyProgress);
    fn cancelled(&self) -> bool;
}

/// Something of the source that the copy does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedObject {
    pub kind: String,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CopyReport {
    pub tables: usize,
    pub rows: u64,
    pub skipped: Vec<SkippedObject>,
    /// Masked columns left empty, because a check refused their substitutes.
    pub nulled: Vec<(TableRef, String)>,
}

#[derive(Debug, Clone)]
pub struct DiffColumn {
    pub name: String,
    pub data_type: String,
    /// Absent from the older copy: compared with the default of the column.
    pub added: bool,
    /// SQL literal, when the default is one.
    pub default_literal: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiffRequest {
    pub table: TableRef,
    /// Absent from the older copy: every row is an insertion.
    pub added: bool,
    pub key: Vec<String>,
    pub columns: Vec<DiffColumn>,
    /// Names of the masked columns among `columns`.
    pub masked: Vec<String>,
}

/// A foreign key, seen from the rows that it references.
#[derive(Debug, Clone)]
pub struct RowLink {
    pub parent: TableRef,
    pub parent_key: Vec<DiffColumn>,
    pub child: TableRef,
    /// Empty when the rows of the child need not be told apart.
    pub child_key: Vec<DiffColumn>,
    /// Columns of the child, each with the one that it references.
    pub columns: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RowChangeKind {
    Inserted,
    Updated,
    Deleted,
}

/// Cells follow the order of `DiffRequest::columns`.
#[derive(Debug, Clone)]
pub struct RowChange {
    pub kind: RowChangeKind,
    pub key: Vec<Cell>,
    pub before: Option<Vec<Cell>>,
    pub after: Option<Vec<Cell>>,
    /// Masked columns, by rank, whose new value is one of the substitutes that
    /// the column held when the branch was created.
    pub substitutes: Vec<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeCounts {
    pub inserted: u64,
    pub updated: u64,
    pub deleted: u64,
}

impl ChangeCounts {
    pub fn total(&self) -> u64 {
        self.inserted + self.updated + self.deleted
    }
}

/// Implemented by the engines whose databases can be copied to a local file.
/// Every path is that of a file which no other session has open for writing.
#[async_trait]
pub trait BranchEngine: Send + Sync {
    /// Writes a consistent copy of the database of `session`. Values are masked
    /// before they are written: the originals never reach the copy. The source
    /// is only read. On error, the caller deletes what was written.
    async fn copy_database(
        &self,
        session: SessionId,
        request: CopyRequest,
        observer: Arc<dyn CopyObserver>,
    ) -> EngineResult<CopyReport>;

    /// Tables of the database file alone: neither the storage of the virtual
    /// ones, nor those of another database attached to the session.
    async fn list_tables(&self, session: SessionId) -> EngineResult<Vec<BranchTable>>;

    /// `None` when a column of that type cannot be given a substitute.
    fn mask_kind(&self, data_type: &str) -> Option<MaskKind>;

    /// Largest integer of a column of that type, when it has a limit.
    fn integer_limit(&self, data_type: &str) -> Option<u64>;

    /// Rows of the database of `session` that differ from the older copy `base`.
    async fn count_changes(
        &self,
        session: SessionId,
        base: &Path,
        request: &DiffRequest,
    ) -> EngineResult<ChangeCounts>;

    /// In a stable order: insertions, updates, then deletions, each by key.
    async fn list_changes(
        &self,
        session: SessionId,
        base: &Path,
        request: &DiffRequest,
        offset: u64,
        limit: u64,
    ) -> EngineResult<Vec<RowChange>>;

    /// For a table without a key: whether its content is the same.
    async fn content_differs(
        &self,
        session: SessionId,
        base: &Path,
        table: &TableRef,
        columns: &[String],
    ) -> EngineResult<bool>;

    /// Whether a row of the database, or of `base`, has an empty column in its
    /// key. Most engines refuse one.
    async fn has_empty_key(
        &self,
        session: SessionId,
        base: Option<&Path>,
        table: &TableRef,
        key: &[String],
    ) -> EngineResult<bool> {
        let _ = (session, base, table, key);
        Ok(false)
    }

    /// Those of `wanted` that a column holds, as [`Cell::telling`] writes them.
    async fn held_contents(
        &self,
        session: SessionId,
        table: &TableRef,
        column: &DiffColumn,
        wanted: &HashSet<String>,
    ) -> EngineResult<HashSet<String>>;

    /// The rows that reference those with these keys: for each, the rank of the
    /// key that it depends on, then its own key.
    async fn referencing_rows(
        &self,
        session: SessionId,
        link: &RowLink,
        keys: &[Vec<Cell>],
    ) -> EngineResult<Vec<(usize, Vec<Cell>)>>;

    /// The rows with these keys, in the same order.
    async fn read_rows(
        &self,
        session: SessionId,
        table: &TableRef,
        key: &[String],
        columns: &[DiffColumn],
        keys: &[Vec<Cell>],
    ) -> EngineResult<Vec<Option<Vec<Cell>>>>;

    /// SQL that gives this exact value to a column of that type, `None` when
    /// the engine cannot write it.
    fn literal(&self, cell: &Cell, data_type: &str) -> Option<String>;

    /// Condition that only the row with this value in a column of its key meets.
    /// Both are written in SQL.
    fn key_condition(&self, column: &str, literal: &str, data_type: &str) -> String {
        let _ = data_type;
        format!("{column} = {literal}")
    }

    fn quote_table(&self, table: &TableRef) -> String;
}
