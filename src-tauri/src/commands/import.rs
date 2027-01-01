// SPDX-License-Identifier: Apache-2.0

//! Commands for previewing and importing CSV files into database tables.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tauri::State;
use tracing::instrument;

use super::parse_session_id;
use crate::engine::sql_safety::{SqlSafetyAnalysis, analyze_statements};
use crate::engine::traits::DataEngine;
use crate::engine::types::{Namespace, QueryId, RowData, SessionId, Value};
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
    /// Some fields are the word that other tools write for a missing value.
    pub has_null_word: bool,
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
    let mut total_lines = 0;
    let mut has_null_word = false;
    for result in rdr.records() {
        let record = result.map_err(|e| format!("Failed to parse row: {}", e))?;
        total_lines += 1;
        has_null_word |= record.iter().any(|field| field == "NULL");
        if preview_rows.len() < limit {
            preview_rows.push(record.iter().map(|f| f.to_string()).collect());
        }
    }

    Ok(CsvPreviewResponse {
        detected_delimiter: delimiter_to_string(delim),
        headers,
        preview_rows,
        total_lines,
        has_null_word,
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

    let (session_manager, interceptor, query_cache) = {
        let state = state.lock().await;
        (
            Arc::clone(&state.session_manager),
            Arc::clone(&state.interceptor),
            Arc::clone(&state.query_cache),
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

    let namespace = Namespace {
        database: database.clone(),
        schema: schema.clone(),
    };
    // Validate column names in mapping (defense in depth: drivers quote identifiers,
    // but reject obviously invalid names early)
    if let Some(ref mapping) = config.column_mapping {
        let mut targets = std::collections::HashSet::new();
        for (idx, col_name) in mapping {
            if !targets.insert(col_name) {
                return Err(format!(
                    "Column mapping error: two CSV columns go to `{col_name}`"
                ));
            }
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

    let start_time = std::time::Instant::now();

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

    let CsvOutcome {
        imported_rows,
        failed_rows,
        mut errors,
    } = insert_csv(
        driver.as_ref(),
        session,
        &namespace,
        &table,
        &table_columns,
        content,
        delim,
        &config,
    )
    .await?;
    if let Some(key) = session_manager.connection_key(session).await {
        query_cache.invalidate_connection(&key);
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

#[derive(Debug, Default)]
struct CsvOutcome {
    imported_rows: u64,
    failed_rows: u64,
    errors: Vec<String>,
}

/// Inserts the rows one by one. An import that stops on an error leaves none of
/// them, unless they went in a transaction that the user had opened.
#[allow(clippy::too_many_arguments)]
async fn insert_csv(
    driver: &dyn DataEngine,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    table_columns: &[(String, String)],
    content: &str,
    delimiter: u8,
    config: &CsvImportConfig,
) -> Result<CsvOutcome, String> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(config.has_header)
        .flexible(true)
        .from_reader(content.as_bytes());
    let headers: Vec<String> = if config.has_header {
        reader
            .headers()
            .map_err(|e| format!("Failed to read headers: {}", e))?
            .iter()
            .map(|h| h.to_string())
            .collect()
    } else {
        vec![]
    };
    // A separator at the end of the lines names no column.
    let named = headers.iter().rposition(|name| !name.trim().is_empty());
    let mut width = config
        .has_header
        .then_some(named.map_or(headers.len(), |last| last + 1));
    let target = |index: usize| -> Option<&(String, String)> {
        let name = match &config.column_mapping {
            Some(mapping) => mapping.get(&index)?,
            None if config.has_header => headers.get(index)?,
            None => return table_columns.get(index),
        };
        table_columns.iter().find(|(column, _)| column == name)
    };

    let null_string = config.null_string.as_deref().unwrap_or_default();
    let abort_on_error = config.on_conflict.as_deref().unwrap_or("skip") != "skip";
    let owns_transaction = abort_on_error
        && driver.supports_transactions_for_session(session).await
        && driver.begin_transaction(session).await.is_ok();

    let mut outcome = CsvOutcome::default();
    for (row_idx, result) in reader.records().enumerate() {
        let inserted = async {
            let record = result.map_err(|e| format!("parse error: {e}"))?;
            // A separator left unquoted moves every field that follows it.
            let expected = *width.get_or_insert(record.len());
            let is_blank = |field: &str| field.trim().is_empty();
            if record.len() < expected || !record.iter().skip(expected).all(is_blank) {
                return Err(format!("{} fields instead of {expected}", record.len()));
            }
            let mut row = RowData::new();
            for (index, field) in record.iter().enumerate() {
                if let Some((column, data_type)) = target(index) {
                    let value =
                        csv_field_to_value(field, null_string, data_type, driver.driver_id());
                    row.columns.insert(column.clone(), value);
                }
            }
            if row.columns.is_empty() {
                return Err("no columns mapped".to_string());
            }
            driver
                .insert_row(session, namespace, table, &row)
                .await
                .map_err(|e| e.sanitized_message())
        }
        .await;
        match inserted {
            Ok(_) => outcome.imported_rows += 1,
            Err(error) => {
                outcome.failed_rows += 1;
                outcome.errors.push(format!("Row {}: {error}", row_idx + 1));
                if abort_on_error {
                    break;
                }
            }
        }
    }

    if owns_transaction {
        let ended = if outcome.failed_rows == 0 {
            let ended = driver.commit(session).await;
            if ended.is_err() {
                outcome.imported_rows = 0;
                outcome.failed_rows = 1;
            }
            ended
        } else {
            outcome.imported_rows = 0;
            driver.rollback(session).await
        };
        if let Err(error) = ended {
            outcome.errors.push(error.sanitized_message());
        }
    }
    Ok(outcome)
}

/// Reads a field as the column it goes to: a text column keeps `007` and `TRUE`
/// as they are written, and digits a double would round stay text everywhere.
fn csv_field_to_value(field: &str, null_string: &str, data_type: &str, driver_id: &str) -> Value {
    if field == null_string {
        return Value::Null;
    }

    // Every other type, an array or an enum included, reads what is written.
    const INFERRED: [&str; 13] = [
        "int", "numeric", "number", "dec", "fixed", "float", "double", "real", "money", "serial",
        "bool", "counter", "variant",
    ];
    let name = data_type.split('(').next().unwrap_or_default();
    // Elsewhere, digits are the bits themselves.
    let is_bit_number = name == "bit" && matches!(driver_id, "mysql" | "mariadb" | "planetscale");
    let is_inferred = name.is_empty()
        || is_bit_number
        || (INFERRED.iter().any(|known| name.contains(known))
            && !["interval", "point", "[]"]
                .iter()
                .any(|other| data_type.contains(other)));
    if !is_inferred {
        let is_text = ["char", "text", "string", "clob"]
            .iter()
            .any(|known| name.contains(known));
        // Only a text can be empty without being missing.
        return match field.is_empty() && !is_text {
            true => Value::Null,
            false => Value::Text(field.to_string()),
        };
    }
    if field.is_empty() {
        return Value::Null;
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

/// The statements of a file whose effect stays in the database.
#[derive(Default)]
struct ImportProgress {
    executed: usize,
    /// What had run when the transaction in progress was opened.
    before_transaction: usize,
}

impl ImportProgress {
    fn record(&mut self, was_in_transaction: bool, is_in_transaction: bool, succeeded: bool) {
        if !was_in_transaction && is_in_transaction {
            self.before_transaction = self.executed;
        }
        if succeeded {
            self.executed += 1;
        } else if was_in_transaction && !is_in_transaction {
            // The server rolled it back instead of committing it.
            self.roll_back();
        }
    }

    fn roll_back(&mut self) {
        self.executed = self.before_transaction;
    }
}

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
    let mut progress = ImportProgress::default();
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
        let was_in_transaction = script.is_in_transaction();
        let result = script.run(Some(namespace.clone()), statement.text).await;
        progress.record(
            was_in_transaction,
            script.is_in_transaction(),
            result.is_ok(),
        );
        match result {
            Ok(_) => {}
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
            progress.roll_back();
        }
    } else if let Err(error) = script.finish().await {
        progress.roll_back();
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
        executed: progress.executed,
        failed,
        errors,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_stays_in_the_database_counts() {
        let mut progress = ImportProgress::default();
        progress.record(false, false, true); // INSERT
        progress.record(false, true, true); // BEGIN
        progress.record(true, true, true); // INSERT
        progress.record(true, false, false); // COMMIT that the server refuses
        assert_eq!(progress.executed, 1);
        progress.record(false, true, true);
        progress.record(true, false, true); // COMMIT
        progress.record(false, false, false);
        assert_eq!(progress.executed, 3);
        progress.record(false, true, true);
        progress.roll_back();
        assert_eq!(progress.executed, 3);
    }

    fn read(field: &str, data_type: &str) -> String {
        format!("{:?}", csv_field_to_value(field, "", data_type, "postgres"))
    }

    #[test]
    fn an_empty_field_is_an_empty_text_when_another_word_means_null() {
        let read = |field, data_type| csv_field_to_value(field, "NULL", data_type, "postgres");
        assert!(matches!(read("", "text"), Value::Text(text) if text.is_empty()));
        assert!(matches!(read("NULL", "text"), Value::Null));
        assert!(matches!(read("", "integer"), Value::Null));
        assert!(matches!(read("", "date"), Value::Null));
    }

    #[test]
    fn a_mysql_bit_is_a_number() {
        assert!(matches!(
            csv_field_to_value("0", "", "bit(1)", "mysql"),
            Value::Int(0)
        ));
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

    async fn import(content: &str, on_conflict: &str) -> (CsvOutcome, Vec<String>) {
        use qore_drivers::drivers::sqlite::SqliteDriver;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("import.db");
        std::fs::File::create(&path).unwrap();
        let driver = SqliteDriver::new();
        let connection = qore_core::types::ConnectionConfig {
            driver: "sqlite".into(),
            host: path.display().to_string(),
            ..Default::default()
        };
        let session = driver.connect(&connection).await.unwrap();
        let create = "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT, city TEXT)";
        driver
            .execute(session, create, QueryId::new())
            .await
            .unwrap();
        let columns = [("id", "integer"), ("name", "text"), ("city", "text")]
            .map(|(name, data_type)| (name.to_string(), data_type.to_string()));
        let config = CsvImportConfig {
            delimiter: None,
            has_header: true,
            null_string: None,
            on_conflict: Some(on_conflict.into()),
            column_mapping: None,
        };
        let outcome = insert_csv(
            &driver,
            session,
            &Namespace::new("main"),
            "people",
            &columns,
            content,
            b',',
            &config,
        )
        .await
        .unwrap();
        let read = "SELECT id || ':' || name FROM people ORDER BY id";
        let result = driver.execute(session, read, QueryId::new()).await.unwrap();
        let rows = result
            .rows
            .iter()
            .map(|row| row.values[0].as_text().unwrap().to_string())
            .collect();
        (outcome, rows)
    }

    #[tokio::test]
    async fn a_row_with_a_field_too_many_is_not_imported() {
        let content = "id,name,city\n1,Ada,Paris\n2,Smith, John,Paris\n3,Bob,Lyon\n";
        let (outcome, rows) = import(content, "skip").await;
        assert_eq!(rows, ["1:Ada", "3:Bob"]);
        assert_eq!((outcome.imported_rows, outcome.failed_rows), (2, 1));
        assert_eq!(outcome.errors, ["Row 2: 4 fields instead of 3"]);
    }

    #[tokio::test]
    async fn a_separator_at_the_end_of_a_line_is_no_field() {
        for content in [
            "id,name,city,\n1,Ada,Paris\n",
            "id,name,city\n1,Ada,Paris,,\n",
            "id,name,city,\n1,Ada,Paris,\n",
        ] {
            let (outcome, rows) = import(content, "skip").await;
            assert_eq!(rows, ["1:Ada"], "{content}: {:?}", outcome.errors);
        }
    }

    #[tokio::test]
    async fn an_import_that_stops_leaves_nothing_behind() {
        let (outcome, rows) = import("id,name,city\n1,Ada,\n1,Twin,\n3,Bob,\n", "abort").await;
        assert!(rows.is_empty(), "{rows:?}");
        assert_eq!((outcome.imported_rows, outcome.failed_rows), (0, 1));

        let (outcome, rows) = import("id,name,city\n1,Ada,\n2,Bob,\n", "abort").await;
        assert_eq!(rows, ["1:Ada", "2:Bob"]);
        assert_eq!((outcome.imported_rows, outcome.failed_rows), (2, 0));
    }
}
