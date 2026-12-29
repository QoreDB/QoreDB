// SPDX-License-Identifier: Apache-2.0

pub mod batch;
pub mod capture;

use std::sync::Arc;

use qore_core::{DataEngine, QueryResult, SessionId};
use qore_drivers::session_manager::SessionManager;

use crate::interceptor::{
    InterceptorPipeline, QueryContext, QueryExecutionResult, SafetyAction, map_environment,
};

/// The interface recognises this message and says it in its own language.
pub const ROW_NOT_FOUND: &str = "ROW_NOT_FOUND";
const READ_ONLY_BLOCKED: &str = "Operation blocked: read-only mode";
const MUTATIONS_NOT_SUPPORTED: &str = "Mutations are not supported by this driver";
const DANGEROUS_BLOCKED: &str = "Dangerous query blocked: confirmation required";
const SAFETY_RULE_BLOCKED: &str = "Query blocked by safety rule";

/// A write that finds no row has done nothing: the row was deleted, or its key
/// changed, since it was read.
pub fn check_row_found(result: QueryResult) -> Result<QueryResult, String> {
    if result.affected_rows == Some(0) {
        return Err(ROW_NOT_FOUND.to_string());
    }
    Ok(result)
}

pub async fn check_update_masking(
    session_manager: &SessionManager,
    session: SessionId,
    table: &str,
    primary_key: &qore_core::RowData,
    data: &qore_core::RowData,
) -> Result<(), String> {
    if let Some(masking) = session_manager.masking(session).await {
        crate::masking_guard::check_row_update(&masking.config, table, primary_key, data)?;
    }
    Ok(())
}

pub struct MutationPreflight {
    pub driver: Arc<dyn DataEngine>,
    pub context: QueryContext,
    pub environment: String,
    pub safety_warning: Option<String>,
}

pub async fn preflight(
    session_manager: &SessionManager,
    interceptor: &InterceptorPipeline,
    session: SessionId,
    session_id: &str,
    query_preview: &str,
    database: &str,
    acknowledged: bool,
) -> Result<MutationPreflight, String> {
    let read_only = session_manager
        .is_read_only(session)
        .await
        .map_err(|e| e.sanitized_message())?;
    if read_only {
        return Err(READ_ONLY_BLOCKED.to_string());
    }

    let driver = session_manager
        .get_driver(session)
        .await
        .map_err(|e| e.sanitized_message())?;
    if !driver.capabilities().mutations {
        return Err(MUTATIONS_NOT_SUPPORTED.to_string());
    }

    let environment = session_manager
        .get_environment(session)
        .await
        .unwrap_or_else(|_| "development".to_string());
    let interceptor_env = map_environment(&environment);

    let context = interceptor.build_context(
        session_id,
        query_preview,
        driver.driver_id(),
        interceptor_env,
        read_only,
        acknowledged,
        Some(database),
        None,
        true,
    );

    let safety_result = interceptor.pre_execute(&context);
    if !safety_result.allowed {
        interceptor.post_execute(
            &context,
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
        return Err(error_msg);
    }

    let safety_warning = if matches!(safety_result.action, SafetyAction::Warn) {
        safety_result.triggered_rule.clone()
    } else {
        None
    };

    Ok(MutationPreflight {
        driver,
        context,
        environment,
        safety_warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_that_finds_no_row_is_an_error() {
        let written = |count| check_row_found(QueryResult::with_affected_rows(count, 0.0));
        assert_eq!(written(0).unwrap_err(), ROW_NOT_FOUND);
        assert!(written(1).is_ok());
    }
}
