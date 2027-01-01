// SPDX-License-Identifier: Apache-2.0

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tokio::fs::File;
use tokio::io::BufWriter;

use crate::engine::types::{ColumnInfo, Row, Value, distinct_names};
use crate::export::writers::ExportWriter;
use crate::export::writers::counting::CountingWriter;

pub struct JsonWriter {
    writer: CountingWriter,
    started: bool,
    rows_written: u64,
    scratch: Vec<u8>,
    names: Vec<String>,
}

impl JsonWriter {
    pub fn new(writer: BufWriter<File>) -> Self {
        Self {
            writer: CountingWriter::new(writer),
            started: false,
            rows_written: 0,
            scratch: Vec::with_capacity(1024),
            names: Vec::new(),
        }
    }

    async fn ensure_started(&mut self) -> Result<(), String> {
        if !self.started {
            self.writer.write_bytes(b"[\n").await?;
            self.started = true;
        }
        Ok(())
    }

    fn value_to_json(value: &Value) -> serde_json::Value {
        match value {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(i) => serde_json::Value::Number((*i).into()),
            Value::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or_else(|| serde_json::Value::String(f.to_string())),
            Value::Text(s) => serde_json::Value::String(s.clone()),
            Value::Bytes(b) => serde_json::Value::String(STANDARD.encode(b)),
            Value::Json(j) => j.clone(),
            Value::Array(arr) => {
                serde_json::Value::Array(arr.iter().map(Self::value_to_json).collect())
            }
        }
    }
}

#[async_trait::async_trait]
impl ExportWriter for JsonWriter {
    async fn write_header(&mut self, columns: &[ColumnInfo]) -> Result<(), String> {
        self.names = distinct_names(columns);
        self.ensure_started().await
    }

    async fn write_row(&mut self, columns: &[ColumnInfo], row: &Row) -> Result<(), String> {
        self.ensure_started().await?;

        if self.names.len() != columns.len() {
            self.names = distinct_names(columns);
        }
        let mut obj = serde_json::Map::with_capacity(columns.len());
        for (idx, name) in self.names.iter().enumerate() {
            let value = row.values.get(idx).unwrap_or(&Value::Null);
            obj.insert(name.clone(), Self::value_to_json(value));
        }

        let json = serde_json::Value::Object(obj);

        if self.rows_written > 0 {
            self.writer.write_bytes(b",\n").await?;
        }

        self.scratch.clear();
        serde_json::to_writer(&mut self.scratch, &json).map_err(|e| e.to_string())?;
        self.writer.write_bytes(&self.scratch).await?;

        self.rows_written += 1;
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), String> {
        self.writer.flush().await
    }

    async fn finish(&mut self) -> Result<(), String> {
        if !self.started {
            self.writer.write_bytes(b"[]\n").await?;
            return self.flush().await;
        }

        if self.rows_written > 0 {
            self.writer.write_bytes(b"\n").await?;
        }
        self.writer.write_bytes(b"]\n").await?;
        self.flush().await
    }

    fn bytes_written(&self) -> u64 {
        self.writer.bytes_written()
    }
}
