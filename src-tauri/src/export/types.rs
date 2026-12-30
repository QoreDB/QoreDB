// SPDX-License-Identifier: Apache-2.0

use serde::{Deserialize, Serialize};

use crate::engine::types::{Namespace, TableQueryOptions};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Csv,
    Json,
    SqlInsert,
    Html,
    Xlsx,
    Parquet,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportConfig {
    pub query: String,
    pub namespace: Option<Namespace>,
    pub output_path: String,
    pub format: ExportFormat,
    pub table_name: Option<String>,
    pub include_headers: bool,
    pub batch_size: Option<u32>,
    pub limit: Option<u64>,
    /// Read in place of `query`, for the rows that a grid shows.
    #[serde(default)]
    pub table_view: Option<TableView>,
}

/// A table under the filters, the search and the order of its grid.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableView {
    pub table: String,
    pub options: TableQueryOptions,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportState {
    Pending,
    Running,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportProgress {
    pub export_id: String,
    pub state: ExportState,
    pub rows_exported: u64,
    pub bytes_written: u64,
    pub elapsed_ms: u64,
    pub rows_per_second: Option<f64>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ExportStartResponse {
    pub export_id: String,
}

#[derive(Debug, Serialize)]
pub struct ExportCancelResponse {
    pub success: bool,
    pub export_id: String,
    pub error: Option<String>,
}
