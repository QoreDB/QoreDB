// SPDX-License-Identifier: BUSL-1.1

//! Tools advertised to the model and their execution against a scoped
//! session. Results are redacted and capped before being fed back.

use std::collections::HashSet;

use qore_core::{Namespace, QueryResult, SessionId};
use qore_service::agent_tools::{self, AgentToolContext};
use qore_service::interceptor::QuerySource;
use qore_service::masking_guard::hides_sensitive_values;
use serde_json::{Value, json};

use super::types::AgentTool;
use qore_service::federation::types::normalize_alias;

/// Rows fed back to the model per query; the UI can show more.
pub const MAX_ROWS_TO_MODEL: usize = 50;
pub const MAX_CELL_CHARS: usize = 200;
pub const TOOL_TIMEOUT_MS: u64 = 60_000;

const PRESEED_TIMEOUT_MS: u64 = 3_000;
const PRESEED_MAX_NAMESPACES: usize = 8;
const PRESEED_TABLES_PER_NAMESPACE: usize = 40;
const PRESEED_MAX_CHARS: usize = 2_000;

/// Compact table listing injected into the system prompt so the model
/// doesn't spend its first iterations on discovery calls. Best-effort:
/// capped in size, sorted for stable cache prefixes, skipped when the
/// connection is slow to answer.
pub async fn schema_overview(ctx: &AgentToolContext, session: SessionId) -> Option<String> {
    tokio::time::timeout(
        std::time::Duration::from_millis(PRESEED_TIMEOUT_MS),
        schema_overview_inner(ctx, session),
    )
    .await
    .ok()
    .flatten()
}

async fn schema_overview_inner(ctx: &AgentToolContext, session: SessionId) -> Option<String> {
    let mut namespaces = agent_tools::list_namespaces(ctx, session).await.ok()?;
    if namespaces.is_empty() {
        return None;
    }
    namespaces.sort_by(|a, b| {
        (a.database.as_str(), a.schema.as_deref()).cmp(&(b.database.as_str(), b.schema.as_deref()))
    });

    let shown = namespaces.len().min(PRESEED_MAX_NAMESPACES);
    let mut out = String::new();
    for namespace in &namespaces[..shown] {
        let Ok(list) = agent_tools::list_tables(ctx, session, namespace, None).await else {
            continue;
        };
        let mut names: Vec<&str> = list.collections.iter().map(|c| c.name.as_str()).collect();
        names.sort_unstable();
        let label = match &namespace.schema {
            Some(schema) => format!("{}.{schema}", namespace.database),
            None => namespace.database.clone(),
        };
        let visible = names.len().min(PRESEED_TABLES_PER_NAMESPACE);
        let mut line = format!("{label}: {}", names[..visible].join(", "));
        let hidden = (list.total_count as usize).saturating_sub(visible);
        if hidden > 0 {
            line.push_str(&format!(" (+{hidden} more)"));
        }
        if out.chars().count() + line.chars().count() > PRESEED_MAX_CHARS {
            out.push_str("(more namespaces omitted)\n");
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    if namespaces.len() > shown && !out.ends_with("(more namespaces omitted)\n") {
        out.push_str(&format!(
            "(+{} more namespaces)\n",
            namespaces.len() - shown
        ));
    }
    (!out.is_empty()).then(|| out.trim_end().to_string())
}

pub fn definitions() -> Vec<AgentTool> {
    vec![
        AgentTool {
            name: "list_connections".to_string(),
            description: "List the open database connections (id, alias, driver, environment). Accessing a connection outside the current scope requires user approval.".to_string(),
            input_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        AgentTool {
            name: "list_namespaces".to_string(),
            description: "List the databases/schemas (namespaces) available on a connection.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "connection": connection_property()
                },
                "additionalProperties": false
            }),
        },
        AgentTool {
            name: "list_tables".to_string(),
            description: "List tables/collections in a namespace of a connection.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "database": { "type": "string", "description": "Database name" },
                    "schema": { "type": "string", "description": "Schema name (optional, e.g. PostgreSQL schema)" },
                    "search": { "type": "string", "description": "Optional name filter" },
                    "connection": connection_property()
                },
                "required": ["database"],
                "additionalProperties": false
            }),
        },
        AgentTool {
            name: "describe_table".to_string(),
            description: "Describe a table/collection: columns, keys, indexes.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "database": { "type": "string", "description": "Database name" },
                    "schema": { "type": "string", "description": "Schema name (optional)" },
                    "table": { "type": "string", "description": "Table/collection name" },
                    "connection": connection_property()
                },
                "required": ["database", "table"],
                "additionalProperties": false
            }),
        },
        AgentTool {
            name: "run_query".to_string(),
            description: "Execute a read-only query (SELECT) and return the rows. Never use this for writes.".to_string(),
            input_schema: query_schema(),
        },
        AgentTool {
            name: "run_mutation".to_string(),
            description: "Execute a write statement (INSERT/UPDATE/DELETE/DDL) on a single connection. Requires explicit user approval and is refused in production.".to_string(),
            input_schema: query_schema(),
        },
        AgentTool {
            name: "run_federated_query".to_string(),
            description: "Run a read-only SQL query joining data across the connections in scope. Reference tables as alias.database.table (aliases from list_connections). SELECT only; requires user approval.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Federated SELECT with 3-part identifiers (alias.database.table)" }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
    ]
}

fn connection_property() -> Value {
    json!({
        "type": "string",
        "description": "Connection id from list_connections; defaults to the current connection"
    })
}

fn query_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "description": "The query to execute, in the connection's dialect" },
            "connection": connection_property()
        },
        "required": ["query"],
        "additionalProperties": false
    })
}

pub struct ToolOutcome {
    /// JSON payload (or error message) fed back to the model.
    pub content: String,
    pub is_error: bool,
}

impl ToolOutcome {
    fn from_result(result: Result<String, String>) -> Self {
        match result {
            Ok(content) => Self {
                content,
                is_error: false,
            },
            Err(message) => Self {
                content: message,
                is_error: true,
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn execute(
    ctx: &AgentToolContext,
    session: SessionId,
    connection_id: Option<&str>,
    scope: &HashSet<String>,
    tool_name: &str,
    input: &Value,
    acknowledged: bool,
    redact_sensitive: bool,
) -> ToolOutcome {
    let result = match tool_name {
        "list_connections" => list_connections(ctx, scope).await,
        "run_federated_query" => match require_str(input, "query") {
            Ok(query) => run_federated_query(ctx, scope, query, redact_sensitive).await,
            Err(e) => Err(e),
        },
        "list_namespaces" => agent_tools::list_namespaces(ctx, session)
            .await
            .and_then(|v| serde_json::to_string(&v).map_err(|e| e.to_string())),
        "list_tables" => match parse_namespace(input) {
            Ok(namespace) => {
                let search = input["search"].as_str().map(String::from);
                agent_tools::list_tables(ctx, session, &namespace, search)
                    .await
                    .and_then(|v| serde_json::to_string(&v).map_err(|e| e.to_string()))
            }
            Err(e) => Err(e),
        },
        "describe_table" => match (parse_namespace(input), require_str(input, "table")) {
            (Ok(namespace), Ok(table)) => {
                agent_tools::describe_table(ctx, session, &namespace, table, connection_id)
                    .await
                    .and_then(|schema| {
                        serde_json::to_value(&schema)
                            .map(|v| {
                                if redact_sensitive {
                                    redact_schema_value(v).to_string()
                                } else {
                                    v.to_string()
                                }
                            })
                            .map_err(|e| e.to_string())
                    })
            }
            (Err(e), _) | (_, Err(e)) => Err(e),
        },
        "run_query" | "run_mutation" => match require_str(input, "query") {
            Ok(query) => {
                let redaction = redaction_for(ctx, session, query, redact_sensitive).await;
                agent_tools::run_query(
                    ctx,
                    session,
                    query,
                    None,
                    acknowledged,
                    Some(TOOL_TIMEOUT_MS),
                    QuerySource::Ai,
                )
                .await
                .map(|result| format_query_result(&result, redaction))
                .map_err(|error| withhold_values(error, query, redaction))
            }
            Err(e) => Err(e),
        },
        other => Err(format!("Unknown tool: {other}")),
    };

    ToolOutcome::from_result(result)
}

async fn list_connections(
    ctx: &AgentToolContext,
    scope: &HashSet<String>,
) -> Result<String, String> {
    let sessions = ctx.session_manager.list_sessions().await;
    let mut out = Vec::with_capacity(sessions.len());
    for (session_id, display_name) in sessions {
        let id = session_id.0.to_string();
        let driver = match ctx.session_manager.get_driver(session_id).await {
            Ok(driver) => driver.driver_id().to_string(),
            Err(_) => continue,
        };
        let environment = ctx
            .session_manager
            .get_environment(session_id)
            .await
            .unwrap_or_else(|_| "development".to_string());
        out.push(json!({
            "id": id,
            "name": display_name,
            "alias": normalize_alias(&display_name),
            "driver": driver,
            "environment": environment,
            "in_scope": scope.contains(&id),
        }));
    }
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

/// Builds the alias map from the connections already granted to this run;
/// reaching a new connection must go through the scope gate first.
async fn run_federated_query(
    ctx: &AgentToolContext,
    scope: &HashSet<String>,
    query: &str,
    redact_sensitive: bool,
) -> Result<String, String> {
    let sources: Vec<(String, SessionId)> = ctx
        .session_manager
        .list_sessions()
        .await
        .into_iter()
        .filter(|(session_id, _)| scope.contains(&session_id.0.to_string()))
        .map(|(session_id, display_name)| (display_name, session_id))
        .collect();

    let redaction = match redact_sensitive {
        true if hides_sensitive_values("duckdb", query) => Redaction::AllText,
        true => Redaction::SensitiveColumns,
        false => Redaction::None,
    };
    let (result, meta) = agent_tools::run_federated_query(
        ctx,
        &sources,
        query,
        Some(TOOL_TIMEOUT_MS),
        QuerySource::Ai,
    )
    .await
    .map_err(|error| withhold_values(error, query, redaction))?;

    let mut payload = query_result_payload(&result, redaction);
    payload["sources"] = Value::Array(
        meta.source_results
            .iter()
            .map(|s| {
                json!({
                    "alias": s.alias,
                    "table": s.table,
                    "row_count": s.row_count,
                    "row_limit_hit": s.row_limit_hit,
                })
            })
            .collect(),
    );
    Ok(payload.to_string())
}

fn parse_namespace(input: &Value) -> Result<Namespace, String> {
    Ok(Namespace {
        database: require_str(input, "database")?.to_string(),
        schema: input["schema"].as_str().map(String::from),
    })
}

fn require_str<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Missing required argument `{key}`"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Redaction {
    /// The user opted in to sharing sensitive columns.
    None,
    SensitiveColumns,
    /// The query renames or combines a sensitive column, so the name of a result
    /// column no longer tells what it holds.
    AllText,
}

async fn redaction_for(
    ctx: &AgentToolContext,
    session: SessionId,
    query: &str,
    redact_sensitive: bool,
) -> Redaction {
    if !redact_sensitive {
        return Redaction::None;
    }
    match ctx.session_manager.get_driver(session).await {
        Ok(driver) if !hides_sensitive_values(driver.driver_id(), query) => {
            Redaction::SensitiveColumns
        }
        _ => Redaction::AllText,
    }
}

/// Numbers and booleans stay, so that counting still answers.
fn withhold_text(value: Value) -> Value {
    match value {
        Value::String(_) | Value::Array(_) | Value::Object(_) => {
            Value::String("<redacted>".to_string())
        }
        other => other,
    }
}

/// An error can quote the value that it stumbles on: a failed conversion, a
/// duplicate key. What the query itself says stays.
fn withhold_values(error: String, query: &str, redaction: Redaction) -> String {
    const PAIRS: [(char, char); 5] = [
        ('\'', '\''),
        ('"', '"'),
        ('`', '`'),
        ('(', ')'),
        ('\u{ab}', '\u{bb}'),
    ];
    if redaction != Redaction::AllText {
        return error;
    }
    let mut kept = String::with_capacity(error.len());
    let mut rest = error.as_str();
    while let Some((at, open)) = rest
        .char_indices()
        .find(|(_, c)| PAIRS.iter().any(|(open, _)| open == c))
    {
        let start = at + open.len_utf8();
        let (_, close) = PAIRS[PAIRS.iter().position(|pair| pair.0 == open).unwrap_or(0)];
        // The value may hold the same character: up to the last one, then.
        let end = rest[start..]
            .rfind(close)
            .map_or(rest.len(), |end| start + end);
        let first_end = rest[start..].find(close).map_or(end, |end| start + end);
        let quoted = &rest[start..first_end];
        kept.push_str(&rest[..start]);
        if !quoted.trim().is_empty() && query.contains(quoted) {
            kept.push_str(quoted);
            rest = &rest[first_end..];
        } else {
            kept.push_str("<redacted>");
            rest = &rest[end..];
        }
        if let Some(after) = rest.strip_prefix(close) {
            kept.push(close);
            rest = after;
        }
    }
    kept.push_str(rest);
    kept
}

/// Rows sent back to the model: sensitive columns masked (unless the user
/// opted in to sharing them), long cells clamped, row count capped.
fn format_query_result(result: &QueryResult, redaction: Redaction) -> String {
    query_result_payload(result, redaction).to_string()
}

fn query_result_payload(result: &QueryResult, redaction: Redaction) -> Value {
    let sensitive: Vec<bool> = result
        .columns
        .iter()
        .map(|c| redaction != Redaction::None && crate::redaction::is_sensitive_column(&c.name))
        .collect();
    let total = result.rows.len();
    let rows: Vec<Vec<Value>> = result
        .rows
        .iter()
        .take(MAX_ROWS_TO_MODEL)
        .map(|row| {
            row.values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    if sensitive.get(i).copied().unwrap_or(false) {
                        Value::String("<redacted>".to_string())
                    } else if redaction == Redaction::AllText {
                        withhold_text(v.to_json())
                    } else {
                        clamp_cell(v.to_json())
                    }
                })
                .collect()
        })
        .collect();

    let mut payload = json!({
        "columns": result.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        "rows": rows,
        "row_count": total,
        "truncated": total > MAX_ROWS_TO_MODEL,
        "affected_rows": result.affected_rows,
    });
    if redaction == Redaction::AllText {
        payload["note"] = Value::String(
            "Text is withheld: the query uses a sensitive column other than as a plain column. \
             Select columns under their own name, without `*` in a set operation, to read the \
             others."
                .to_string(),
        );
    }
    payload
}

fn clamp_cell(value: Value) -> Value {
    match value {
        Value::String(s) if s.chars().count() > MAX_CELL_CHARS => {
            let clamped: String = s.chars().take(MAX_CELL_CHARS).collect();
            Value::String(format!("{clamped}…"))
        }
        other => other,
    }
}

/// Same posture as the schema context sent to the text assistant: the model
/// never sees sensitive column names.
fn redact_schema_value(mut schema: Value) -> Value {
    if let Some(columns) = schema["columns"].as_array_mut() {
        for column in columns {
            let is_sensitive = column["name"]
                .as_str()
                .is_some_and(crate::redaction::is_sensitive_column);
            if is_sensitive {
                column["name"] = Value::String("<redacted>".to_string());
            }
        }
    }
    schema
}

#[cfg(test)]
mod tests {
    use qore_core::{ColumnInfo, Row};

    use super::*;

    #[test]
    fn an_error_does_not_tell_a_sensitive_value() {
        let withheld = |error: &str, query: &str| {
            assert!(hides_sensitive_values("postgres", query), "{query}");
            withhold_values(error.into(), query, Redaction::AllText)
        };
        let cast = "SELECT CAST(password AS integer) FROM users";
        for (error, query, expected) in [
            (
                "invalid input syntax for type integer: \"hun\"ter2\"",
                cast,
                "invalid input syntax for type integer: \"<redacted>\"",
            ),
            (
                "Could not convert string 'it's me' to INT32",
                "SELECT 1 FROM users WHERE password::integer = 1",
                "Could not convert string '<redacted>' to INT32",
            ),
            (
                "Key (password)=(hunter2) already exists.",
                "INSERT INTO copies (password) SELECT password || '' FROM users",
                "Key (password)=(<redacted>) already exists.",
            ),
            (
                "function \"CAST\" failed on \"users\"",
                cast,
                "function \"CAST\" failed on \"users\"",
            ),
        ] {
            assert_eq!(withheld(error, query), expected);
        }
    }

    #[test]
    fn a_renamed_sensitive_column_leaves_only_the_numbers() {
        let column = |name: &str| ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: false,
            masked: false,
        };
        let result = QueryResult {
            columns: vec![column("x"), column("total")],
            rows: vec![Row {
                values: vec![
                    qore_core::Value::Text("a@b.c".into()),
                    qore_core::Value::Int(3),
                ],
            }],
            affected_rows: None,
            execution_time_ms: 1.0,
        };
        let sent = |redaction| query_result_payload(&result, redaction)["rows"].clone();
        assert_eq!(sent(Redaction::AllText), json!([["<redacted>", 3]]));
        assert_eq!(sent(Redaction::None), json!([["a@b.c", 3]]));
    }

    #[test]
    fn query_result_masks_sensitive_columns_and_caps_rows() {
        let result = QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "email".into(),
                    data_type: "text".into(),
                    nullable: false,
                    masked: false,
                },
                ColumnInfo {
                    name: "city".into(),
                    data_type: "text".into(),
                    nullable: false,
                    masked: false,
                },
            ],
            rows: (0..60)
                .map(|i| Row {
                    values: vec![
                        qore_core::Value::Text("a@b.c".to_string()),
                        qore_core::Value::Text(format!("city-{i}")),
                    ],
                })
                .collect(),
            affected_rows: None,
            execution_time_ms: 1.0,
        };
        let payload: Value =
            serde_json::from_str(&format_query_result(&result, Redaction::SensitiveColumns))
                .unwrap();
        assert_eq!(payload["rows"].as_array().unwrap().len(), MAX_ROWS_TO_MODEL);
        assert_eq!(payload["row_count"], 60);
        assert_eq!(payload["truncated"], true);
        assert_eq!(payload["rows"][0][0], "<redacted>");
        assert_eq!(payload["rows"][0][1], "city-0");

        let opted_in: Value =
            serde_json::from_str(&format_query_result(&result, Redaction::None)).unwrap();
        assert_eq!(opted_in["rows"][0][0], "a@b.c");
    }

    #[test]
    fn schema_redaction_masks_sensitive_column_names() {
        let schema = json!({
            "columns": [
                { "name": "password", "data_type": "text" },
                { "name": "city", "data_type": "text" }
            ]
        });
        let redacted = redact_schema_value(schema);
        assert_eq!(redacted["columns"][0]["name"], "<redacted>");
        assert_eq!(redacted["columns"][1]["name"], "city");
    }
}
