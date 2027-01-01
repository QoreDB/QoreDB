// SPDX-License-Identifier: Apache-2.0

//! Interceptor Pipeline
//!
//! Orchestrates the query interception workflow:
//! 1. Pre-execution: Safety checks, audit logging setup
//! 2. Post-execution: Profiling, audit logging completion

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use chrono::{Duration, Utc};
use parking_lot::RwLock;
use tracing::{debug, info};

use super::alerts::{Threshold, ThresholdMonitor, Thresholds};
use super::audit::{AuditStats, AuditStore};
use super::n_plus_one::NPlusOneDetector;
use super::profiling::ProfilingStore;
use super::safety::SafetyEngine;
use super::trends::{self, FingerprintTrend, TrendFilter};
use super::types::{
    AuditLogEntry, BuiltinRuleOverride, Environment, InterceptorAlert, InterceptorConfig,
    ProfilingMetrics, QueryContext, QueryExecutionResult, QueryOperationType, QuerySource,
    RULE_ALERT_ERROR_RATE, RULE_ALERT_SLOW_QUERIES, RULE_N_PLUS_ONE, SafetyCheckResult, SafetyRule,
    SlowQueryEntry,
};
use qore_drivers::mongo_safety;
use qore_sql::safety::{SqlOperationKind, SqlSafetyAnalysis};

pub type AlertSink = Arc<dyn Fn(InterceptorAlert) + Send + Sync>;

pub struct InterceptorPipeline {
    audit: Arc<AuditStore>,
    profiling: Arc<ProfilingStore>,
    safety: Arc<SafetyEngine>,
    config: RwLock<InterceptorConfig>,
    data_dir: PathBuf,
    n_plus_one: NPlusOneDetector,
    thresholds: ThresholdMonitor,
    alert_sink: RwLock<Option<AlertSink>>,
    /// N+1 detection and threshold alerts are Pro; the desktop app keeps
    /// this in sync with the active licence.
    pro_detection: AtomicBool,
}

impl InterceptorPipeline {
    pub fn new(data_dir: PathBuf) -> Self {
        let config = InterceptorConfig::default();

        let audit = Arc::new(AuditStore::new(data_dir.clone(), config.max_audit_entries));

        let profiling = Arc::new(ProfilingStore::new(
            config.slow_query_threshold_ms,
            config.max_slow_queries,
        ));

        let safety = Arc::new(SafetyEngine::new());

        info!("Interceptor pipeline initialized");

        Self {
            audit,
            profiling,
            safety,
            config: RwLock::new(config),
            data_dir,
            n_plus_one: NPlusOneDetector::default(),
            thresholds: ThresholdMonitor::default(),
            alert_sink: RwLock::new(None),
            pro_detection: AtomicBool::new(false),
        }
    }

    pub fn set_alert_sink(&self, sink: AlertSink) {
        *self.alert_sink.write() = Some(sink);
    }

    pub fn set_pro_detection(&self, enabled: bool) {
        self.pro_detection.store(enabled, Ordering::Relaxed);
    }

    fn pro_detection_enabled(&self) -> bool {
        self.pro_detection.load(Ordering::Relaxed)
    }

    fn push_alert(&self, alert: InterceptorAlert) {
        if let Some(sink) = self.alert_sink.read().as_ref() {
            sink(alert);
        }
    }

    pub fn load_config(&self) -> Result<(), String> {
        let config_path = self.data_dir.join("interceptor.json");

        if !config_path.exists() {
            debug!("No interceptor config file found, using defaults");
            return Ok(());
        }

        let content = std::fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read config: {}", e))?;

        let config: InterceptorConfig =
            serde_json::from_str(&content).map_err(|e| format!("Failed to parse config: {}", e))?;

        self.apply_config(config);

        info!("Loaded interceptor configuration from {:?}", config_path);
        Ok(())
    }

    pub fn save_config(&self) -> Result<(), String> {
        let config_path = self.data_dir.join("interceptor.json");

        let config = self.config.read().clone();
        let content = serde_json::to_string_pretty(&config)
            .map_err(|e| format!("Failed to serialize config: {}", e))?;

        std::fs::write(&config_path, content)
            .map_err(|e| format!("Failed to write config: {}", e))?;

        debug!("Saved interceptor configuration to {:?}", config_path);
        Ok(())
    }

    fn apply_config(&self, config: InterceptorConfig) {
        self.audit.set_enabled(config.audit_enabled);
        self.audit.set_max_entries(config.max_audit_entries);
        self.profiling.set_enabled(config.profiling_enabled);
        self.profiling
            .set_slow_threshold(config.slow_query_threshold_ms);
        self.profiling.set_max_slow_queries(config.max_slow_queries);
        self.safety.set_enabled(config.safety_enabled);
        self.safety.load_rules(config.safety_rules.clone());
        self.safety
            .apply_builtin_overrides(&config.builtin_rule_overrides);

        super::redaction::set_redaction_enabled(config.redact_enabled);
        super::redaction::set_custom_patterns(&config.redaction_patterns);

        *self.config.write() = config;
    }

    pub fn get_config(&self) -> InterceptorConfig {
        self.config.read().clone()
    }

    pub fn update_config(&self, config: InterceptorConfig) -> Result<(), String> {
        self.apply_config(config);
        self.save_config()
    }

    /// Pre-execution check: validates query against safety rules
    pub fn pre_execute(&self, context: &QueryContext) -> SafetyCheckResult {
        self.safety.check(context)
    }

    /// Build query context from execution parameters
    #[allow(clippy::too_many_arguments)]
    pub fn build_context(
        &self,
        session_id: &str,
        query: &str,
        driver_id: &str,
        environment: Environment,
        read_only: bool,
        acknowledged: bool,
        database: Option<&str>,
        sql_analysis: Option<&SqlSafetyAnalysis>,
        is_mongo_mutation: bool,
    ) -> QueryContext {
        self.build_context_with_source(
            session_id,
            query,
            driver_id,
            environment,
            read_only,
            acknowledged,
            database,
            sql_analysis,
            is_mongo_mutation,
            QuerySource::User,
        )
    }

    /// Same as [`build_context`](Self::build_context) with an explicit query
    /// source (AI agent, MCP) for audit attribution.
    #[allow(clippy::too_many_arguments)]
    pub fn build_context_with_source(
        &self,
        session_id: &str,
        query: &str,
        driver_id: &str,
        environment: Environment,
        read_only: bool,
        acknowledged: bool,
        database: Option<&str>,
        sql_analysis: Option<&SqlSafetyAnalysis>,
        is_mongo_mutation: bool,
        source: QuerySource,
    ) -> QueryContext {
        let (operation_type, is_mutation, is_dangerous) = if let Some(analysis) = sql_analysis {
            let op = map_sql_operation(analysis.operation);
            (op, analysis.is_mutation, analysis.is_dangerous)
        } else {
            // MongoDB or unknown driver: SQL analysis is unavailable.
            let op = self.classify_operation(query, driver_id);
            (op, is_mongo_mutation, false)
        };

        QueryContext {
            session_id: session_id.to_string(),
            query: query.to_string(),
            environment,
            driver_id: driver_id.to_string(),
            database: database.map(|s| s.to_string()),
            operation_type,
            is_mutation,
            is_dangerous,
            acknowledged,
            read_only,
            source,
        }
    }

    fn classify_sql_operation(&self, query: &str) -> QueryOperationType {
        let query_upper = query.trim().to_uppercase();
        let first_word = query_upper.split_whitespace().next().unwrap_or("");

        match first_word {
            "SELECT" => QueryOperationType::Select,
            "INSERT" => QueryOperationType::Insert,
            "UPDATE" => QueryOperationType::Update,
            "DELETE" => QueryOperationType::Delete,
            "CREATE" => QueryOperationType::Create,
            "ALTER" => QueryOperationType::Alter,
            "DROP" => QueryOperationType::Drop,
            "TRUNCATE" => QueryOperationType::Truncate,
            "GRANT" => QueryOperationType::Grant,
            "REVOKE" => QueryOperationType::Revoke,
            "EXEC" | "EXECUTE" | "CALL" => QueryOperationType::Execute,
            _ => QueryOperationType::Other,
        }
    }

    /// Classify operation for non-SQL (MongoDB) queries
    fn classify_operation(&self, query: &str, driver_id: &str) -> QueryOperationType {
        if matches!(
            driver_id.to_ascii_lowercase().as_str(),
            "mongodb" | "documentdb"
        ) {
            classify_mongo_operation(query)
        } else {
            self.classify_sql_operation(query)
        }
    }

    /// Post-execution: record metrics and audit log
    pub fn post_execute(
        &self,
        context: &QueryContext,
        result: &QueryExecutionResult,
        blocked: bool,
        safety_rule: Option<&str>,
    ) {
        self.profiling.record(
            result.execution_time_ms,
            result.success,
            blocked,
            context.operation_type,
            context.environment,
            Some(&context.query),
            context.database.as_deref(),
            result.row_count,
            &context.driver_id,
        );

        let mut entry = AuditLogEntry::new(
            context.session_id.clone(),
            context.query.clone(),
            context.environment,
            context.driver_id.clone(),
        );
        entry.operation_type = context.operation_type;
        entry.database = context.database.clone();
        entry.success = result.success;
        entry.error = result.error.clone();
        entry.execution_time_ms = result.execution_time_ms;
        entry.row_count = result.row_count;
        entry.blocked = blocked;
        entry.safety_rule = safety_rule.map(|s| s.to_string());
        entry.source = context.source;

        if self.pro_detection_enabled() && !blocked {
            self.detect_burst(&mut entry);
        }
        self.audit.log(entry);

        if self.pro_detection_enabled() && !blocked {
            self.check_thresholds(context, result);
        }
    }

    /// Tags the entry that crosses the N+1 threshold so the audit log carries
    /// the repeated query itself, then notifies once for the session.
    fn detect_burst(&self, entry: &mut AuditLogEntry) {
        let Some(fingerprint) = entry.fingerprint.as_deref() else {
            return;
        };
        let Some(count) = self
            .n_plus_one
            .observe(&entry.session_id, fingerprint, Instant::now())
        else {
            return;
        };
        entry.safety_rule = Some(RULE_N_PLUS_ONE.to_string());
        self.push_alert(InterceptorAlert::NPlusOne {
            session_id: entry.session_id.clone(),
            fingerprint: fingerprint.to_string(),
            query_preview: entry.query_preview.clone(),
            count: count as u64,
        });
    }

    fn check_thresholds(&self, context: &QueryContext, result: &QueryExecutionResult) {
        let thresholds = {
            let config = self.config.read();
            Thresholds {
                error_rate_percent: config.alert_error_rate_percent,
                slow_queries_count: config.alert_slow_queries_count,
            }
        };
        if thresholds.error_rate_percent.is_none() && thresholds.slow_queries_count.is_none() {
            return;
        }
        let slow = result.execution_time_ms >= self.profiling.get_slow_threshold() as f64;
        for fired in self
            .thresholds
            .observe(&thresholds, result.success, slow, Instant::now())
        {
            let (rule, description, alert) = match fired {
                Threshold::ErrorRate {
                    percent,
                    threshold,
                    total,
                } => (
                    RULE_ALERT_ERROR_RATE,
                    format!(
                        "Error rate {percent:.0}% over the last 15 minutes ({total} queries), threshold {threshold}%"
                    ),
                    InterceptorAlert::ErrorRate {
                        percent,
                        threshold,
                        total,
                    },
                ),
                Threshold::SlowQueries { count, threshold } => (
                    RULE_ALERT_SLOW_QUERIES,
                    format!("{count} slow queries in the last 15 minutes, threshold {threshold}"),
                    InterceptorAlert::SlowQueries { count, threshold },
                ),
            };
            let mut entry = AuditLogEntry::new(
                context.session_id.clone(),
                description,
                context.environment,
                context.driver_id.clone(),
            );
            entry.database = context.database.clone();
            entry.success = true;
            entry.safety_rule = Some(rule.to_string());
            entry.fingerprint = None;
            entry.source = context.source;
            self.audit.log(entry);
            self.push_alert(alert);
        }
    }

    /// Trends come from the audit file, not the in-memory profiling store, so
    /// they survive restarts; the file keeps the last `max_audit_entries`.
    pub fn get_query_trends(
        &self,
        filter: &TrendFilter,
        include_regressions: bool,
    ) -> Result<Vec<FingerprintTrend>, String> {
        let now = Utc::now();
        let from = now - Duration::days(filter.days.max(1) as i64);
        let entries = self
            .audit
            .get_entries_from_disk(0, 0, None, None, None, None, Some(from), None, None, None)
            .map_err(|e| format!("Failed to read audit log: {e}"))?;
        Ok(trends::compute_trends(
            &entries,
            filter,
            now,
            |samples, now| {
                include_regressions
                    .then(|| super::regression::detect(samples, now))
                    .flatten()
            },
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_audit_entries(
        &self,
        limit: usize,
        offset: usize,
        environment: Option<Environment>,
        operation: Option<QueryOperationType>,
        success: Option<bool>,
        search: Option<&str>,
        fingerprint: Option<&str>,
        blocked: Option<bool>,
    ) -> Vec<AuditLogEntry> {
        self.audit.get_entries_filtered(
            limit,
            offset,
            environment,
            operation,
            success,
            search,
            None,
            None,
            fingerprint,
            blocked,
        )
    }

    pub fn get_audit_stats(&self) -> AuditStats {
        self.audit.get_stats()
    }

    pub fn clear_audit(&self) {
        self.audit.clear();
    }

    /// Export audit log (legacy in-memory pretty JSON).
    pub fn export_audit(&self) -> String {
        self.audit.export()
    }

    /// Export audit log in the requested format. When `from_disk` is `true`,
    /// the full retained history is loaded from the rotated JSONL file rather
    /// than the in-memory cache.
    pub fn export_audit_format(
        &self,
        format: super::AuditExportFormat,
        from_disk: bool,
    ) -> Result<String, String> {
        self.audit
            .export_format(format, from_disk)
            .map_err(|e| format!("Failed to read audit log: {}", e))
    }

    pub fn get_profiling_metrics(&self) -> ProfilingMetrics {
        self.profiling.get_metrics()
    }

    pub fn get_slow_queries(&self, limit: usize, offset: usize) -> Vec<SlowQueryEntry> {
        self.profiling.get_slow_queries(limit, offset)
    }

    pub fn clear_slow_queries(&self) {
        self.profiling.clear_slow_queries();
    }

    pub fn reset_profiling(&self) {
        self.profiling.reset();
    }

    pub fn export_profiling(&self) -> String {
        self.profiling.export()
    }

    pub fn get_safety_rules(&self) -> Vec<SafetyRule> {
        self.safety.get_rules()
    }

    pub fn add_safety_rule(&self, rule: SafetyRule) -> Result<(), String> {
        self.safety.add_rule(rule.clone())?;

        let mut config = self.config.write();
        config.safety_rules.push(rule);
        drop(config);

        self.save_config()
    }

    pub fn update_safety_rule(&self, rule: SafetyRule) -> Result<(), String> {
        self.safety.update_rule(rule.clone())?;

        let mut config = self.config.write();
        if rule.builtin {
            upsert_builtin_override(&mut config.builtin_rule_overrides, &rule.id, rule.enabled);
        } else if let Some(existing) = config.safety_rules.iter_mut().find(|r| r.id == rule.id) {
            *existing = rule;
        }
        drop(config);

        self.save_config()
    }

    pub fn remove_safety_rule(&self, rule_id: &str) -> Result<(), String> {
        self.safety.remove_rule(rule_id)?;

        let mut config = self.config.write();
        config.safety_rules.retain(|r| r.id != rule_id);
        drop(config);

        self.save_config()
    }
}

fn map_sql_operation(kind: SqlOperationKind) -> QueryOperationType {
    match kind {
        SqlOperationKind::Select => QueryOperationType::Select,
        SqlOperationKind::Insert => QueryOperationType::Insert,
        SqlOperationKind::Update => QueryOperationType::Update,
        SqlOperationKind::Delete => QueryOperationType::Delete,
        SqlOperationKind::Create => QueryOperationType::Create,
        SqlOperationKind::Alter => QueryOperationType::Alter,
        SqlOperationKind::Drop => QueryOperationType::Drop,
        SqlOperationKind::Truncate => QueryOperationType::Truncate,
        SqlOperationKind::Grant => QueryOperationType::Grant,
        SqlOperationKind::Revoke => QueryOperationType::Revoke,
        SqlOperationKind::Execute => QueryOperationType::Execute,
        SqlOperationKind::Other => QueryOperationType::Other,
    }
}

fn upsert_builtin_override(overrides: &mut Vec<BuiltinRuleOverride>, rule_id: &str, enabled: bool) {
    if let Some(existing) = overrides.iter_mut().find(|r| r.id == rule_id) {
        existing.enabled = enabled;
    } else {
        overrides.push(BuiltinRuleOverride {
            id: rule_id.to_string(),
            enabled,
        });
    }
}

fn classify_mongo_operation(query: &str) -> QueryOperationType {
    let Some(operation) = mongo_safety::operation(query) else {
        return QueryOperationType::Other;
    };
    let is_write = mongo_safety::classify(query) == mongo_safety::MongoQueryClass::Mutation;
    match operation.as_str() {
        "findoneandupdate" | "findoneandreplace" | "findandmodify" | "replaceone" | "bulkwrite" => {
            QueryOperationType::Update
        }
        "findoneanddelete" | "remove" => QueryOperationType::Delete,
        "renamecollection" => QueryOperationType::Alter,
        "mapreduce" => QueryOperationType::Other,
        name if name.starts_with("insert") => QueryOperationType::Insert,
        name if name.starts_with("update") => QueryOperationType::Update,
        name if name.starts_with("delete") => QueryOperationType::Delete,
        name if name.starts_with("drop") => QueryOperationType::Drop,
        name if name.starts_with("create") => QueryOperationType::Create,
        // `$out` and `$merge`.
        "aggregate" if is_write => QueryOperationType::Insert,
        _ => QueryOperationType::Select,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mongo_operation_is_the_method_that_is_called() {
        use QueryOperationType::*;
        for (query, expected) in [
            ("db.findings.deleteMany({})", Delete),
            ("db.users.find({note: 'drop'})", Select),
            ("db.users.findOneAndDelete({})", Delete),
            ("db.finders.drop()", Drop),
            (r#"{"operation":"updateMany","collection":"found"}"#, Update),
            (r#"{"collection":"created","query":{}}"#, Select),
        ] {
            assert_eq!(classify_mongo_operation(query), expected, "{query}");
        }
    }
}
