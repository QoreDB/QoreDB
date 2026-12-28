// SPDX-License-Identifier: Apache-2.0

//! What an engine provides so that a database can have local branches: a masked
//! copy, and the comparison of two copies.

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
    /// Must not exist yet.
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

    fn quote_table(&self, table: &TableRef) -> String;
}
