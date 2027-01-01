// SPDX-License-Identifier: Apache-2.0

//! Commands for viewing definitions, dropping, and toggling database triggers and events.

use serde::Serialize;
use std::sync::Arc;
use tauri::State;
use tracing::instrument;

use super::{SharedStateExt, parse_session_id};
use crate::engine::types::{
    EventDefinition, EventOperationResult, Namespace, TriggerDefinition, TriggerOperationResult,
};
use crate::interceptor::{
    Environment, InterceptorPipeline, QueryContext, QueryExecutionResult, SafetyAction,
    map_environment,
};

const READ_ONLY_BLOCKED: &str = "Operation blocked: read-only mode";
const TRIGGERS_NOT_SUPPORTED: &str = "Trigger operations are not supported by this driver";
const EVENTS_NOT_SUPPORTED: &str = "Event operations are not supported by this driver";
const DANGEROUS_BLOCKED: &str = "Dangerous query blocked: confirmation required";
const SAFETY_RULE_BLOCKED: &str = "Query blocked by safety rule";

#[derive(Debug, Serialize)]
pub struct TriggerDefinitionResponse {
    pub success: bool,
    pub definition: Option<TriggerDefinition>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TriggerDropResponse {
    pub success: bool,
    pub result: Option<TriggerOperationResult>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TriggerToggleResponse {
    pub success: bool,
    pub result: Option<TriggerOperationResult>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EventDefinitionResponse {
    pub success: bool,
    pub definition: Option<EventDefinition>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EventDropResponse {
    pub success: bool,
    pub result: Option<EventOperationResult>,
    pub error: Option<String>,
}

#[tauri::command]
#[instrument(
    skip(state),
    fields(session_id = %session_id, database = %database, schema = ?schema, trigger_name = %trigger_name)
)]
pub async fn get_trigger_definition(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    trigger_name: String,
) -> Result<TriggerDefinitionResponse, String> {
    let session_manager = state.session_manager().await;
    let session = parse_session_id(&session_id)?;

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    if !driver.supports_triggers() {
        return Ok(TriggerDefinitionResponse {
            success: false,
            definition: None,
            error: Some(TRIGGERS_NOT_SUPPORTED.to_string()),
        });
    }

    let namespace = Namespace { database, schema };

    match driver
        .get_trigger_definition(session, &namespace, &trigger_name)
        .await
    {
        Ok(def) => Ok(TriggerDefinitionResponse {
            success: true,
            definition: Some(def),
            error: None,
        }),
        Err(e) => Ok(TriggerDefinitionResponse {
            success: false,
            definition: None,
            error: Some(e.sanitized_message()),
        }),
    }
}

/// The rule that only warns, or why the action is refused, which is recorded.
fn check_safety(
    interceptor: &InterceptorPipeline,
    context: &QueryContext,
) -> Result<Option<String>, String> {
    let checked = interceptor.pre_execute(context);
    if checked.allowed {
        return Ok(match checked.action {
            SafetyAction::Warn => checked.triggered_rule,
            _ => None,
        });
    }
    interceptor.post_execute(
        context,
        &QueryExecutionResult {
            success: false,
            error: checked.message.clone(),
            execution_time_ms: 0.0,
            row_count: None,
        },
        true,
        checked.triggered_rule.as_deref(),
    );
    let reason = checked.message.unwrap_or_default();
    Err(match checked.action {
        SafetyAction::Block => format!("{SAFETY_RULE_BLOCKED}: {reason}"),
        SafetyAction::RequireConfirmation => format!("{DANGEROUS_BLOCKED}: {reason}"),
        SafetyAction::Warn => "Warning triggered".to_string(),
    })
}

/// Drops a trigger with safety interceptor integration
#[tauri::command]
#[instrument(
    skip(state),
    fields(session_id = %session_id, database = %database, schema = ?schema, trigger_name = %trigger_name)
)]
pub async fn drop_trigger(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    trigger_name: String,
    table_name: String,
    acknowledged_dangerous: Option<bool>,
    confirmation_token: Option<String>,
) -> Result<TriggerDropResponse, String> {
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
        return Ok(TriggerDropResponse {
            success: false,
            result: None,
            error: Some(READ_ONLY_BLOCKED.to_string()),
        });
    }

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    if !driver.supports_triggers() {
        return Ok(TriggerDropResponse {
            success: false,
            result: None,
            error: Some(TRIGGERS_NOT_SUPPORTED.to_string()),
        });
    }

    let environment = session_manager
        .get_environment(session)
        .await
        .unwrap_or_else(|_| "development".to_string());
    let interceptor_env = map_environment(&environment);

    let query_preview = format!("DROP TRIGGER {}.{}", database, trigger_name);

    let interceptor_context = interceptor.build_context(
        &session_id,
        &query_preview,
        driver.driver_id(),
        interceptor_env,
        read_only,
        acknowledged,
        Some(&database),
        None,
        false,
    );

    let safety_warning = match check_safety(&interceptor, &interceptor_context) {
        Ok(warning) => warning,
        Err(error) => {
            return Ok(TriggerDropResponse {
                success: false,
                result: None,
                error: Some(error),
            });
        }
    };

    let namespace = Namespace { database, schema };

    match driver
        .drop_trigger(session, &namespace, &trigger_name, &table_name)
        .await
    {
        Ok(result) => {
            interceptor.post_execute(
                &interceptor_context,
                &QueryExecutionResult {
                    success: result.success,
                    error: None,
                    execution_time_ms: result.execution_time_ms,
                    row_count: None,
                },
                false,
                safety_warning.as_deref(),
            );
            Ok(TriggerDropResponse {
                success: true,
                result: Some(result),
                error: None,
            })
        }
        Err(e) => {
            interceptor.post_execute(
                &interceptor_context,
                &QueryExecutionResult {
                    success: false,
                    error: Some(e.sanitized_message()),
                    execution_time_ms: 0.0,
                    row_count: None,
                },
                false,
                safety_warning.as_deref(),
            );
            Ok(TriggerDropResponse {
                success: false,
                result: None,
                error: Some(e.sanitized_message()),
            })
        }
    }
}

#[tauri::command]
#[instrument(
    skip(state),
    fields(session_id = %session_id, database = %database, schema = ?schema, trigger_name = %trigger_name, enable = %enable)
)]
pub async fn toggle_trigger(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    trigger_name: String,
    table_name: String,
    enable: bool,
    acknowledged_dangerous: Option<bool>,
    confirmation_token: Option<String>,
) -> Result<TriggerToggleResponse, String> {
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
        return Ok(TriggerToggleResponse {
            success: false,
            result: None,
            error: Some(READ_ONLY_BLOCKED.to_string()),
        });
    }

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    if !driver.supports_triggers() {
        return Ok(TriggerToggleResponse {
            success: false,
            result: None,
            error: Some(TRIGGERS_NOT_SUPPORTED.to_string()),
        });
    }

    let environment = session_manager
        .get_environment(session)
        .await
        .unwrap_or_else(|_| "development".to_string());
    // The rules only warn of an ALTER, and this one changes what every write does.
    if matches!(map_environment(&environment), Environment::Production) && !acknowledged {
        return Ok(TriggerToggleResponse {
            success: false,
            result: None,
            error: Some(DANGEROUS_BLOCKED.to_string()),
        });
    }
    let action = if enable { "ENABLE" } else { "DISABLE" };
    let interceptor_context = interceptor.build_context(
        &session_id,
        &format!("ALTER TABLE {table_name} {action} TRIGGER {trigger_name}"),
        driver.driver_id(),
        map_environment(&environment),
        read_only,
        acknowledged,
        Some(&database),
        None,
        false,
    );
    let safety_warning = match check_safety(&interceptor, &interceptor_context) {
        Ok(warning) => warning,
        Err(error) => {
            return Ok(TriggerToggleResponse {
                success: false,
                result: None,
                error: Some(error),
            });
        }
    };

    let namespace = Namespace { database, schema };
    let toggled = driver
        .toggle_trigger(session, &namespace, &trigger_name, &table_name, enable)
        .await
        .map_err(|e| e.sanitized_message());
    interceptor.post_execute(
        &interceptor_context,
        &QueryExecutionResult {
            success: toggled.as_ref().is_ok_and(|result| result.success),
            error: toggled.as_ref().err().cloned(),
            execution_time_ms: toggled.as_ref().map_or(0.0, |r| r.execution_time_ms),
            row_count: None,
        },
        false,
        safety_warning.as_deref(),
    );
    Ok(TriggerToggleResponse {
        success: toggled.is_ok(),
        error: toggled.as_ref().err().cloned(),
        result: toggled.ok(),
    })
}

#[tauri::command]
#[instrument(
    skip(state),
    fields(session_id = %session_id, database = %database, schema = ?schema, event_name = %event_name)
)]
pub async fn get_event_definition(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    event_name: String,
) -> Result<EventDefinitionResponse, String> {
    let session_manager = state.session_manager().await;
    let session = parse_session_id(&session_id)?;

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    if !driver.supports_events() {
        return Ok(EventDefinitionResponse {
            success: false,
            definition: None,
            error: Some(EVENTS_NOT_SUPPORTED.to_string()),
        });
    }

    let namespace = Namespace { database, schema };

    match driver
        .get_event_definition(session, &namespace, &event_name)
        .await
    {
        Ok(def) => Ok(EventDefinitionResponse {
            success: true,
            definition: Some(def),
            error: None,
        }),
        Err(e) => Ok(EventDefinitionResponse {
            success: false,
            definition: None,
            error: Some(e.sanitized_message()),
        }),
    }
}

/// Drops a scheduled event with safety interceptor integration
#[tauri::command]
#[instrument(
    skip(state),
    fields(session_id = %session_id, database = %database, schema = ?schema, event_name = %event_name)
)]
pub async fn drop_event(
    state: State<'_, crate::SharedState>,
    session_id: String,
    database: String,
    schema: Option<String>,
    event_name: String,
    acknowledged_dangerous: Option<bool>,
    confirmation_token: Option<String>,
) -> Result<EventDropResponse, String> {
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
        return Ok(EventDropResponse {
            success: false,
            result: None,
            error: Some(READ_ONLY_BLOCKED.to_string()),
        });
    }

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;

    if !driver.supports_events() {
        return Ok(EventDropResponse {
            success: false,
            result: None,
            error: Some(EVENTS_NOT_SUPPORTED.to_string()),
        });
    }

    let environment = session_manager
        .get_environment(session)
        .await
        .unwrap_or_else(|_| "development".to_string());
    let interceptor_env = map_environment(&environment);

    let query_preview = format!("DROP EVENT {}.{}", database, event_name);

    let interceptor_context = interceptor.build_context(
        &session_id,
        &query_preview,
        driver.driver_id(),
        interceptor_env,
        read_only,
        acknowledged,
        Some(&database),
        None,
        false,
    );

    let safety_warning = match check_safety(&interceptor, &interceptor_context) {
        Ok(warning) => warning,
        Err(error) => {
            return Ok(EventDropResponse {
                success: false,
                result: None,
                error: Some(error),
            });
        }
    };

    let namespace = Namespace { database, schema };

    match driver.drop_event(session, &namespace, &event_name).await {
        Ok(result) => {
            interceptor.post_execute(
                &interceptor_context,
                &QueryExecutionResult {
                    success: result.success,
                    error: None,
                    execution_time_ms: result.execution_time_ms,
                    row_count: None,
                },
                false,
                safety_warning.as_deref(),
            );
            Ok(EventDropResponse {
                success: true,
                result: Some(result),
                error: None,
            })
        }
        Err(e) => {
            interceptor.post_execute(
                &interceptor_context,
                &QueryExecutionResult {
                    success: false,
                    error: Some(e.sanitized_message()),
                    execution_time_ms: 0.0,
                    row_count: None,
                },
                false,
                safety_warning.as_deref(),
            );
            Ok(EventDropResponse {
                success: false,
                result: None,
                error: Some(e.sanitized_message()),
            })
        }
    }
}
