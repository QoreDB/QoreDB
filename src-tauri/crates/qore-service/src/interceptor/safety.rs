// SPDX-License-Identifier: Apache-2.0

//! Safety Rules Engine
//!
//! Enforces safety rules to prevent dangerous or unauthorized queries.
//! Supports both built-in and custom rules.

use parking_lot::RwLock;
use regex::Regex;
use tracing::{debug, info, warn};

use super::types::{
    BuiltinRuleOverride, Environment, QueryContext, QueryOperationType, SafetyAction,
    SafetyCheckResult, SafetyRule,
};

fn get_builtin_rules() -> Vec<SafetyRule> {
    vec![
        SafetyRule {
            id: "builtin-no-drop-production".to_string(),
            name: "Block DROP in Production".to_string(),
            description: "Prevents DROP statements in production environments".to_string(),
            enabled: true,
            environments: vec![Environment::Production],
            operations: vec![QueryOperationType::Drop],
            action: SafetyAction::Block,
            pattern: None,
            builtin: true,
        },
        SafetyRule {
            id: "builtin-no-truncate-production".to_string(),
            name: "Block TRUNCATE in Production".to_string(),
            description: "Prevents TRUNCATE statements in production environments".to_string(),
            enabled: true,
            environments: vec![Environment::Production],
            operations: vec![QueryOperationType::Truncate],
            action: SafetyAction::Block,
            pattern: None,
            builtin: true,
        },
        SafetyRule {
            id: "builtin-confirm-delete-production".to_string(),
            name: "Confirm DELETE in Production".to_string(),
            description: "Requires confirmation for DELETE statements in production".to_string(),
            enabled: true,
            environments: vec![Environment::Production],
            operations: vec![QueryOperationType::Delete],
            action: SafetyAction::RequireConfirmation,
            pattern: None,
            builtin: true,
        },
        SafetyRule {
            id: "builtin-confirm-update-no-where".to_string(),
            name: "Confirm UPDATE without WHERE".to_string(),
            description: "Requires confirmation for UPDATE statements without WHERE clause"
                .to_string(),
            enabled: true,
            environments: vec![Environment::Production, Environment::Staging],
            operations: vec![QueryOperationType::Update],
            action: SafetyAction::RequireConfirmation,
            pattern: None,
            builtin: true,
        },
        SafetyRule {
            id: "builtin-confirm-delete-no-where".to_string(),
            name: "Confirm DELETE without WHERE".to_string(),
            description: "Requires confirmation for DELETE statements without WHERE clause"
                .to_string(),
            enabled: true,
            environments: vec![Environment::Production, Environment::Staging],
            operations: vec![QueryOperationType::Delete],
            action: SafetyAction::RequireConfirmation,
            pattern: None,
            builtin: true,
        },
        SafetyRule {
            id: "builtin-warn-alter-production".to_string(),
            name: "Warn ALTER in Production".to_string(),
            description: "Warns before ALTER statements in production".to_string(),
            enabled: true,
            environments: vec![Environment::Production],
            operations: vec![QueryOperationType::Alter],
            action: SafetyAction::Warn,
            pattern: None,
            builtin: true,
        },
    ]
}

fn strictness(result: &SafetyCheckResult) -> u8 {
    match result.action {
        SafetyAction::Warn => 0,
        SafetyAction::RequireConfirmation => 1,
        SafetyAction::Block => 2,
    }
}

/// Safety rules engine
pub struct SafetyEngine {
    /// Built-in rules (always present, can be disabled)
    builtin_rules: RwLock<Vec<SafetyRule>>,
    custom_rules: RwLock<Vec<SafetyRule>>,
    enabled: RwLock<bool>,
    pattern_cache: RwLock<std::collections::HashMap<String, Regex>>,
}

impl SafetyEngine {
    pub fn new() -> Self {
        Self {
            builtin_rules: RwLock::new(get_builtin_rules()),
            custom_rules: RwLock::new(Vec::new()),
            enabled: RwLock::new(true),
            pattern_cache: RwLock::new(std::collections::HashMap::new()),
        }
    }

    pub fn load_rules(&self, rules: Vec<SafetyRule>) {
        let mut custom = self.custom_rules.write();
        *custom = rules.into_iter().filter(|r| !r.builtin).collect();

        self.pattern_cache.write().clear();

        info!("Loaded {} custom safety rules", custom.len());
    }

    /// Apply persisted enabled state for built-in rules
    pub fn apply_builtin_overrides(&self, overrides: &[BuiltinRuleOverride]) {
        let mut builtin = self.builtin_rules.write();
        for override_entry in overrides {
            if let Some(rule) = builtin.iter_mut().find(|r| r.id == override_entry.id) {
                rule.enabled = override_entry.enabled;
            }
        }
    }

    pub fn add_rule(&self, rule: SafetyRule) -> Result<(), String> {
        if rule.builtin {
            return Err("Cannot add built-in rules".to_string());
        }

        if let Some(ref pattern) = rule.pattern {
            if let Err(e) = Regex::new(pattern) {
                return Err(format!("Invalid regex pattern: {}", e));
            }
        }

        let mut custom = self.custom_rules.write();

        if custom.iter().any(|r| r.id == rule.id) {
            return Err(format!("Rule with ID '{}' already exists", rule.id));
        }

        custom.push(rule);

        self.pattern_cache.write().clear();

        Ok(())
    }

    pub fn update_rule(&self, rule: SafetyRule) -> Result<(), String> {
        if let Some(ref pattern) = rule.pattern {
            if let Err(e) = Regex::new(pattern) {
                return Err(format!("Invalid regex pattern: {}", e));
            }
        }

        if rule.builtin {
            // Built-in rules only expose `enabled` for mutation.
            let mut builtin = self.builtin_rules.write();
            if let Some(existing) = builtin.iter_mut().find(|r| r.id == rule.id) {
                existing.enabled = rule.enabled;
                return Ok(());
            }
            return Err(format!("Built-in rule with ID '{}' not found", rule.id));
        }

        let mut custom = self.custom_rules.write();

        if let Some(existing) = custom.iter_mut().find(|r| r.id == rule.id) {
            *existing = rule;
            self.pattern_cache.write().clear();
            Ok(())
        } else {
            Err(format!("Rule with ID '{}' not found", rule.id))
        }
    }

    pub fn remove_rule(&self, rule_id: &str) -> Result<(), String> {
        let mut custom = self.custom_rules.write();
        let initial_len = custom.len();
        custom.retain(|r| r.id != rule_id);

        if custom.len() == initial_len {
            if self.builtin_rules.read().iter().any(|r| r.id == rule_id) {
                return Err("Cannot remove built-in rules".to_string());
            }
            return Err(format!("Rule with ID '{}' not found", rule_id));
        }

        self.pattern_cache.write().clear();

        Ok(())
    }

    /// Get all rules (built-in + custom)
    pub fn get_rules(&self) -> Vec<SafetyRule> {
        let custom = self.custom_rules.read();
        let mut all_rules = self.builtin_rules.read().clone();
        all_rules.extend(custom.iter().cloned());
        all_rules
    }

    pub fn set_enabled(&self, enabled: bool) {
        *self.enabled.write() = enabled;
        info!(
            "Safety checking {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }

    pub fn is_enabled(&self) -> bool {
        *self.enabled.read()
    }

    /// Check a query against safety rules
    pub fn check(&self, context: &QueryContext) -> SafetyCheckResult {
        if !self.is_enabled() {
            return SafetyCheckResult::allowed();
        }

        let builtin = self.builtin_rules.read();
        let custom = self.custom_rules.read();
        let all_rules: Vec<&SafetyRule> = builtin
            .iter()
            .chain(custom.iter())
            .filter(|r| r.enabled)
            .collect();

        // The strictest match wins, and the first one among equals: a built-in
        // warning must not hide a custom rule that blocks.
        let mut strictest: Option<SafetyCheckResult> = None;
        for rule in all_rules {
            if let Some(result) = self.check_rule(rule, context) {
                debug!("Safety rule '{}' triggered for query", rule.name);
                if strictest
                    .as_ref()
                    .is_none_or(|kept| strictness(&result) > strictness(kept))
                {
                    strictest = Some(result);
                }
            }
        }

        strictest.unwrap_or_else(SafetyCheckResult::allowed)
    }

    fn check_rule(&self, rule: &SafetyRule, context: &QueryContext) -> Option<SafetyCheckResult> {
        if !rule.environments.contains(&context.environment) {
            return None;
        }

        // Empty `operations` means match-all.
        if !rule.operations.is_empty() && !rule.operations.contains(&context.operation_type) {
            return None;
        }

        // Built-in no-WHERE rules rely on the AST safety analysis (`context.is_dangerous`),
        // which accurately handles WHERE clauses, trailing semicolons, and data-modifying CTEs.
        if matches!(
            rule.id.as_str(),
            "builtin-confirm-update-no-where" | "builtin-confirm-delete-no-where"
        ) && !context.is_dangerous
        {
            return None;
        }

        if let Some(ref pattern_str) = rule.pattern {
            if !self.matches_pattern(pattern_str, &context.query) {
                return None;
            }
        }

        let message = format!("{}: {}", rule.name, rule.description);

        Some(match rule.action {
            SafetyAction::Block => SafetyCheckResult::blocked(rule.id.clone(), message),
            SafetyAction::RequireConfirmation => {
                if context.acknowledged {
                    SafetyCheckResult::warning(rule.id.clone(), message)
                } else {
                    SafetyCheckResult::needs_confirmation(rule.id.clone(), message)
                }
            }
            SafetyAction::Warn => SafetyCheckResult::warning(rule.id.clone(), message),
        })
    }

    fn matches_pattern(&self, pattern: &str, query: &str) -> bool {
        {
            let cache = self.pattern_cache.read();
            if let Some(regex) = cache.get(pattern) {
                return regex.is_match(query);
            }
        }

        match Regex::new(&format!("(?i){}", pattern)) {
            Ok(regex) => {
                let matches = regex.is_match(query);
                self.pattern_cache
                    .write()
                    .insert(pattern.to_string(), regex);
                matches
            }
            Err(e) => {
                warn!("Invalid regex pattern '{}': {}", pattern, e);
                false
            }
        }
    }
}

impl Default for SafetyEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_context(env: Environment, op: QueryOperationType, query: &str) -> QueryContext {
        let is_dangerous = qore_sql::safety::analyze_sql("postgres", query)
            .map(|a| a.is_dangerous)
            .unwrap_or_else(|_| op.is_destructive());
        QueryContext {
            session_id: "test".to_string(),
            query: query.to_string(),
            environment: env,
            driver_id: "postgres".to_string(),
            database: None,
            operation_type: op,
            is_mutation: op.is_mutation(),
            is_dangerous,
            acknowledged: false,
            read_only: false,
            source: super::super::types::QuerySource::User,
        }
    }

    #[test]
    fn test_block_drop_production() {
        let engine = SafetyEngine::new();
        let context = make_context(
            Environment::Production,
            QueryOperationType::Drop,
            "DROP TABLE users",
        );

        let result = engine.check(&context);
        assert!(!result.allowed);
        assert!(matches!(result.action, SafetyAction::Block));
    }

    #[test]
    fn test_allow_drop_development() {
        let engine = SafetyEngine::new();
        let context = make_context(
            Environment::Development,
            QueryOperationType::Drop,
            "DROP TABLE test",
        );

        let result = engine.check(&context);
        assert!(result.allowed);
    }

    #[test]
    fn test_confirm_delete_production() {
        let engine = SafetyEngine::new();
        let context = make_context(
            Environment::Production,
            QueryOperationType::Delete,
            "DELETE FROM users WHERE id = 1",
        );

        let result = engine.check(&context);
        assert!(!result.allowed);
        assert!(result.requires_confirmation);
    }

    #[test]
    fn test_update_with_where_allowed_in_staging_and_production() {
        let engine = SafetyEngine::new();
        for env in [Environment::Staging, Environment::Production] {
            let context = make_context(
                env,
                QueryOperationType::Update,
                "UPDATE users SET name = 'x' WHERE id = 1",
            );
            let result = engine.check(&context);
            assert!(
                result.allowed,
                "UPDATE with WHERE should be allowed in {env:?}"
            );
        }
    }

    #[test]
    fn test_update_without_where_with_semicolon_requires_confirmation() {
        let engine = SafetyEngine::new();
        for env in [Environment::Staging, Environment::Production] {
            let context = make_context(
                env,
                QueryOperationType::Update,
                "UPDATE users SET name = 'x';",
            );
            let result = engine.check(&context);
            assert!(
                !result.allowed,
                "UPDATE without WHERE should require confirmation in {env:?}"
            );
            assert!(result.requires_confirmation);
            assert_eq!(
                result.triggered_rule.as_deref(),
                Some("builtin-confirm-update-no-where")
            );
        }
    }

    #[test]
    fn test_delete_without_where_with_semicolon_in_staging_requires_confirmation() {
        let engine = SafetyEngine::new();
        let context = make_context(
            Environment::Staging,
            QueryOperationType::Delete,
            "DELETE FROM users;",
        );
        let result = engine.check(&context);
        assert!(!result.allowed);
        assert!(result.requires_confirmation);
        assert_eq!(
            result.triggered_rule.as_deref(),
            Some("builtin-confirm-delete-no-where")
        );

        let safe_context = make_context(
            Environment::Staging,
            QueryOperationType::Delete,
            "DELETE FROM users WHERE id = 1;",
        );
        assert!(engine.check(&safe_context).allowed);
    }

    #[test]
    fn test_modifying_cte_without_where_triggers_safety_rule_via_pipeline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pipeline = super::super::pipeline::InterceptorPipeline::new(dir.path().to_path_buf());
        let query = "WITH d AS (DELETE FROM users RETURNING *) SELECT * FROM d;";
        let analysis = qore_sql::safety::analyze_sql("postgres", query).expect("parse CTE");
        let context = pipeline.build_context(
            "sess",
            query,
            "postgres",
            Environment::Staging,
            false,
            false,
            None,
            Some(&analysis),
            false,
        );
        assert_eq!(context.operation_type, QueryOperationType::Delete);
        assert!(context.is_dangerous);

        let result = pipeline.pre_execute(&context);
        assert!(!result.allowed);
        assert!(result.requires_confirmation);
        assert_eq!(
            result.triggered_rule.as_deref(),
            Some("builtin-confirm-delete-no-where")
        );
    }
}
