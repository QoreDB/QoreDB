// SPDX-License-Identifier: BUSL-1.1

use std::sync::Arc;

use arrow::array::{
    ArrayRef, BinaryArray, BooleanArray, Float64Array, Int64Array, NullArray, StringArray,
};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

use crate::engine::types::{ColumnInfo, Row, Value};
use crate::export::writers::ExportWriter;

/// Batch size for writing row groups to Parquet.
const ROW_GROUP_SIZE: usize = 10_000;

pub struct ParquetExportWriter {
    output_path: String,
    schema: Option<Arc<Schema>>,
    columns: Vec<ColumnInfo>,
    buffered_rows: Vec<Vec<Value>>,
    bytes_written: u64,
    writer: Option<ArrowWriter<std::fs::File>>,
}

impl ParquetExportWriter {
    pub fn new(output_path: String) -> Self {
        Self {
            output_path,
            schema: None,
            columns: Vec::new(),
            buffered_rows: Vec::new(),
            bytes_written: 0,
            writer: None,
        }
    }

    fn map_data_type(db_type: &str) -> DataType {
        let lower = db_type.trim().to_ascii_lowercase();
        // Decimal and unsigned values can exceed f64/i64. Drivers preserve
        // these as text; keep that exact representation in the export.
        if lower.contains('[') || lower.contains("array") || lower.contains("unsigned") {
            return DataType::Utf8;
        }
        let base = lower.split(['(', ' ']).next().unwrap_or_default();
        match base {
            "bool" | "boolean" => DataType::Boolean,
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "int2"
            | "int4" | "int8" | "int16" | "int32" | "int64" | "smallserial" | "serial"
            | "bigserial" => DataType::Int64,
            "float" | "float4" | "float8" | "float32" | "float64" | "double" | "real" => {
                DataType::Float64
            }
            "bytea" | "blob" | "tinyblob" | "mediumblob" | "longblob" | "binary" | "varbinary" => {
                DataType::Binary
            }
            _ => DataType::Utf8,
        }
    }

    fn build_schema(columns: &[ColumnInfo]) -> Arc<Schema> {
        let fields: Vec<Field> = columns
            .iter()
            .map(|col| {
                let data_type = if col.masked {
                    DataType::Utf8
                } else {
                    Self::map_data_type(&col.data_type)
                };
                Field::new(col.name.as_str(), data_type, true)
            })
            .collect();
        Arc::new(Schema::new(fields))
    }

    fn flush_buffer(&mut self) -> Result<(), String> {
        if self.buffered_rows.is_empty() {
            return Ok(());
        }

        let schema = self
            .schema
            .as_ref()
            .ok_or_else(|| "Schema not initialized".to_string())?;

        let num_cols = schema.fields().len();
        let mut arrays: Vec<ArrayRef> = Vec::with_capacity(num_cols);

        for col_idx in 0..num_cols {
            let arrow_type = schema.field(col_idx).data_type();
            let array = self.build_column_array(col_idx, arrow_type)?;
            arrays.push(array);
        }

        let batch = RecordBatch::try_new(Arc::clone(schema), arrays)
            .map_err(|e| format!("Failed to create record batch: {}", e))?;

        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| "Parquet writer not initialized".to_string())?;

        writer
            .write(&batch)
            .map_err(|e| format!("Failed to write row group: {}", e))?;

        self.buffered_rows.clear();
        Ok(())
    }

    fn build_column_array(
        &self,
        col_idx: usize,
        arrow_type: &DataType,
    ) -> Result<ArrayRef, String> {
        let invalid = || {
            format!(
                "Cannot encode column {} as {arrow_type:?} without data loss",
                col_idx + 1
            )
        };
        match arrow_type {
            DataType::Boolean => {
                let values = self
                    .buffered_rows
                    .iter()
                    .map(|row| match row.get(col_idx).unwrap_or(&Value::Null) {
                        Value::Bool(b) => Ok(Some(*b)),
                        Value::Null => Ok(None),
                        Value::Text(s) if s == "true" => Ok(Some(true)),
                        Value::Text(s) if s == "false" => Ok(Some(false)),
                        _ => Err(invalid()),
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(Arc::new(BooleanArray::from(values)))
            }
            DataType::Int64 => {
                let values = self
                    .buffered_rows
                    .iter()
                    .map(|row| match row.get(col_idx).unwrap_or(&Value::Null) {
                        Value::Int(i) => Ok(Some(*i)),
                        Value::Float(f)
                            if f.is_finite()
                                && f.fract() == 0.0
                                && *f >= i64::MIN as f64
                                && *f < -(i64::MIN as f64) =>
                        {
                            Ok(Some(*f as i64))
                        }
                        Value::Bool(b) => Ok(Some(i64::from(*b))),
                        Value::Null => Ok(None),
                        Value::Text(s) => s.parse::<i64>().map(Some).map_err(|_| invalid()),
                        _ => Err(invalid()),
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(Arc::new(Int64Array::from(values)))
            }
            DataType::Float64 => {
                let values = self
                    .buffered_rows
                    .iter()
                    .map(|row| match row.get(col_idx).unwrap_or(&Value::Null) {
                        Value::Float(f) => Ok(Some(*f)),
                        Value::Int(i) if (*i as f64) as i128 == *i as i128 => Ok(Some(*i as f64)),
                        // JSON has no such numbers: drivers send them as text.
                        Value::Text(s) => match s.as_str() {
                            "NaN" => Ok(Some(f64::NAN)),
                            "Infinity" => Ok(Some(f64::INFINITY)),
                            "-Infinity" => Ok(Some(f64::NEG_INFINITY)),
                            _ => Err(invalid()),
                        },
                        Value::Null => Ok(None),
                        _ => Err(invalid()),
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(Arc::new(Float64Array::from(values)))
            }
            DataType::Binary => {
                let values = self
                    .buffered_rows
                    .iter()
                    .map(|row| match row.get(col_idx).unwrap_or(&Value::Null) {
                        Value::Bytes(b) => Ok(Some(b.as_slice())),
                        Value::Null => Ok(None),
                        _ => Err(invalid()),
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(Arc::new(BinaryArray::from(values)))
            }
            DataType::Utf8 => {
                let values: Vec<Option<String>> = self
                    .buffered_rows
                    .iter()
                    .map(|row| match row.get(col_idx).unwrap_or(&Value::Null) {
                        Value::Null => None,
                        v => Some(Self::value_to_string(v)),
                    })
                    .collect();
                let refs: Vec<Option<&str>> = values.iter().map(|v| v.as_deref()).collect();
                Ok(Arc::new(StringArray::from(refs)))
            }
            DataType::Null => Ok(Arc::new(NullArray::new(self.buffered_rows.len()))),
            _ => {
                let values: Vec<Option<String>> = self
                    .buffered_rows
                    .iter()
                    .map(|row| match row.get(col_idx).unwrap_or(&Value::Null) {
                        Value::Null => None,
                        v => Some(Self::value_to_string(v)),
                    })
                    .collect();
                let refs: Vec<Option<&str>> = values.iter().map(|v| v.as_deref()).collect();
                Ok(Arc::new(StringArray::from(refs)))
            }
        }
    }

    fn value_to_string(value: &Value) -> String {
        match value {
            Value::Null => String::new(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Text(s) => s.clone(),
            Value::Bytes(b) => {
                use base64::{Engine as _, engine::general_purpose::STANDARD};
                STANDARD.encode(b)
            }
            Value::Json(j) => j.to_string(),
            Value::Array(arr) => {
                serde_json::Value::Array(arr.iter().map(Value::to_json).collect()).to_string()
            }
        }
    }
}

#[async_trait::async_trait]
impl ExportWriter for ParquetExportWriter {
    async fn write_header(&mut self, columns: &[ColumnInfo]) -> Result<(), String> {
        if columns.is_empty() {
            return Ok(());
        }

        self.columns = columns.to_vec();
        let schema = Self::build_schema(columns);
        self.schema = Some(Arc::clone(&schema));

        let file = std::fs::File::create(&self.output_path)
            .map_err(|e| format!("Failed to create Parquet file: {}", e))?;

        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();

        let writer = ArrowWriter::try_new(file, schema, Some(props))
            .map_err(|e| format!("Failed to initialize Parquet writer: {}", e))?;

        self.writer = Some(writer);
        Ok(())
    }

    async fn write_row(&mut self, columns: &[ColumnInfo], row: &Row) -> Result<(), String> {
        if columns.is_empty() {
            return Ok(());
        }

        let values: Vec<Value> = (0..columns.len())
            .map(|i| row.values.get(i).cloned().unwrap_or(Value::Null))
            .collect();
        self.buffered_rows.push(values);

        if self.buffered_rows.len() >= ROW_GROUP_SIZE {
            self.flush_buffer()?;
        }

        Ok(())
    }

    async fn flush(&mut self) -> Result<(), String> {
        self.flush_buffer()
    }

    async fn finish(&mut self) -> Result<(), String> {
        if self.schema.is_none() {
            return Err("Cannot finalize Parquet export without column metadata".into());
        }
        self.flush_buffer()?;

        if let Some(writer) = self.writer.take() {
            let file_meta = writer
                .close()
                .map_err(|e| format!("Failed to finalize Parquet file: {}", e))?;

            for rg in file_meta.row_groups() {
                self.bytes_written += rg.total_byte_size() as u64;
            }
        }

        Ok(())
    }

    fn bytes_written(&self) -> u64 {
        self.bytes_written
    }
}

#[cfg(test)]
mod tests {
    use arrow::array::Array;
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

    use super::*;

    #[tokio::test]
    async fn refuses_to_report_success_without_column_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing-schema.parquet");
        let mut writer = ParquetExportWriter::new(path.to_string_lossy().into_owned());
        assert!(
            writer
                .finish()
                .await
                .unwrap_err()
                .contains("column metadata")
        );
    }

    fn column(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            masked: false,
        }
    }

    #[tokio::test]
    async fn exact_decimal_and_unsigned_values_round_trip_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exact.parquet");
        let columns = vec![
            column("amount", "DECIMAL(38,20)"),
            column("unsigned", "BIGINT UNSIGNED"),
        ];
        let mut writer = ParquetExportWriter::new(path.to_string_lossy().into_owned());
        writer.write_header(&columns).await.unwrap();
        let expected = [
            "9007199254740993.12345678901234567890",
            "18446744073709551615",
        ];
        writer
            .write_row(
                &columns,
                &Row {
                    values: expected.iter().map(|s| Value::Text((*s).into())).collect(),
                },
            )
            .await
            .unwrap();
        writer
            .write_row(
                &columns,
                &Row {
                    values: vec![Value::Null; 2],
                },
            )
            .await
            .unwrap();
        writer.finish().await.unwrap();
        let batch = ParquetRecordBatchReaderBuilder::try_new(std::fs::File::open(path).unwrap())
            .unwrap()
            .build()
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        for (index, value) in expected.iter().enumerate() {
            let array = batch
                .column(index)
                .as_any()
                .downcast_ref::<StringArray>()
                .expect("exact values use text, never f64 or NULL");
            assert_eq!(array.value(0), *value);
            assert!(array.is_null(1));
        }
    }

    #[test]
    fn unrelated_type_names_and_arrays_are_not_misclassified_as_integers() {
        for ty in [
            "INTERVAL",
            "POINT",
            "int4[]",
            "INTEGER ARRAY",
            "Array(Int64)",
            "NUMERIC(38,20)",
            "UINT64",
        ] {
            assert_eq!(
                ParquetExportWriter::map_data_type(ty),
                DataType::Utf8,
                "{ty}"
            );
        }
    }

    #[test]
    fn a_double_that_is_no_finite_number_is_kept() {
        let mut writer = ParquetExportWriter::new("unused".into());
        writer.buffered_rows = ["NaN", "Infinity", "-Infinity"]
            .map(|text| vec![Value::Text(text.into())])
            .into();
        let array = writer.build_column_array(0, &DataType::Float64).unwrap();
        let doubles = array.as_any().downcast_ref::<Float64Array>().unwrap();
        assert!(doubles.value(0).is_nan());
        assert_eq!(doubles.values()[1..], [f64::INFINITY, f64::NEG_INFINITY]);
    }

    #[test]
    fn incompatible_values_fail_instead_of_becoming_null_false_or_truncated() {
        for (ty, value) in [
            (DataType::Int64, Value::Text("not-an-integer-secret".into())),
            (DataType::Int64, Value::Text("9223372036854775808".into())),
            (DataType::Int64, Value::Float(1.75)),
            (DataType::Int64, Value::Float(f64::INFINITY)),
            (
                DataType::Boolean,
                Value::Text("not-a-boolean-secret".into()),
            ),
            (DataType::Binary, Value::Text("not-binary-secret".into())),
            (DataType::Float64, Value::Int(9007199254740993)),
        ] {
            let mut writer = ParquetExportWriter::new(String::new());
            writer.buffered_rows.push(vec![value]);
            let error = writer
                .build_column_array(0, &ty)
                .err()
                .expect("conversion must fail explicitly");
            assert!(
                !error.contains("secret"),
                "diagnostics must not expose the cell value"
            );
        }
    }

    #[tokio::test]
    async fn writes_a_snappy_compressed_round_trip() {
        let temp_dir = tempfile::tempdir().unwrap();
        let output_path = temp_dir.path().join("export.parquet");
        let columns = vec![
            column("enabled", "BOOLEAN"),
            column("count", "BIGINT"),
            column("ratio", "DOUBLE"),
            column("payload", "BLOB"),
            column("label", "TEXT"),
        ];
        let rows = [
            Row {
                values: vec![
                    Value::Bool(true),
                    Value::Int(42),
                    Value::Float(3.5),
                    Value::Bytes(vec![1, 2, 3]),
                    Value::Text("hello".to_string()),
                ],
            },
            Row {
                values: vec![Value::Null; columns.len()],
            },
        ];

        let mut writer = ParquetExportWriter::new(output_path.to_string_lossy().into_owned());
        writer.write_header(&columns).await.unwrap();
        for row in &rows {
            writer.write_row(&columns, row).await.unwrap();
        }
        writer.finish().await.unwrap();

        assert!(writer.bytes_written() > 0);

        let builder =
            ParquetRecordBatchReaderBuilder::try_new(std::fs::File::open(output_path).unwrap())
                .unwrap();
        assert_eq!(
            builder.metadata().row_group(0).column(0).compression(),
            Compression::SNAPPY
        );

        let mut reader = builder.build().unwrap();
        let batch = reader.next().unwrap().unwrap();
        assert_eq!(batch.num_rows(), 2);

        let enabled = batch
            .column(0)
            .as_any()
            .downcast_ref::<BooleanArray>()
            .unwrap();
        let count = batch
            .column(1)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        let ratio = batch
            .column(2)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap();
        let payload = batch
            .column(3)
            .as_any()
            .downcast_ref::<BinaryArray>()
            .unwrap();
        let label = batch
            .column(4)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();

        assert!(enabled.value(0));
        assert_eq!(count.value(0), 42);
        assert_eq!(ratio.value(0), 3.5);
        assert_eq!(payload.value(0), &[1, 2, 3]);
        assert_eq!(label.value(0), "hello");
        assert!(enabled.is_null(1));
        assert!(count.is_null(1));
        assert!(ratio.is_null(1));
        assert!(payload.is_null(1));
        assert!(label.is_null(1));
    }

    #[tokio::test]
    async fn masked_scalars_round_trip_as_text_with_nulls_preserved() {
        use qore_core::masking::{ConnectionMasking, MaskMode, MaskingRule, SessionMasking};

        for mode in [MaskMode::Hidden, MaskMode::Partial, MaskMode::Hash] {
            let mut columns = vec![
                column("number", "BIGINT"),
                column("flag", "BOOLEAN"),
                column("amount", "DECIMAL"),
                column("bytes", "BLOB"),
            ];
            let config = ConnectionMasking {
                rules: columns
                    .iter()
                    .map(|column| MaskingRule {
                        table: String::new(),
                        column: column.name.to_string(),
                        mode,
                    })
                    .collect(),
                mask_detected_columns: false,
            };
            let masking = SessionMasking::for_connection("test", &config).unwrap();
            let mut row = Row {
                values: vec![
                    Value::Int(42),
                    Value::Bool(true),
                    Value::Float(3.5),
                    Value::Bytes(vec![1, 2]),
                ],
            };
            masking.plan(None, &mut columns).apply_row(&mut row);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("masked.parquet");
            let mut writer = ParquetExportWriter::new(path.to_string_lossy().into_owned());
            writer.write_header(&columns).await.unwrap();
            writer.write_row(&columns, &row).await.unwrap();
            writer
                .write_row(
                    &columns,
                    &Row {
                        values: vec![Value::Null; columns.len()],
                    },
                )
                .await
                .unwrap();
            writer.finish().await.unwrap();
            let batch =
                ParquetRecordBatchReaderBuilder::try_new(std::fs::File::open(path).unwrap())
                    .unwrap()
                    .build()
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap();
            for (index, expected) in row.values.iter().enumerate() {
                let values = batch
                    .column(index)
                    .as_any()
                    .downcast_ref::<StringArray>()
                    .unwrap();
                assert_eq!(values.value(0), expected.as_text().unwrap());
                assert!(values.is_null(1));
            }
        }
    }
}
