// SPDX-License-Identifier: Apache-2.0

//! Commands for previewing and importing CSV files into database tables.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tauri::State;
use tracing::instrument;

use super::parse_session_id;
use crate::engine::sql_safety::{SqlSafetyAnalysis, analyze_statements};
use crate::engine::types::{Namespace, QueryId, RowData, Value};
use crate::interceptor::{Environment, QueryExecutionResult, SafetyAction, map_environment};
use qore_service::script::Script;
use qore_sql::script_split::split_script;

const READ_ONLY_BLOCKED: &str = "Operation blocked: read-only mode";
const MUTATIONS_NOT_SUPPORTED: &str = "Mutations are not supported by this driver";
const DANGEROUS_BLOCKED: &str = "Dangerous query blocked: confirmation required";
const DANGEROUS_BLOCKED_POLICY: &str = "Dangerous query blocked by policy";
const SAFETY_RULE_BLOCKED: &str = "Query blocked by safety rule";

#[derive(Debug, Deserialize)]
pub struct CsvImportConfig {
    pub delimiter: Option<String>,
    pub has_header: bool,
    pub null_string: Option<String>,
    pub on_conflict: Option<String>,
    /// Maps CSV column index → table column name. Missing entries = skip.
    pub column_mapping: Option<HashMap<usize, String>>,
}

#[derive(Debug, Serialize)]
pub struct CsvPreviewResponse {
    pub detected_delimiter: String,
    pub headers: Vec<String>,
    pub preview_rows: Vec<Vec<String>>,
    pub total_lines: u64,
}

#[derive(Debug, Serialize)]
pub struct ImportResponse {
    pub success: bool,
    pub imported_rows: u64,
    pub failed_rows: u64,
    pub errors: Vec<String>,
    pub execution_time_ms: f64,
}

/// Detects the most likely delimiter by checking consistency across sample lines.
fn detect_delimiter(sample: &str) -> u8 {
    let candidates: &[u8] = b",;\t|";
    let lines: Vec<&str> = sample.lines().take(10).collect();

    if lines.is_empty() {
        return b',';
    }

    let mut best = b',';
    let mut best_score: i64 = -1;

    for &delim in candidates {
        let counts: Vec<usize> = lines
            .iter()
            .map(|line| line.as_bytes().iter().filter(|&&b| b == delim).count())
            .collect();

        if counts.is_empty() || counts[0] == 0 {
            continue;
        }

        // Full score when all lines agree, partial score otherwise.
        let first = counts[0];
        let consistent = counts.iter().all(|&c| c == first);
        let score = if consistent {
            first as i64
        } else {
            (first as i64) / 2
        };

        if score > best_score {
            best_score = score;
            best = delim;
        }
    }

    best
}

fn delimiter_to_string(d: u8) -> String {
    match d {
        b'\t' => "\\t".to_string(),
        _ => String::from(d as char),
    }
}

fn parse_delimiter(s: &str) -> u8 {
    match s {
        "\\t" | "\t" => b'\t',
        s if s.len() == 1 => s.as_bytes()[0],
        _ => b',',
    }
}

#[tauri::command]
#[instrument(skip_all, fields(file_path = %file_path))]
pub async fn preview_csv(
    file_path: String,
    delimiter: Option<String>,
    has_header: Option<bool>,
    preview_limit: Option<usize>,
) -> Result<CsvPreviewResponse, String> {
    let content = tokio::fs::read_to_string(&file_path)
        .await
        .map_err(|e| format!("Failed to read file: {}", e))?;

    // Strip UTF-8 BOM if present.
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);

    let delim = match &delimiter {
        Some(d) => parse_delimiter(d),
        None => detect_delimiter(content),
    };

    let has_header = has_header.unwrap_or(true);
    let limit = preview_limit.unwrap_or(5);

    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(has_header)
        .flexible(true)
        .from_reader(content.as_bytes());

    let headers: Vec<String> = if has_header {
        rdr.headers()
            .map_err(|e| format!("Failed to read headers: {}", e))?
            .iter()
            .map(|h| h.to_string())
            .collect()
    } else {
        let first = rdr.records().next();
        match first {
            Some(Ok(ref record)) => (0..record.len())
                .map(|i| format!("Column {}", i + 1))
                .collect(),
            _ => vec![],
        }
    };

    // Re-create reader for the no-header case where headers consumed the first record.
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(has_header)
        .flexible(true)
        .from_reader(content.as_bytes());

    let mut preview_rows: Vec<Vec<String>> = Vec::new();
    for result in rdr.records().take(limit) {
        match result {
            Ok(record) => {
                preview_rows.push(record.iter().map(|f| f.to_string()).collect());
            }
            Err(e) => {
                return Err(format!("Failed to parse row: {}", e));
            }
        }
    }

    let total_lines = content.lines().count() as u64;
    let total_lines = if has_header && total_lines > 0 {
        total_lines - 1
    } else {
        total_lines
    };

    Ok(CsvPreviewResponse {
        detected_delimiter: delimiter_to_string(delim),
        headers,
        preview_rows,
        total_lines,
    })
}

#[tauri::command]
#[instrument(
    skip(state, config),
    fields(session_id = %session_id, database = %database, schema = ?schema, table = %table)
)]
pub async fn import_csv(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    table: String,
    file_path: String,
    config: CsvImportConfig,
    acknowledged_dangerous: Option<bool>,
    confirmation_token: Option<String>,
) -> Result<ImportResponse, String> {
    let acknowledged = crate::commands::confirmation::acknowledge_dangerous(
        &state,
        &session_id,
        acknowledged_dangerous,
        confirmation_token.as_deref(),
    )
    .await?;

    let (session_manager, interceptor) = {
        let state = state.lock().await;
        (
            Arc::clone(&state.session_manager),
            Arc::clone(&state.interceptor),
        )
    };
    let session = parse_session_id(&session_id)?;

    let read_only = session_manager
        .is_read_only(session)
        .await
        .map_err(|e| e.sanitized_message())?;
    if read_only {
        return Ok(ImportResponse {
            success: false,
            imported_rows: 0,
            failed_rows: 0,
            errors: vec![READ_ONLY_BLOCKED.to_string()],
            execution_time_ms: 0.0,
        });
    }

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    if !driver.capabilities().mutations {
        return Ok(ImportResponse {
            success: false,
            imported_rows: 0,
            failed_rows: 0,
            errors: vec![MUTATIONS_NOT_SUPPORTED.to_string()],
            execution_time_ms: 0.0,
        });
    }

    let environment = session_manager
        .get_environment(session)
        .await
        .unwrap_or_else(|_| "development".to_string());
    let interceptor_env = map_environment(&environment);

    let table_ref = if let Some(ref s) = schema {
        format!("{}.{}.{}", database, s, table)
    } else {
        format!("{}.{}", database, table)
    };
    let query_preview = format!("INSERT INTO {} (CSV import)", table_ref);

    let interceptor_context = interceptor.build_context(
        &session_id,
        &query_preview,
        driver.driver_id(),
        interceptor_env,
        read_only,
        acknowledged,
        Some(&database),
        None,
        true,
    );

    let safety_result = interceptor.pre_execute(&interceptor_context);
    if !safety_result.allowed {
        interceptor.post_execute(
            &interceptor_context,
            &QueryExecutionResult {
                success: false,
                error: safety_result.message.clone(),
                execution_time_ms: 0.0,
                row_count: None,
            },
            true,
            safety_result.triggered_rule.as_deref(),
        );

        let error_msg = match safety_result.action {
            SafetyAction::Block => format!(
                "{}: {}",
                SAFETY_RULE_BLOCKED,
                safety_result.message.unwrap_or_default()
            ),
            SafetyAction::RequireConfirmation => format!(
                "{}: {}",
                DANGEROUS_BLOCKED,
                safety_result.message.unwrap_or_default()
            ),
            SafetyAction::Warn => "Warning triggered".to_string(),
        };

        return Ok(ImportResponse {
            success: false,
            imported_rows: 0,
            failed_rows: 0,
            errors: vec![error_msg],
            execution_time_ms: 0.0,
        });
    }

    let content = tokio::fs::read_to_string(&file_path)
        .await
        .map_err(|e| format!("Failed to read file: {}", e))?;

    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);

    let delim = match &config.delimiter {
        Some(d) => parse_delimiter(d),
        None => detect_delimiter(content),
    };

    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(config.has_header)
        .flexible(true)
        .from_reader(content.as_bytes());

    let csv_headers: Vec<String> = if config.has_header {
        rdr.headers()
            .map_err(|e| format!("Failed to read headers: {}", e))?
            .iter()
            .map(|h| h.to_string())
            .collect()
    } else {
        vec![]
    };

    let namespace = Namespace {
        database: database.clone(),
        schema: schema.clone(),
    };
    // Validate column names in mapping (defense in depth: drivers quote identifiers,
    // but reject obviously invalid names early)
    if let Some(ref mapping) = config.column_mapping {
        for (idx, col_name) in mapping {
            if col_name.is_empty() {
                return Err(format!(
                    "Column mapping error: empty column name for CSV index {}",
                    idx
                ));
            }
            if col_name.len() > 128 {
                return Err(format!(
                    "Column mapping error: column name too long for CSV index {} (max 128 chars)",
                    idx
                ));
            }
            if col_name.contains('\0') || col_name.chars().any(|c| c.is_control()) {
                return Err(format!(
                    "Column mapping error: invalid characters in column name for CSV index {}",
                    idx
                ));
            }
        }
    }

    let null_string = config.null_string.unwrap_or_default();
    let abort_on_error = config.on_conflict.as_deref().unwrap_or("skip") != "skip";

    let start_time = std::time::Instant::now();
    let mut imported_rows: u64 = 0;
    let mut failed_rows: u64 = 0;
    let mut errors: Vec<String> = Vec::new();

    // Used as fallback when no explicit column mapping is provided.
    let table_columns: Vec<(String, String)> =
        match driver.describe_table(session, &namespace, &table).await {
            Ok(schema) => schema
                .columns
                .iter()
                .map(|c| (c.name.clone(), c.data_type.to_lowercase()))
                .collect(),
            Err(e) => {
                return Ok(ImportResponse {
                    success: false,
                    imported_rows: 0,
                    failed_rows: 0,
                    errors: vec![format!("Failed to describe table: {}", e)],
                    execution_time_ms: start_time.elapsed().as_micros() as f64 / 1000.0,
                });
            }
        };

    for (row_idx, result) in rdr.records().enumerate() {
        let record = match result {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("Row {}: parse error: {}", row_idx + 1, e);
                if abort_on_error {
                    errors.push(msg);
                    break;
                }
                errors.push(msg);
                failed_rows += 1;
                continue;
            }
        };

        let mut row_data = RowData::new();

        if let Some(ref mapping) = config.column_mapping {
            for (csv_idx, table_col) in mapping {
                if let Some(field) = record.get(*csv_idx) {
                    let data_type = table_columns
                        .iter()
                        .find(|(name, _)| name == table_col)
                        .map_or("", |(_, data_type)| data_type);
                    let value = csv_field_to_value(field, &null_string, data_type);
                    row_data.columns.insert(table_col.clone(), value);
                }
            }
        } else if config.has_header && !csv_headers.is_empty() {
            // Match CSV headers against table columns; ignore unknowns.
            for (i, field) in record.iter().enumerate() {
                if let Some(header) = csv_headers.get(i) {
                    if let Some((_, data_type)) =
                        table_columns.iter().find(|(name, _)| name == header)
                    {
                        let value = csv_field_to_value(field, &null_string, data_type);
                        row_data.columns.insert(header.clone(), value);
                    }
                }
            }
        } else {
            for (i, field) in record.iter().enumerate() {
                if let Some((col_name, data_type)) = table_columns.get(i) {
                    let value = csv_field_to_value(field, &null_string, data_type);
                    row_data.columns.insert(col_name.clone(), value);
                }
            }
        }

        if row_data.columns.is_empty() {
            failed_rows += 1;
            errors.push(format!("Row {}: no columns mapped", row_idx + 1));
            if abort_on_error {
                break;
            }
            continue;
        }

        match driver
            .insert_row(session, &namespace, &table, &row_data)
            .await
        {
            Ok(_) => {
                imported_rows += 1;
            }
            Err(e) => {
                let msg = format!("Row {}: {}", row_idx + 1, e);
                if abort_on_error {
                    errors.push(msg);
                    failed_rows += 1;
                    break;
                }
                errors.push(msg);
                failed_rows += 1;
            }
        }
    }

    let execution_time_ms = start_time.elapsed().as_micros() as f64 / 1000.0;

    interceptor.post_execute(
        &interceptor_context,
        &QueryExecutionResult {
            success: failed_rows == 0,
            error: if errors.is_empty() {
                None
            } else {
                Some(format!("{} errors during import", errors.len()))
            },
            execution_time_ms,
            row_count: Some(imported_rows as i64),
        },
        false,
        None,
    );

    // Cap errors to avoid huge payloads.
    if errors.len() > 50 {
        let total = errors.len();
        errors.truncate(50);
        errors.push(format!("... and {} more errors", total - 50));
    }

    Ok(ImportResponse {
        success: failed_rows == 0 && imported_rows > 0,
        imported_rows,
        failed_rows,
        errors,
        execution_time_ms,
    })
}

/// Reads a field as the column it goes to: a text column keeps `007` and `TRUE`
/// as they are written, and digits a double would round stay text everywhere.
fn csv_field_to_value(field: &str, null_string: &str, data_type: &str) -> Value {
    if field == null_string || (null_string.is_empty() && field.is_empty()) {
        return Value::Null;
    }

    // Every other type, an array or an enum included, reads what is written.
    const INFERRED: [&str; 13] = [
        "int", "numeric", "number", "dec", "fixed", "float", "double", "real", "money", "serial",
        "bool", "counter", "variant",
    ];
    let name = data_type.split('(').next().unwrap_or_default();
    let is_inferred = name.is_empty()
        || (INFERRED.iter().any(|known| name.contains(known))
            && !["interval", "point", "[]"]
                .iter()
                .any(|other| data_type.contains(other)));
    if !is_inferred {
        return Value::Text(field.to_string());
    }

    match field.to_lowercase().as_str() {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }

    if let Ok(n) = field.parse::<i64>() {
        return Value::Int(n);
    }

    let approximate = ["float", "double", "real"]
        .iter()
        .any(|name| data_type.contains(name));
    match field.parse::<f64>() {
        Ok(f) if f.is_finite() && (approximate || survives_double(field, f)) => Value::Float(f),
        _ => Value::Text(field.to_string()),
    }
}

/// Whether the double names the same number as the plain digits it came from.
fn survives_double(field: &str, parsed: f64) -> bool {
    fn significant(text: &str) -> &str {
        let digits = text.trim_start_matches(['+', '-']).trim_start_matches('0');
        if digits.contains('.') {
            digits.trim_end_matches('0').trim_end_matches('.')
        } else {
            digits
        }
    }
    significant(field) == significant(&parsed.to_string())
}

#[derive(Debug, Serialize)]
pub struct ImportSqlError {
    pub statement_index: usize,
    pub message: String,
    pub statement_preview: String,
}

#[derive(Debug, Serialize)]
pub struct ImportSqlResponse {
    pub success: bool,
    pub total_statements: usize,
    pub executed: usize,
    pub failed: usize,
    pub errors: Vec<ImportSqlError>,
    pub error: Option<String>,
}

const IMPORT_SQL_MAX_BYTES: u64 = 100 * 1024 * 1024;

#[tauri::command]
#[instrument(skip(state), fields(session_id = %session_id, database = %database))]
pub async fn import_sql(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    file_path: String,
    stop_on_error: Option<bool>,
    acknowledged_dangerous: Option<bool>,
    confirmation_token: Option<String>,
) -> Result<ImportSqlResponse, String> {
    let acknowledged = crate::commands::confirmation::acknowledge_dangerous(
        &state,
        &session_id,
        acknowledged_dangerous,
        confirmation_token.as_deref(),
    )
    .await?;

    let empty = |error: Option<String>| ImportSqlResponse {
        success: false,
        total_statements: 0,
        executed: 0,
        failed: 0,
        errors: Vec::new(),
        error,
    };

    let (session_manager, interceptor, query_cache, policy) = {
        let state = state.lock().await;
        (
            Arc::clone(&state.session_manager),
            Arc::clone(&state.interceptor),
            Arc::clone(&state.query_cache),
            state.policy.clone(),
        )
    };
    let session = parse_session_id(&session_id)?;

    let read_only = session_manager
        .is_read_only(session)
        .await
        .map_err(|e| e.sanitized_message())?;
    if read_only {
        return Ok(empty(Some(READ_ONLY_BLOCKED.to_string())));
    }

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    match std::fs::metadata(&file_path) {
        Ok(meta) if meta.len() > IMPORT_SQL_MAX_BYTES => {
            return Ok(empty(Some("SQL file too large (max 100 MB)".to_string())));
        }
        Ok(_) => {}
        Err(e) => return Ok(empty(Some(format!("Cannot read file: {e}")))),
    }

    let sql = match std::fs::read_to_string(&file_path) {
        Ok(s) => s,
        Err(e) => return Ok(empty(Some(format!("Cannot read file: {e}")))),
    };

    let statements = match split_script(driver.driver_id(), &sql) {
        Ok(statements) if statements.is_empty() => {
            return Ok(empty(Some("Empty SQL".to_string())));
        }
        Ok(statements) => statements,
        Err(e) => return Ok(empty(Some(e.to_string()))),
    };
    let mut analysis = SqlSafetyAnalysis::READ;
    let mut parse_error = None;
    for statement in &statements {
        match analyze_statements(driver.driver_id(), std::slice::from_ref(statement)) {
            Ok(found) => analysis.merge(found),
            Err(error) => parse_error = parse_error.or(Some(error)),
        }
    }

    let environment = session_manager
        .get_environment(session)
        .await
        .unwrap_or_else(|_| "development".to_string());
    let interceptor_env = map_environment(&environment);
    if matches!(interceptor_env, Environment::Production)
        && (analysis.is_dangerous || parse_error.is_some())
    {
        let needs_confirmation = policy.prod_require_confirmation || parse_error.is_some();
        let refusal = if policy.prod_block_dangerous_sql {
            Some(DANGEROUS_BLOCKED_POLICY)
        } else if needs_confirmation && !acknowledged {
            Some(DANGEROUS_BLOCKED)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            let reason =
                parse_error.map_or_else(String::new, |error| format!(": SQL parse error: {error}"));
            return Ok(ImportSqlResponse {
                total_statements: statements.len(),
                ..empty(Some(format!("{refusal}{reason}")))
            });
        }
    }
    let query_preview = format!("IMPORT SQL ({} statements)", statements.len());
    let interceptor_context = interceptor.build_context(
        &session_id,
        &query_preview,
        driver.driver_id(),
        interceptor_env,
        read_only,
        acknowledged,
        Some(&database),
        Some(&analysis),
        true,
    );

    let safety_result = interceptor.pre_execute(&interceptor_context);
    if !safety_result.allowed {
        interceptor.post_execute(
            &interceptor_context,
            &QueryExecutionResult {
                success: false,
                error: safety_result.message.clone(),
                execution_time_ms: 0.0,
                row_count: None,
            },
            true,
            safety_result.triggered_rule.as_deref(),
        );
        let error_msg = match safety_result.action {
            SafetyAction::Block => format!(
                "{}: {}",
                SAFETY_RULE_BLOCKED,
                safety_result.message.unwrap_or_default()
            ),
            SafetyAction::RequireConfirmation => format!(
                "{}: {}",
                DANGEROUS_BLOCKED,
                safety_result.message.unwrap_or_default()
            ),
            SafetyAction::Warn => "Warning triggered".to_string(),
        };
        return Ok(ImportSqlResponse {
            total_statements: statements.len(),
            error: Some(error_msg),
            ..empty(None)
        });
    }

    let stop = stop_on_error.unwrap_or(true);
    let namespace = Namespace { database, schema };
    let total = statements.len();
    let mut executed = 0usize;
    let mut errors: Vec<ImportSqlError> = Vec::new();
    let script = Script::start(
        Arc::clone(&driver),
        session,
        Some(&namespace),
        QueryId::new(),
    )
    .await
    .map_err(|e| e.sanitized_message())?;

    for (idx, statement) in statements.iter().enumerate() {
        match script.run(Some(namespace.clone()), statement.text).await {
            Ok(_) => executed += 1,
            Err(e) => {
                errors.push(ImportSqlError {
                    statement_index: idx,
                    message: e.sanitized_message(),
                    statement_preview: statement.text.chars().take(120).collect(),
                });
                if stop {
                    break;
                }
            }
        }
    }

    if stop && !errors.is_empty() {
        if script.abandon().await {
            executed = 0;
        }
    } else if let Err(error) = script.finish().await {
        executed = 0;
        errors.push(ImportSqlError {
            statement_index: total.saturating_sub(1),
            message: error.sanitized_message(),
            statement_preview: String::new(),
        });
    }

    if let Some(key) = session_manager.connection_key(session).await {
        query_cache.invalidate_connection(&key);
    }

    let failed = errors.len();
    let success = failed == 0;
    interceptor.post_execute(
        &interceptor_context,
        &QueryExecutionResult {
            success,
            error: errors.first().map(|e| e.message.clone()),
            execution_time_ms: 0.0,
            row_count: None,
        },
        false,
        None,
    );

    Ok(ImportSqlResponse {
        success,
        total_statements: total,
        executed,
        failed,
        errors,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(field: &str, data_type: &str) -> String {
        format!("{:?}", csv_field_to_value(field, "", data_type))
    }

    #[test]
    fn text_columns_keep_what_the_file_says() {
        for data_type in [
            "character varying",
            "varchar(10)",
            "text",
            "text[]",
            "integer[]",
            "public.mood",
            "enum('1','2')",
            "bit(3)",
        ] {
            for field in ["01234", "1.10", "TRUE", "1e5", "+33612345678"] {
                assert_eq!(read(field, data_type), format!("Text({field:?})"));
            }
        }
    }

    #[test]
    fn numbers_are_read_only_when_nothing_is_lost() {
        assert_eq!(read("007", "integer"), "Int(7)");
        assert_eq!(read("1.50", "numeric"), "Float(1.5)");
        assert_eq!(read("-0.25", "decimal(10,2)"), "Float(-0.25)");
        assert_eq!(read("0.0", "numeric"), "Float(0.0)");
        let exact = "12345678901234567890.12";
        assert_eq!(read(exact, "numeric"), format!("Text({exact:?})"));
        assert_eq!(
            read("0.1234567890123456789", "double precision"),
            "Float(0.12345678901234568)"
        );
        assert_eq!(read("infinity", "date"), "Text(\"infinity\")");
        assert_eq!(read("true", "boolean"), "Bool(true)");
        assert_eq!(read("", "integer"), "Null");
    }
}
