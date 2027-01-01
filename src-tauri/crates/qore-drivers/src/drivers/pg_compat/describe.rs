// SPDX-License-Identifier: Apache-2.0

//! Reads a table from the catalog, as completely as the shared schema model
//! allows. What it holds beyond that is listed in `gaps`.

use super::*;
use qore_core::types::{CheckConstraint, GeneratedColumn, SchemaGap, SchemaGapKind};

type ColumnRow = (
    String,
    String,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);
type IndexRow = (
    String,
    bool,
    bool,
    String,
    String,
    Option<String>,
    Vec<String>,
);

// CockroachDB leaves out the schema of a type, wherever it is.
const COLUMNS: &str = "\
SELECT a.attname::text, \
       CASE WHEN tn.nspname::text NOT IN ('pg_catalog', 'public', 'information_schema') \
             AND strpos(pg_catalog.format_type(a.atttypid, a.atttypmod), '.') = 0 \
            THEN pg_catalog.quote_ident(tn.nspname::text) || '.' ELSE '' END \
         || pg_catalog.format_type(a.atttypid, a.atttypmod), \
       NOT (a.attnotnull OR t.typnotnull), \
       pg_catalog.pg_get_expr(d.adbin, d.adrelid), \
       nullif(pg_catalog.to_jsonb(a) ->> 'attidentity', ''), \
       nullif(pg_catalog.to_jsonb(a) ->> 'attgenerated', ''), \
       pg_catalog.col_description(c.oid, a.attnum::int), \
       CASE WHEN a.attcollation <> t.typcollation \
            THEN CASE WHEN cn.nspname::text IN ('pg_catalog', 'public') THEN '' \
                      ELSE pg_catalog.quote_ident(cn.nspname::text) || '.' END \
              || pg_catalog.quote_ident(co.collname::text) END \
FROM pg_catalog.pg_attribute a \
JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
JOIN pg_catalog.pg_type t ON t.oid = a.atttypid \
JOIN pg_catalog.pg_namespace tn ON tn.oid = t.typnamespace \
LEFT JOIN pg_catalog.pg_collation co ON co.oid = a.attcollation \
LEFT JOIN pg_catalog.pg_namespace cn ON cn.oid = co.collnamespace \
LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
WHERE n.nspname::text = $1 AND c.relname::text = $2 AND a.attnum > 0 AND NOT a.attisdropped \
ORDER BY a.attnum";

// CockroachDB sets `connoinherit` on every check: only the definition tells.
const CONSTRAINTS: &str = "\
SELECT con.conname::text AS name, con.contype::text AS kind, \
       pg_catalog.pg_get_constraintdef(con.oid) AS definition, \
       con.confupdtype::text AS on_update, con.confdeltype::text AS on_delete, \
       coalesce(con.condeferrable, false) OR NOT coalesce(con.convalidated, true) \
         OR coalesce(con.confmatchtype::text = 'f', false) \
         OR (con.contype::text = 'c' \
             AND pg_catalog.pg_get_constraintdef(con.oid) LIKE '% NO INHERIT') AS has_options, \
       rn.nspname::text AS ref_schema, rc.relname::text AS ref_table, \
       coalesce((SELECT array_agg(a.attname::text ORDER BY k.ord) \
        FROM unnest(con.conkey) WITH ORDINALITY AS k(num, ord) \
        JOIN pg_catalog.pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.num), \
        '{}'::text[]) AS columns, \
       coalesce((SELECT array_agg(a.attname::text ORDER BY k.ord) \
        FROM unnest(con.confkey) WITH ORDINALITY AS k(num, ord) \
        JOIN pg_catalog.pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.num), \
        '{}'::text[]) AS ref_columns \
FROM pg_catalog.pg_constraint con \
JOIN pg_catalog.pg_class c ON c.oid = con.conrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
LEFT JOIN pg_catalog.pg_class rc ON rc.oid = con.confrelid \
LEFT JOIN pg_catalog.pg_namespace rn ON rn.oid = rc.relnamespace \
WHERE n.nspname::text = $1 AND c.relname::text = $2 \
ORDER BY con.conname";

const INDEXES: &str = "\
SELECT i.relname::text, ix.indisunique, ix.indisprimary, am.amname::text, \
       pg_catalog.pg_get_indexdef(ix.indexrelid), \
       pg_catalog.pg_get_expr(ix.indpred, ix.indrelid), \
       (SELECT array_agg(coalesce(a.attname::text, \
               pg_catalog.pg_get_indexdef(ix.indexrelid, k.ord::int, true)) ORDER BY k.ord) \
        FROM unnest(ix.indkey) WITH ORDINALITY AS k(num, ord) \
        LEFT JOIN pg_catalog.pg_attribute a \
          ON a.attrelid = ix.indrelid AND a.attnum = k.num AND k.num <> 0) \
FROM pg_catalog.pg_index ix \
JOIN pg_catalog.pg_class i ON i.oid = ix.indexrelid \
JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
JOIN pg_catalog.pg_am am ON am.oid = i.relam \
WHERE n.nspname::text = $1 AND t.relname::text = $2 \
ORDER BY i.relname";

// Columns that older servers lack go through the row's JSON.
const TABLE: &str = "\
SELECT c.relkind::text AS kind, \
       pg_catalog.obj_description(c.oid, 'pg_class') AS comment, \
       coalesce((pg_catalog.to_jsonb(c) ->> 'relispartition')::bool, false) AS is_partition, \
       coalesce((pg_catalog.to_jsonb(c) ->> 'relrowsecurity')::bool, false) AS row_security, \
       coalesce(c.reloptions::text, '{}') <> '{}' AS has_options, \
       coalesce((pg_catalog.to_jsonb(c) ->> 'relpersistence') = 'u', false) AS unlogged, \
       EXISTS (SELECT 1 FROM pg_catalog.pg_inherits h WHERE h.inhrelid = c.oid) AS inherits \
FROM pg_catalog.pg_class c \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname::text = $1 AND c.relname::text = $2";

// The enumerations and domains of the columns, arrays of them included.
const TYPES: &str = "\
SELECT DISTINCT \
       CASE WHEN un.nspname::text NOT IN ('pg_catalog', 'public', 'information_schema') \
             AND strpos(pg_catalog.format_type(u.oid, NULL), '.') = 0 \
            THEN pg_catalog.quote_ident(un.nspname::text) || '.' ELSE '' END \
         || pg_catalog.format_type(u.oid, NULL), \
       CASE u.typtype::text \
         WHEN 'e' THEN (SELECT string_agg(pg_catalog.quote_literal(e.enumlabel::text), ', ' \
                               ORDER BY e.enumsortorder) \
                        FROM pg_catalog.pg_enum e WHERE e.enumtypid = u.oid) \
         ELSE pg_catalog.format_type(u.typbasetype, u.typtypmod) \
              || CASE WHEN u.typnotnull THEN ' NOT NULL' ELSE '' END \
              || coalesce(' DEFAULT ' || u.typdefault, '') \
              || coalesce((SELECT string_agg(' ' || pg_catalog.pg_get_constraintdef(k.oid), '' \
                                  ORDER BY k.conname) \
                           FROM pg_catalog.pg_constraint k WHERE k.contypid = u.oid), '') END \
FROM pg_catalog.pg_attribute a \
JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
JOIN pg_catalog.pg_type t ON t.oid = a.atttypid \
JOIN pg_catalog.pg_type u \
  ON u.oid = CASE WHEN t.typelem <> 0 AND t.typlen = -1 THEN t.typelem ELSE t.oid END \
JOIN pg_catalog.pg_namespace un ON un.oid = u.typnamespace \
WHERE n.nspname::text = $1 AND c.relname::text = $2 AND a.attnum > 0 AND NOT a.attisdropped \
  AND u.typtype::text IN ('e', 'd') \
ORDER BY 1";

// Those of an identity that was asked for nothing are left out.
const IDENTITIES: &str = "\
SELECT column_name::text, \
       'START ' || identity_start || ' INCREMENT ' || identity_increment \
         || ' MINVALUE ' || identity_minimum || ' MAXVALUE ' || identity_maximum \
         || CASE WHEN identity_cycle = 'YES' THEN ' CYCLE' ELSE '' END \
FROM information_schema.columns \
WHERE table_schema::text = $1 AND table_name::text = $2 AND is_identity = 'YES' \
  AND (identity_start::text <> '1' OR identity_increment::text <> '1' \
       OR identity_minimum::text <> '1' OR identity_cycle::text = 'YES' \
       OR identity_maximum::text NOT IN ('32767', '2147483647', '9223372036854775807')) \
ORDER BY ordinal_position";

const TRIGGERS: &str = "\
SELECT tg.tgname::text \
FROM pg_catalog.pg_trigger tg \
JOIN pg_catalog.pg_class c ON c.oid = tg.tgrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname::text = $1 AND c.relname::text = $2 AND NOT tg.tgisinternal \
ORDER BY tg.tgname";

pub async fn describe_table_core(
    sessions: &SessionMap,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
    use_pg_stat: bool,
) -> EngineResult<TableSchema> {
    let pg = get_session(sessions, session).await?;
    let schema = namespace.schema.as_deref().unwrap_or("public");
    let mut described = read_catalog(&pg.pool, schema, table)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
    described.row_count_estimate = estimate_rows(&pg.pool, schema, table, use_pg_stat).await?;
    Ok(described)
}

async fn read_catalog(
    pool: &PgPool,
    schema: &str,
    table: &str,
) -> Result<TableSchema, sqlx::Error> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    // The server names types and functions relative to this path, which other
    // queries of the pool change: without a fixed one, the same table would
    // read differently from one call to the next.
    sqlx::query("SET LOCAL search_path TO public")
        .execute(&mut *tx)
        .await?;

    let mut gaps = Vec::new();
    let mut described = TableSchema::default();
    let mut gap = |kind, name: &str| {
        gaps.push(SchemaGap {
            kind,
            name: name.to_string(),
            detail: None,
        })
    };

    let details = sqlx::query(TABLE)
        .bind(schema)
        .bind(table)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(details) = details {
        described.comment = details.try_get("comment")?;
        let kind: String = details.try_get("kind")?;
        for (applies, kind) in [
            (
                kind == "p" || details.try_get("is_partition")?,
                SchemaGapKind::Partitioning,
            ),
            (
                details.try_get::<bool, _>("inherits")?
                    && !details.try_get::<bool, _>("is_partition")?,
                SchemaGapKind::Inheritance,
            ),
            (details.try_get("row_security")?, SchemaGapKind::RowSecurity),
            (
                details.try_get::<bool, _>("has_options")? || details.try_get("unlogged")?,
                SchemaGapKind::StorageOption,
            ),
        ] {
            if applies {
                gap(kind, table);
            }
        }
    }

    let mut index_constraints = Vec::new();
    for row in sqlx::query(CONSTRAINTS)
        .bind(schema)
        .bind(table)
        .fetch_all(&mut *tx)
        .await?
    {
        let name: String = row.try_get("name")?;
        let kind: String = row.try_get("kind")?;
        let definition: String = row.try_get("definition")?;
        let columns: Vec<String> = row.try_get("columns")?;
        if row.try_get("has_options")? {
            gap(SchemaGapKind::ConstraintOption, &name);
        }
        match kind.as_str() {
            "p" => {
                described.primary_key = Some(columns);
            }
            "f" => {
                let ref_columns: Vec<String> = row.try_get("ref_columns")?;
                let on_update = referential_action(row.try_get("on_update")?);
                let on_delete = referential_action(row.try_get("on_delete")?);
                let ref_schema: Option<String> = row.try_get("ref_schema")?;
                let ref_table: String = row.try_get("ref_table")?;
                // `SET NULL (column)`: the action applies to part of the key.
                if definition.contains(" SET NULL (") || definition.contains(" SET DEFAULT (") {
                    gap(SchemaGapKind::ConstraintOption, &name);
                }
                for (position, (column, referenced_column)) in
                    columns.into_iter().zip(ref_columns).enumerate()
                {
                    described.foreign_keys.push(ForeignKey {
                        column,
                        referenced_table: ref_table.clone(),
                        referenced_column,
                        referenced_schema: ref_schema.clone(),
                        referenced_database: None,
                        constraint_name: Some(name.clone()),
                        is_virtual: false,
                        position: position as u32,
                        on_delete: on_delete.clone(),
                        on_update: on_update.clone(),
                    });
                }
            }
            "c" => described.checks.push(CheckConstraint {
                expression: check_expression(&definition),
                name: Some(name),
            }),
            // Described by the index that carries it.
            "u" => index_constraints.push(name),
            // PostgreSQL 18 also records NOT NULL here; the columns say it.
            "n" => {}
            _ => {
                gap(SchemaGapKind::Constraint, &name);
                index_constraints.push(name);
            }
        }
    }

    let columns: Vec<ColumnRow> = sqlx::query_as(COLUMNS)
        .bind(schema)
        .bind(table)
        .fetch_all(&mut *tx)
        .await?;
    for (name, data_type, nullable, default, identity, generated, comment, collation) in columns {
        let generated = generated
            .zip(default.clone())
            .map(|(kind, expression)| GeneratedColumn {
                expression: strip_parentheses(&expression).to_string(),
                stored: kind == "s",
            });
        let default_value = default.filter(|_| generated.is_none());
        described.columns.push(TableColumn {
            is_primary_key: described
                .primary_key
                .as_ref()
                .is_some_and(|key| key.contains(&name)),
            is_auto_increment: identity.is_some()
                || default_value
                    .as_deref()
                    .is_some_and(|value| value.contains("nextval(")),
            name,
            data_type,
            nullable,
            // CockroachDB shows the sequence behind an identity as a default.
            default_value: default_value.filter(|_| identity.is_none()),
            generated,
            identity: identity
                .map(|kind| if kind == "a" { "ALWAYS" } else { "BY DEFAULT" }.to_string()),
            comment,
            collation,
        });
    }

    let indexes: Vec<IndexRow> = sqlx::query_as(INDEXES)
        .bind(schema)
        .bind(table)
        .fetch_all(&mut *tx)
        .await?;
    for (name, is_unique, is_primary, method, definition, predicate, columns) in indexes {
        let method = match method.as_str() {
            "prefix" => "btree".to_string(),
            "inverted" => "gin".to_string(),
            _ => method,
        };
        // An expression is no column, and must not pass for one of that name.
        let is_plain = columns
            .iter()
            .all(|column| described.columns.iter().any(|known| &known.name == column))
            && lists_only(&definition, &method, &columns);
        described.indexes.push(TableIndex {
            is_constraint: index_constraints.contains(&name),
            definition: (!is_plain).then_some(definition),
            name,
            columns,
            is_unique,
            is_primary,
            index_type: Some(method),
            predicate: predicate.map(|text| strip_parentheses(&text).to_string()),
        });
    }

    for (name,) in sqlx::query_as::<_, (String,)>(TRIGGERS)
        .bind(schema)
        .bind(table)
        .fetch_all(&mut *tx)
        .await?
    {
        gap(SchemaGapKind::Trigger, &name);
    }
    for (sql, kind) in [
        (TYPES, SchemaGapKind::Type),
        (IDENTITIES, SchemaGapKind::IdentityOption),
    ] {
        let found: Vec<(String, Option<String>)> = sqlx::query_as(sql)
            .bind(schema)
            .bind(table)
            .fetch_all(&mut *tx)
            .await?;
        gaps.extend(
            found
                .into_iter()
                .map(|(name, detail)| SchemaGap { kind, name, detail }),
        );
    }
    tx.commit().await?;
    described.gaps = Some(gaps);
    Ok(described)
}

async fn estimate_rows(
    pool: &PgPool,
    schema: &str,
    table: &str,
    use_pg_stat: bool,
) -> EngineResult<Option<u64>> {
    const SMALL_TABLE_MAX_ROWS: i64 = 100_000;
    const SMALL_TABLE_MAX_BYTES: i64 = 64 * 1024 * 1024;

    if !use_pg_stat {
        return count_or_estimate(pool, schema, table)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)));
    }

    let (estimate_rows, total_bytes) = {
        // PostgreSQL: use pg_stat_user_tables + pg_class
        let stats: Option<(Option<i64>, Option<f64>, i64)> = sqlx::query_as(
            r#"
            SELECT s.n_live_tup::bigint, c.reltuples::double precision,
                   pg_total_relation_size(c.oid)::bigint
            FROM pg_class c
            JOIN pg_namespace n ON n.oid = c.relnamespace
            LEFT JOIN pg_stat_user_tables s ON s.relid = c.oid
            WHERE n.nspname = $1 AND c.relname = $2
            "#,
        )
        .bind(schema)
        .bind(table)
        .fetch_optional(pool)
        .await
        .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;

        let (n_live_tup, reltuples, total_bytes) = stats.unwrap_or((None, None, 0));
        let est = n_live_tup.or_else(|| {
            reltuples.and_then(|r| {
                if r >= 0.0 {
                    Some(r.floor() as i64)
                } else {
                    None
                }
            })
        });
        (est, total_bytes)
    };

    let small_by_rows = estimate_rows
        .map(|v| v <= SMALL_TABLE_MAX_ROWS)
        .unwrap_or(false);
    let small_by_bytes = total_bytes <= SMALL_TABLE_MAX_BYTES;
    let should_count_exact = small_by_rows || small_by_bytes;

    Ok(if should_count_exact {
        let count_sql = format!(
            "SELECT COUNT(*)::bigint FROM {}.{}",
            quote_ident(schema),
            quote_ident(table)
        );
        let exact_count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count_sql.as_str()))
            .fetch_one(pool)
            .await
            .map_err(|e| EngineError::execution_error(pg_error_message(&e)))?;
        if exact_count < 0 {
            None
        } else {
            Some(exact_count as u64)
        }
    } else {
        estimate_rows.and_then(|c| if c < 0 { None } else { Some(c as u64) })
    })
}

fn referential_action(code: Option<String>) -> Option<String> {
    let action = match code?.as_str() {
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => return None,
    };
    Some(action.to_string())
}

/// CockroachDB keeps no size for a table, and its row estimate is missing or 0
/// until statistics are collected: the rows are counted, up to a limit.
async fn count_or_estimate(
    pool: &PgPool,
    schema: &str,
    table: &str,
) -> Result<Option<u64>, sqlx::Error> {
    const COUNTED_ROWS: i64 = 100_000;

    let sql = format!(
        "SELECT count(*) FROM (SELECT 1 FROM {}.{} LIMIT {})",
        quote_ident(schema),
        quote_ident(table),
        COUNTED_ROWS + 1
    );
    let counted: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .fetch_one(pool)
        .await?;
    if counted <= COUNTED_ROWS {
        return Ok(u64::try_from(counted).ok());
    }
    let estimate: Result<Option<Option<i64>>, _> = sqlx::query_scalar(
        "SELECT s.estimated_row_count::int8 FROM crdb_internal.table_row_statistics s \
         JOIN pg_catalog.pg_class c ON c.oid::int8 = s.table_id \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname::text = $1 AND c.relname::text = $2",
    )
    .bind(schema)
    .bind(table)
    .fetch_optional(pool)
    .await;
    Ok(estimate
        .ok()
        .flatten()
        .flatten()
        .filter(|rows| *rows > COUNTED_ROWS)
        .map(|rows| rows as u64))
}

/// The expression of `CHECK ((x > 0)) NOT VALID`.
fn check_expression(definition: &str) -> String {
    let body = definition.strip_prefix("CHECK ").unwrap_or(definition);
    let end = closing_parenthesis(body).map_or(body.len(), |end| end + 1);
    strip_parentheses(strip_parentheses(&body[..end])).to_string()
}

fn strip_parentheses(text: &str) -> &str {
    let text = text.trim();
    match closing_parenthesis(text) {
        Some(end) if end + 1 == text.len() => text[1..end].trim(),
        _ => text,
    }
}

/// Where the parenthesis that opens `text` closes, outside quoted text.
fn closing_parenthesis(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    for (index, c) in text.char_indices() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            (None, _) if index == 0 => return None,
            _ => {}
        }
    }
    None
}

/// Whether the statement names the columns and nothing more: no sort order,
/// operator class, collation, included column or storage option.
fn lists_only(definition: &str, method: &str, columns: &[String]) -> bool {
    let Some(mut rest) = definition
        .split_once(" USING ")
        .and_then(|(_, rest)| rest.strip_prefix(method))
        .and_then(|rest| rest.strip_prefix(" ("))
    else {
        return false;
    };
    for (index, column) in columns.iter().enumerate() {
        let quoted = quote_ident(column);
        let Some(after) = rest
            .strip_prefix(quoted.as_str())
            .or_else(|| rest.strip_prefix(column.as_str()))
        else {
            return false;
        };
        // CockroachDB spells out the default order.
        rest = after.strip_prefix(" ASC").unwrap_or(after);
        if index + 1 < columns.len() {
            let Some(next) = rest.strip_prefix(", ") else {
                return false;
            };
            rest = next;
        }
    }
    rest.strip_prefix(')')
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(" WHERE "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_loses_its_own_parentheses_only() {
        for (definition, expected) in [
            ("CHECK ((price > (0)::numeric))", "price > (0)::numeric"),
            (
                "CHECK (((a <> 3) OR (b IS NULL))) NOT VALID",
                "(a <> 3) OR (b IS NULL)",
            ),
            ("CHECK ((a > 1) AND (b > 1))", "(a > 1) AND (b > 1)"),
            ("CHECK ((a <> ')'::text))", "a <> ')'::text"),
            ("CHECK (flag) NO INHERIT", "flag"),
        ] {
            assert_eq!(check_expression(definition), expected);
        }
    }

    #[test]
    fn an_index_keeps_its_statement_when_the_columns_do_not_say_it_all() {
        let columns = ["a".to_string(), "Order".to_string()];
        let plain = |tail: &str| {
            lists_only(
                &format!("CREATE INDEX i ON s.t USING btree {tail}"),
                "btree",
                &columns,
            )
        };
        assert!(plain("(a, \"Order\")"));
        assert!(plain("(a ASC, \"Order\" ASC)"));
        assert!(plain("(a, \"Order\") WHERE (a > 1)"));
        for tail in [
            "(a DESC, \"Order\")",
            "(a, \"Order\" text_pattern_ops)",
            "(a, \"Order\") INCLUDE (b)",
            "(a, \"Order\") NULLS NOT DISTINCT",
            "(a, \"Order\") WITH (fillfactor='70')",
        ] {
            assert!(!plain(tail), "{tail}");
        }
    }
}
