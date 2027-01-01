// SPDX-License-Identifier: BUSL-1.1

//! Federation query planner.
//!
//! Resolves connection aliases to session IDs, analyzes WHERE clause for pushdown
//! opportunities, and generates the final `FederationPlan`.

use qore_core::error::{EngineError, EngineResult};
use qore_core::masking::ConnectionMasking;
use qore_sql::generator::SqlDialect;

use super::parser::{
    CandidatePredicate, PredicateKind, SourceOptimizationAnalysis, analyze_source_optimizations,
    parse_federation_refs, rewrite_query,
};
use super::types::{
    ConnectionAliasMap, DEFAULT_ROW_LIMIT, FederatedTableRef, FederationPlan, SourceFetchPlan,
};

/// Builds a `FederationPlan` from a user query: extracts federated refs,
/// resolves aliases to sessions, derives source fetch plans, and rewrites
/// the query for DuckDB.
pub fn build_plan(
    sql: &str,
    alias_map: &ConnectionAliasMap,
    row_limit: Option<u64>,
    streaming: bool,
) -> EngineResult<FederationPlan> {
    let known_aliases = alias_map.keys().cloned().collect();
    let federated_refs = parse_federation_refs(sql, &known_aliases)?;
    let optimizations = analyze_source_optimizations(sql, &federated_refs);

    let sources = resolve_sources(&federated_refs, &optimizations, alias_map, row_limit)?;
    let duckdb_query = rewrite_query(sql, &federated_refs)?;

    Ok(FederationPlan {
        sources,
        duckdb_query,
        original_query: sql.to_string(),
        streaming,
    })
}

/// Resolves each federated table reference to a `SourceFetchPlan`.
fn resolve_sources(
    refs: &[FederatedTableRef],
    optimizations: &[SourceOptimizationAnalysis],
    alias_map: &ConnectionAliasMap,
    row_limit: Option<u64>,
) -> EngineResult<Vec<SourceFetchPlan>> {
    let effective_limit = row_limit.unwrap_or(DEFAULT_ROW_LIMIT);
    let mut sources = Vec::with_capacity(refs.len());

    for (idx, table_ref) in refs.iter().enumerate() {
        let entry = alias_map.get(&table_ref.connection_alias).ok_or_else(|| {
            let available: Vec<&String> = alias_map.keys().collect();
            EngineError::validation(format!(
                "Unknown connection alias '{}'. Available connections: {}",
                table_ref.connection_alias,
                available
                    .iter()
                    .map(|a| format!("'{a}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;

        let is_sql_driver = !matches!(entry.driver_id.as_str(), "mongodb" | "documentdb")
            && SqlDialect::from_driver_id(&entry.driver_id).is_some();

        let (columns, pushdown_predicates) = if is_sql_driver {
            let dialect =
                SqlDialect::from_driver_id(&entry.driver_id).unwrap_or(SqlDialect::Postgres);
            if let Some(opt) = optimizations.get(idx) {
                let preds = opt
                    .predicates
                    .iter()
                    .filter(|p| keeps_every_match(p, dialect))
                    .map(|p| render_candidate_predicate(p, dialect))
                    .collect();
                let columns = opt
                    .columns
                    .clone()
                    .filter(|columns| columns.iter().all(|c| is_sure_name(c, dialect)));
                (columns, preds)
            } else {
                (None, Vec::new())
            }
        } else {
            (None, Vec::new())
        };

        sources.push(SourceFetchPlan {
            table_ref: table_ref.clone(),
            session_id: entry.session_id,
            driver_id: entry.driver_id.clone(),
            columns,
            named_columns: optimizations
                .get(idx)
                .and_then(|opt| opt.columns.clone())
                .unwrap_or_default(),
            pushdown_predicates,
            row_limit: effective_limit,
        });
    }

    Ok(sources)
}

/// DuckDB ignores the case of a name. PostgreSQL and Snowflake do not once it is
/// quoted, so a name in another case than theirs is left for DuckDB to match.
fn is_sure_name(name: &str, dialect: SqlDialect) -> bool {
    match dialect {
        SqlDialect::Postgres => !name.chars().any(char::is_uppercase),
        SqlDialect::Snowflake => !name.chars().any(char::is_lowercase),
        _ => true,
    }
}

/// DuckDB filters again what a source returns, so a source may return more rows
/// than needed, never fewer. A server that ignores case or accents finds more
/// with `=`, but fewer with `<>`, and orders texts its own way.
fn keeps_every_match(pred: &CandidatePredicate, dialect: SqlDialect) -> bool {
    let is_usable = |literal: &str| match literal.strip_prefix('\'') {
        // A backslash is read differently from one server to another. Dates are
        // plain text in SQLite, which would not compare them as dates.
        Some(text) => !(text.contains('\\') || dialect == SqlDialect::Sqlite && is_date(text)),
        None => !(dialect == SqlDialect::SqlServer && matches!(literal, "TRUE" | "FALSE")),
    };
    is_sure_name(&pred.column, dialect)
        && match &pred.kind {
            PredicateKind::IsNull | PredicateKind::IsNotNull => true,
            PredicateKind::Comparison { op, literal_sql } => {
                let is_ordered = match literal_sql.strip_prefix('\'') {
                    Some(text) => is_date(text),
                    None => true,
                };
                is_usable(literal_sql) && (*op == "=" || is_ordered)
            }
            PredicateKind::InList {
                negated,
                literals_sql,
            } => {
                let is_text = literals_sql.iter().any(|l| l.starts_with('\''));
                literals_sql.iter().all(|l| is_usable(l)) && !(*negated && is_text)
            }
        }
}

fn is_date(text: &str) -> bool {
    let text = text.as_bytes();
    text.len() >= 10
        && text[..10].iter().enumerate().all(|(at, c)| match at {
            4 | 7 => *c == b'-',
            _ => c.is_ascii_digit(),
        })
}

fn render_candidate_predicate(pred: &CandidatePredicate, dialect: SqlDialect) -> String {
    let quoted_col = dialect.quote_ident(&pred.column);
    match &pred.kind {
        PredicateKind::Comparison { op, literal_sql } => {
            format!("{quoted_col} {op} {literal_sql}")
        }
        PredicateKind::IsNull => format!("{quoted_col} IS NULL"),
        PredicateKind::IsNotNull => format!("{quoted_col} IS NOT NULL"),
        PredicateKind::InList {
            negated,
            literals_sql,
        } => {
            let list_str = literals_sql.join(", ");
            if *negated {
                format!("{quoted_col} NOT IN ({list_str})")
            } else {
                format!("{quoted_col} IN ({list_str})")
            }
        }
    }
}

/// Removes any pushdown predicates that reference a masked column on `source`.
///
/// Masked columns are replaced with masked text after fetching from the source
/// database and before loading into DuckDB. Pushing a raw-value filter to the
/// source database on a masked column would leak information via filter
/// selectivity, so those predicates must only be evaluated by DuckDB on the
/// post-masked values.
pub fn strip_masked_predicates(source: &mut SourceFetchPlan, masking: &ConnectionMasking) {
    if masking.is_empty() || source.pushdown_predicates.is_empty() {
        return;
    }
    let table_name = source.table_ref.table.clone();
    source.pushdown_predicates.retain(|pred| {
        if let Some(col) = extract_leading_quoted_ident(pred) {
            masking.mode_for(Some(&table_name), &col).is_none()
        } else {
            false
        }
    });
}

fn extract_leading_quoted_ident(predicate: &str) -> Option<String> {
    let trimmed = predicate.trim_start();
    let quote_char = trimmed.chars().next()?;
    if quote_char != '"' && quote_char != '`' {
        return None;
    }
    let mut chars = trimmed[quote_char.len_utf8()..].chars().peekable();
    let mut ident = String::new();
    while let Some(ch) = chars.next() {
        if ch == quote_char {
            if chars.peek() == Some(&quote_char) {
                ident.push(quote_char);
                let _ = chars.next();
            } else {
                return Some(ident);
            }
        } else {
            ident.push(ch);
        }
    }
    None
}

/// Builds the source query to fetch data from a single source table.
///
/// Generates: `SELECT {columns} FROM {table} WHERE {predicates} LIMIT {limit}`
pub fn build_source_query(source: &SourceFetchPlan) -> String {
    if matches!(source.driver_id.as_str(), "mongodb" | "documentdb") {
        return build_mongo_source_query(source);
    }

    let dialect = SqlDialect::from_driver_id(&source.driver_id).unwrap_or(SqlDialect::Postgres);

    let columns_clause = match &source.columns {
        Some(cols) if !cols.is_empty() => cols
            .iter()
            .map(|c| dialect.quote_ident(c))
            .collect::<Vec<_>>()
            .join(", "),
        _ => "*".to_string(),
    };

    let is_sql_server = dialect == SqlDialect::SqlServer;
    let namespace = &source.table_ref.namespace;
    let mut table = dialect.quote_ident(&source.table_ref.table);
    // SQL Server has no namespace to set for one query, and PostgreSQL would go
    // on to `public` for a table missing from the schema.
    if let (SqlDialect::Postgres | SqlDialect::SqlServer, Some(schema)) =
        (dialect, &namespace.schema)
        && SqlDialect::from_driver_id(&source.driver_id).is_some()
    {
        table = format!("{}.{table}", dialect.quote_ident(schema));
    }
    if is_sql_server {
        let separator = if namespace.schema.is_some() {
            "."
        } else {
            ".."
        };
        table = format!(
            "{}{separator}{table}",
            dialect.quote_ident(&namespace.database)
        );
    }

    let limit = source.row_limit;
    let mut sql = match is_sql_server {
        true => format!("SELECT TOP ({limit}) {columns_clause} FROM {table}"),
        false => format!("SELECT {columns_clause} FROM {table}"),
    };

    if !source.pushdown_predicates.is_empty() {
        let where_clause = source.pushdown_predicates.join(" AND ");
        sql.push_str(&format!(" WHERE {where_clause}"));
    }

    if !is_sql_server {
        sql.push_str(&format!(" LIMIT {limit}"));
    }
    sql
}

/// Builds a MongoDB-style query for source fetching.
/// Uses the JSON format expected by the MongoDB driver's `parse_query`.
fn build_mongo_source_query(source: &SourceFetchPlan) -> String {
    let database = &source.table_ref.namespace.database;
    let collection = &source.table_ref.table;

    // Format expected by the MongoDB driver's parse_query().
    format!(
        r#"{{"database":"{}","collection":"{}","query":{{}}}}"#,
        database.replace('"', "\\\""),
        collection.replace('"', "\\\""),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::types::AliasEntry;
    use qore_core::types::SessionId;

    fn test_alias_map() -> ConnectionAliasMap {
        let mut map = ConnectionAliasMap::new();
        map.insert(
            "prod_pg".to_string(),
            AliasEntry {
                session_id: SessionId::new(),
                driver_id: "postgres".to_string(),
                display_name: "Production PostgreSQL".to_string(),
            },
        );
        map.insert(
            "analytics_mongo".to_string(),
            AliasEntry {
                session_id: SessionId::new(),
                driver_id: "mongodb".to_string(),
                display_name: "Analytics MongoDB".to_string(),
            },
        );
        map.insert(
            "app_mysql".to_string(),
            AliasEntry {
                session_id: SessionId::new(),
                driver_id: "mysql".to_string(),
                display_name: "App MySQL".to_string(),
            },
        );
        map
    }

    #[test]
    fn builds_plan_from_simple_join() {
        let sql = "SELECT u.email, e.type FROM prod_pg.public.users u JOIN analytics_mongo.analytics.events e ON e.user_id = u.id";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, None, false).unwrap();

        assert_eq!(plan.sources.len(), 2);
        assert_eq!(plan.sources[0].table_ref.table, "users");
        assert_eq!(plan.sources[0].driver_id, "postgres");
        assert_eq!(plan.sources[1].table_ref.table, "events");
        assert_eq!(plan.sources[1].driver_id, "mongodb");
        assert!(!plan.duckdb_query.contains("prod_pg"));
        assert!(!plan.duckdb_query.contains("analytics_mongo"));
    }

    #[test]
    fn unknown_alias_errors() {
        let sql = "SELECT * FROM unknown_db.public.users";
        let alias_map = test_alias_map();
        let result = build_plan(sql, &alias_map, None, false);
        assert!(result.is_err());
    }

    #[test]
    fn source_query_has_limit() {
        let sql = "SELECT * FROM prod_pg.public.users";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, Some(50000), false).unwrap();

        let source_sql = build_source_query(&plan.sources[0]);
        assert!(source_sql.contains("LIMIT 50000"));
    }

    #[test]
    fn mysql_source_query_uses_backticks() {
        let sql = "SELECT * FROM app_mysql.mydb.profile";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, None, false).unwrap();

        let source_sql = build_source_query(&plan.sources[0]);
        assert_eq!(plan.sources[0].driver_id, "mysql");
        assert!(
            source_sql.contains("`profile`"),
            "MySQL source query should use backticks, got: {source_sql}"
        );
        assert!(
            !source_sql.contains("\"profile\""),
            "MySQL source query should NOT use double quotes, got: {source_sql}"
        );
    }

    #[test]
    fn postgres_source_query_uses_double_quotes() {
        let sql = "SELECT * FROM prod_pg.public.users";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, None, false).unwrap();

        let source_sql = build_source_query(&plan.sources[0]);
        assert_eq!(plan.sources[0].driver_id, "postgres");
        assert!(
            source_sql.contains("\"users\""),
            "Postgres source query should use double quotes, got: {source_sql}"
        );
    }

    #[test]
    fn mongo_source_query_format() {
        let sql = "SELECT * FROM analytics_mongo.analytics.events";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, None, false).unwrap();

        let source_sql = build_source_query(&plan.sources[0]);
        assert!(
            source_sql.contains(r#""database":"analytics""#),
            "MongoDB source query should use JSON format with correct database, got: {source_sql}"
        );
        assert!(
            source_sql.contains(r#""collection":"events""#),
            "MongoDB source query should use JSON format with correct collection, got: {source_sql}"
        );
    }

    #[test]
    fn projects_columns_and_pushes_simple_predicates_per_sql_source() {
        let sql = "SELECT u.email, COUNT(p.id) AS total \
                   FROM prod_pg.public.users u \
                   JOIN app_mysql.mydb.profile p ON p.user_id = u.id \
                   WHERE u.active = true AND u.age >= 18 AND p.status IN ('gold', 'silver') AND p.deleted_at IS NULL \
                   GROUP BY u.email \
                   ORDER BY total DESC";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, Some(1000), false).unwrap();

        assert_eq!(
            plan.sources[0].columns,
            Some(vec![
                "email".to_string(),
                "id".to_string(),
                "active".to_string(),
                "age".to_string(),
            ])
        );
        assert_eq!(
            plan.sources[0].pushdown_predicates,
            vec!["\"active\" = TRUE", "\"age\" >= 18"]
        );
        let pg_sql = build_source_query(&plan.sources[0]);
        assert_eq!(
            pg_sql,
            "SELECT \"email\", \"id\", \"active\", \"age\" FROM \"users\" WHERE \"active\" = TRUE AND \"age\" >= 18 LIMIT 1000"
        );

        assert_eq!(
            plan.sources[1].columns,
            Some(vec![
                "id".to_string(),
                "user_id".to_string(),
                "status".to_string(),
                "deleted_at".to_string(),
            ])
        );
        assert_eq!(
            plan.sources[1].pushdown_predicates,
            vec!["`status` IN ('gold', 'silver')", "`deleted_at` IS NULL"]
        );
        let mysql_sql = build_source_query(&plan.sources[1]);
        assert_eq!(
            mysql_sql,
            "SELECT `id`, `user_id`, `status`, `deleted_at` FROM `profile` WHERE `status` IN ('gold', 'silver') AND `deleted_at` IS NULL LIMIT 1000"
        );

        // Full WHERE clause remains in duckdb_query as a safety net.
        assert!(plan.duckdb_query.contains("WHERE"));
        assert!(plan.duckdb_query.contains("u.active = true"));
    }

    #[test]
    fn wildcard_falls_back_to_select_star_while_preserving_pushdown() {
        let sql = "SELECT u.*, p.bio FROM prod_pg.public.users u JOIN app_mysql.mydb.profile p ON p.user_id = u.id WHERE u.country = 'FR'";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, None, false).unwrap();

        assert_eq!(plan.sources[0].columns, None);
        assert_eq!(
            plan.sources[0].pushdown_predicates,
            vec!["\"country\" = 'FR'"]
        );
        assert_eq!(
            plan.sources[1].columns,
            Some(vec!["bio".to_string(), "user_id".to_string()])
        );
    }

    #[test]
    fn does_not_push_cross_source_or_outer_join_nullable_predicates() {
        let sql = "SELECT u.id FROM prod_pg.public.users u \
                   LEFT JOIN app_mysql.mydb.profile p ON p.user_id = u.id \
                   WHERE u.created_at > p.updated_at AND p.id IS NULL";
        let alias_map = test_alias_map();
        let plan = build_plan(sql, &alias_map, None, false).unwrap();

        assert!(plan.sources[0].pushdown_predicates.is_empty());
        assert!(plan.sources[1].pushdown_predicates.is_empty());
    }

    #[test]
    fn strips_pushdown_predicates_on_masked_columns() {
        use qore_core::masking::{MaskMode, MaskingRule};

        let sql = "SELECT u.email, u.country FROM prod_pg.public.users u WHERE u.email = 'alice@example.com' AND u.country = 'FR'";
        let alias_map = test_alias_map();
        let mut plan = build_plan(sql, &alias_map, None, false).unwrap();

        assert_eq!(plan.sources[0].pushdown_predicates.len(), 2);

        let masking = ConnectionMasking {
            rules: vec![MaskingRule {
                table: "users".to_string(),
                column: "email".to_string(),
                mode: MaskMode::Partial,
            }],
            mask_detected_columns: false,
        };
        strip_masked_predicates(&mut plan.sources[0], &masking);

        assert_eq!(
            plan.sources[0].pushdown_predicates,
            vec!["\"country\" = 'FR'"]
        );
    }

    #[test]
    fn a_source_never_filters_out_what_duckdb_would_keep() {
        let predicates = |alias: &str, condition: &str| {
            let sql = format!("SELECT t.id FROM {alias}.db.t t WHERE {condition}");
            let plan = build_plan(&sql, &test_alias_map(), None, false).unwrap();
            plan.sources[0].pushdown_predicates.join(" AND ")
        };
        for refused in [
            "t.status <> 'paid'",
            "t.status NOT IN ('paid')",
            "t.name < 'm'",
            r"t.path = 'C:\temp'",
        ] {
            assert_eq!(predicates("app_mysql", refused), "", "{refused}");
        }
        assert_eq!(
            predicates(
                "app_mysql",
                "t.n <> 3 AND t.day >= '2026-01-02' AND t.status = 'paid'"
            ),
            "`n` != 3 AND `day` >= '2026-01-02' AND `status` = 'paid'"
        );
        assert_eq!(predicates("prod_pg", "t.ID = 3"), "");
    }

    #[test]
    fn a_name_in_another_case_is_left_to_duckdb() {
        let sql = "SELECT e.ID FROM prod_pg.public.t e";
        let plan = build_plan(sql, &test_alias_map(), None, false).unwrap();
        assert_eq!(plan.sources[0].columns, None);
    }

    #[test]
    fn sql_server_and_schemas_are_named_in_the_source_query() {
        let mut alias_map = test_alias_map();
        let entry = AliasEntry {
            session_id: SessionId::new(),
            driver_id: "sqlserver".to_string(),
            display_name: "MS".to_string(),
        };
        alias_map.insert("ms".to_string(), entry);
        let query = |table: &str| {
            let sql = format!("SELECT t.id FROM {table} t WHERE t.ok = true");
            build_source_query(
                &build_plan(&sql, &alias_map, Some(9), false)
                    .unwrap()
                    .sources[0],
            )
        };
        assert_eq!(
            query("ms.shop.sales.orders"),
            "SELECT TOP (9) [id], [ok] FROM [shop].[sales].[orders]"
        );
        assert_eq!(
            query("ms.shop.orders"),
            "SELECT TOP (9) [id], [ok] FROM [shop]..[orders]"
        );
        assert_eq!(
            query("prod_pg.shop.sales.orders"),
            r#"SELECT "id", "ok" FROM "sales"."orders" WHERE "ok" = TRUE LIMIT 9"#
        );
    }
}
