// SPDX-License-Identifier: Apache-2.0

//! Reads a table from the `sys` catalog.
//!
//! Synapse lacks some of these views: only the columns have to be there, and
//! what the server refuses to show is reported as a gap.

use std::collections::BTreeMap;

use qore_core::error::{EngineError, EngineResult};
use qore_core::types::{
    CheckConstraint, ForeignKey, GeneratedColumn, SchemaGap, SchemaGapKind, TableColumn,
    TableIndex, TableSchema,
};
use tiberius::{Row, ToSql};

use super::MssqlClient;

const COLUMNS: &str = "\
SELECT c.name, \
       CASE WHEN ty.is_user_defined = 1 \
            THEN QUOTENAME(SCHEMA_NAME(ty.schema_id)) + '.' + QUOTENAME(ty.name) \
            ELSE ty.name + CASE \
              WHEN ty.name IN ('varchar', 'char', 'varbinary', 'binary') THEN '(' + CASE \
                WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END + ')' \
              WHEN ty.name IN ('nvarchar', 'nchar') THEN '(' + CASE \
                WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')' \
              WHEN ty.name IN ('decimal', 'numeric') \
              THEN '(' + CAST(c.precision AS varchar(3)) + ',' + CAST(c.scale AS varchar(3)) + ')' \
              WHEN ty.name IN ('datetime2', 'time', 'datetimeoffset') \
              THEN '(' + CAST(c.scale AS varchar(3)) + ')' ELSE '' END END, \
       c.is_nullable, dc.definition, c.is_identity, \
       CAST(ic.seed_value AS varchar(40)) + ',' + CAST(ic.increment_value AS varchar(40)), \
       CASE WHEN ty.is_user_defined = 0 AND c.collation_name \
                 <> CAST(DATABASEPROPERTYEX(DB_NAME(), 'Collation') AS nvarchar(128)) \
            THEN c.collation_name END, \
       c.is_computed \
FROM sys.columns c \
JOIN sys.types ty ON ty.user_type_id = c.user_type_id \
LEFT JOIN sys.default_constraints dc ON dc.object_id = c.default_object_id \
LEFT JOIN sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
WHERE c.object_id = @P1 \
ORDER BY c.column_id";

const COMPUTED: &str = "\
SELECT name, definition, is_persisted FROM sys.computed_columns WHERE object_id = @P1";

const COMMENTS: &str = "\
SELECT c.name, CAST(p.value AS nvarchar(max)) \
FROM sys.extended_properties p \
LEFT JOIN sys.columns c ON c.object_id = p.major_id AND c.column_id = p.minor_id \
WHERE p.class = 1 AND p.name = N'MS_Description' AND p.major_id = @P1";

const INDEXES: &str = "\
SELECT i.name, i.type_desc, i.is_unique, i.is_primary_key, i.is_unique_constraint, \
       i.filter_definition, c.name, ic.is_descending_key, ic.is_included_column, \
       CAST(CASE WHEN i.is_disabled = 1 OR i.ignore_dup_key = 1 THEN 1 ELSE 0 END AS bit) \
FROM sys.indexes i \
JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
WHERE i.object_id = @P1 AND i.name IS NOT NULL \
ORDER BY i.name, ic.is_included_column, ic.key_ordinal, ic.index_column_id";

const FOREIGN_KEYS: &str = "\
SELECT f.name, pc.name, SCHEMA_NAME(rt.schema_id), rt.name, rc.name, \
       REPLACE(f.delete_referential_action_desc, '_', ' '), \
       REPLACE(f.update_referential_action_desc, '_', ' '), \
       CAST(CASE WHEN f.is_disabled = 1 OR f.is_not_trusted = 1 THEN 1 ELSE 0 END AS bit) \
FROM sys.foreign_keys f \
JOIN sys.foreign_key_columns fc ON fc.constraint_object_id = f.object_id \
JOIN sys.columns pc ON pc.object_id = fc.parent_object_id AND pc.column_id = fc.parent_column_id \
JOIN sys.objects rt ON rt.object_id = f.referenced_object_id \
JOIN sys.columns rc \
  ON rc.object_id = fc.referenced_object_id AND rc.column_id = fc.referenced_column_id \
WHERE f.parent_object_id = @P1 \
ORDER BY f.name, fc.constraint_column_id";

const CHECKS: &str = "\
SELECT name, definition, \
       CAST(CASE WHEN is_disabled = 1 OR is_not_trusted = 1 THEN 1 ELSE 0 END AS bit) \
FROM sys.check_constraints WHERE parent_object_id = @P1 ORDER BY name";

const TRIGGERS: &str = "SELECT name FROM sys.triggers WHERE parent_id = @P1 ORDER BY name";

const ROW_COUNT: &str = "\
SELECT SUM(rows), COUNT(DISTINCT partition_number) FROM sys.partitions \
WHERE object_id = @P1 AND index_id IN (0, 1)";

// These came with SQL Server 2014 and 2016: an older server has no such table.
const STORAGE: &str = "\
SELECT CAST(CASE WHEN temporal_type <> 0 OR is_memory_optimized = 1 THEN 1 ELSE 0 END AS bit) \
FROM sys.tables WHERE object_id = @P1";

fn failed(error: tiberius::error::Error) -> EngineError {
    EngineError::execution_error(error.to_string())
}

fn text(row: &Row, index: usize) -> Option<String> {
    row.get::<&str, _>(index).map(str::to_string)
}

fn flag(row: &Row, index: usize) -> bool {
    row.get(index).unwrap_or(false)
}

struct Reader<'a> {
    client: &'a mut MssqlClient,
    gaps: Vec<SchemaGap>,
}

impl Reader<'_> {
    async fn rows(
        &mut self,
        sql: &str,
        params: &[&dyn ToSql],
    ) -> Result<Vec<Row>, tiberius::error::Error> {
        self.client
            .query(sql, params)
            .await?
            .into_first_result()
            .await
    }

    /// Nothing, and a gap, when the server does not have what `sql` reads.
    async fn optional_rows(
        &mut self,
        sql: &str,
        object: &dyn ToSql,
        part: &str,
    ) -> EngineResult<Vec<Row>> {
        match self.rows(sql, &[object]).await {
            Ok(rows) => Ok(rows),
            Err(tiberius::error::Error::Server(_)) => {
                self.gap(SchemaGapKind::Unavailable, part);
                Ok(Vec::new())
            }
            Err(error) => Err(failed(error)),
        }
    }

    fn gap(&mut self, kind: SchemaGapKind, name: &str) {
        self.gaps.push(SchemaGap {
            kind,
            name: name.to_string(),
            detail: None,
        });
    }
}

pub(super) async fn describe_table(
    client: &mut MssqlClient,
    schema: &str,
    table: &str,
) -> EngineResult<TableSchema> {
    let mut reader = Reader {
        client,
        gaps: Vec::new(),
    };

    // The names are bound, never written in the statement (audit B3-C2).
    let object = reader
        .rows(
            "SELECT o.object_id FROM sys.objects o \
             JOIN sys.schemas s ON s.schema_id = o.schema_id \
             WHERE s.name = @P1 AND o.name = @P2 AND o.type IN ('U', 'V', 'ET')",
            &[&schema, &table],
        )
        .await
        .map_err(failed)?;
    let Some(object) = object.first().and_then(|row| row.get::<i32, _>(0)) else {
        return Ok(TableSchema::default());
    };

    let mut computed: BTreeMap<String, GeneratedColumn> = reader
        .optional_rows(COMPUTED, &object, "GENERATED")
        .await?
        .iter()
        .filter_map(|row| {
            let generated = GeneratedColumn {
                expression: unwrap(&text(row, 1)?).to_string(),
                stored: flag(row, 2),
            };
            Some((text(row, 0)?, generated))
        })
        .collect();
    let mut comments: BTreeMap<Option<String>, String> = reader
        .optional_rows(COMMENTS, &object, "COMMENT")
        .await?
        .iter()
        .filter_map(|row| Some((text(row, 0), text(row, 1).filter(|text| !text.is_empty())?)))
        .collect();

    let mut columns: Vec<TableColumn> = Vec::new();
    for row in reader.rows(COLUMNS, &[&object]).await.map_err(failed)? {
        let name = text(&row, 0).unwrap_or_default();
        let generated = computed.remove(&name);
        if flag(&row, 7) && generated.is_none() {
            reader.gap(SchemaGapKind::Unavailable, &name);
        }
        columns.push(TableColumn {
            data_type: text(&row, 1).unwrap_or_default(),
            nullable: flag(&row, 2),
            default_value: text(&row, 3),
            is_auto_increment: flag(&row, 4),
            identity: text(&row, 5).filter(|identity| identity != "1,1"),
            collation: text(&row, 6),
            comment: comments.remove(&Some(name.clone())),
            generated,
            name,
            ..Default::default()
        });
    }

    let mut indexes: Vec<TableIndex> = Vec::new();
    let mut parts: Vec<Vec<(String, bool, bool)>> = Vec::new();
    for row in reader.optional_rows(INDEXES, &object, "INDEX").await? {
        let name = text(&row, 0).unwrap_or_default();
        if indexes.last().is_none_or(|index| index.name != name) {
            if flag(&row, 9) {
                reader.gap(SchemaGapKind::StorageOption, &name);
            }
            indexes.push(TableIndex {
                name,
                index_type: text(&row, 1).map(|kind| kind.to_ascii_lowercase()),
                is_unique: flag(&row, 2),
                is_primary: flag(&row, 3),
                is_constraint: flag(&row, 4),
                predicate: text(&row, 5),
                ..Default::default()
            });
            parts.push(Vec::new());
        }
        if let (Some(column), Some(last)) = (text(&row, 6), parts.last_mut()) {
            last.push((column, flag(&row, 7), flag(&row, 8)));
        }
    }
    for (index, parts) in indexes.iter_mut().zip(&parts) {
        complete_index(index, parts, schema, table);
        if index.definition.is_none() && !is_modelled(index) {
            reader.gap(SchemaGapKind::Unavailable, &index.name);
        }
    }
    let has_clustered = indexes
        .iter()
        .any(|index| !index.is_primary && is_clustered(index));
    let primary = indexes.iter().find(|index| index.is_primary);
    // Clustered unless told otherwise, or unless another index is.
    if let Some(primary) = primary.filter(|index| !is_clustered(index) && !has_clustered) {
        reader.gap(SchemaGapKind::StorageOption, &primary.name);
    }
    let primary_key = primary.map(|index| index.columns.clone());
    for column in &mut columns {
        column.is_primary_key = primary_key
            .as_ref()
            .is_some_and(|key| key.contains(&column.name));
    }

    let mut foreign_keys: Vec<ForeignKey> = Vec::new();
    for row in reader
        .optional_rows(FOREIGN_KEYS, &object, "FOREIGN KEY")
        .await?
    {
        let name = text(&row, 0);
        let action = |index| text(&row, index).filter(|action| action != "NO ACTION");
        let is_first = foreign_keys
            .last()
            .is_none_or(|key| key.constraint_name != name);
        if is_first && flag(&row, 7) {
            reader.gap(
                SchemaGapKind::ConstraintOption,
                name.as_deref().unwrap_or_default(),
            );
        }
        foreign_keys.push(ForeignKey {
            column: text(&row, 1).unwrap_or_default(),
            referenced_schema: text(&row, 2),
            referenced_table: text(&row, 3).unwrap_or_default(),
            referenced_column: text(&row, 4).unwrap_or_default(),
            on_delete: action(5),
            on_update: action(6),
            constraint_name: name,
            ..Default::default()
        });
    }
    ForeignKey::number_positions(&mut foreign_keys);

    let mut checks = Vec::new();
    for row in reader.optional_rows(CHECKS, &object, "CHECK").await? {
        let name = text(&row, 0).unwrap_or_default();
        match text(&row, 1) {
            Some(definition) => checks.push(CheckConstraint {
                name: Some(name.clone()),
                expression: unwrap(&definition).to_string(),
            }),
            None => reader.gap(SchemaGapKind::Unavailable, &name),
        }
        if flag(&row, 2) {
            reader.gap(SchemaGapKind::ConstraintOption, &name);
        }
    }
    for row in reader.optional_rows(TRIGGERS, &object, "TRIGGER").await? {
        let name = text(&row, 0).unwrap_or_default();
        reader.gap(SchemaGapKind::Trigger, &name);
    }
    let sizes = reader.optional_rows(ROW_COUNT, &object, "ROWS").await?;
    let sizes = sizes.first();
    if sizes.and_then(|row| row.get::<i32, _>(1)) > Some(1) {
        reader.gap(SchemaGapKind::Partitioning, table);
    }
    match reader.rows(STORAGE, &[&object]).await {
        Ok(rows) if rows.first().is_some_and(|row| flag(row, 0)) => {
            reader.gap(SchemaGapKind::StorageOption, table);
        }
        Ok(_) | Err(tiberius::error::Error::Server(_)) => {}
        Err(error) => return Err(failed(error)),
    }

    Ok(TableSchema {
        columns,
        primary_key,
        foreign_keys,
        row_count_estimate: sizes
            .and_then(|row| row.get::<i64, _>(0))
            .map(|rows| rows.max(0) as u64),
        indexes,
        checks,
        comment: comments.remove(&None),
        gaps: Some(reader.gaps),
    })
}

fn is_clustered(index: &TableIndex) -> bool {
    index
        .index_type
        .as_deref()
        .is_some_and(|kind| kind.starts_with("clustered"))
}

fn is_modelled(index: &TableIndex) -> bool {
    index
        .index_type
        .as_deref()
        .is_some_and(|kind| kind.contains("clustered"))
}

/// Fills the key columns, and the statement when they do not say it all.
fn complete_index(
    index: &mut TableIndex,
    parts: &[(String, bool, bool)],
    schema: &str,
    table: &str,
) {
    let kind = index.index_type.clone().unwrap_or_default();
    let is_columnstore = kind.contains("columnstore");
    index.columns = parts
        .iter()
        .filter(|(_, _, included)| is_columnstore || !included)
        .map(|(column, _, _)| column.clone())
        .collect();
    let is_plain = parts
        .iter()
        .all(|(_, descending, included)| !descending && !included);
    if is_plain && !is_columnstore || index.is_primary || !kind.contains("clustered") {
        return;
    }

    let list = |included: bool| {
        parts
            .iter()
            .filter(|part| is_columnstore || part.2 == included)
            .map(|(column, descending, _)| {
                let order = if *descending { " DESC" } else { "" };
                format!("{}{order}", quote(column))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    // A clustered columnstore index holds the whole table.
    let mut body = match kind.as_str() {
        "clustered columnstore" => String::new(),
        _ => format!(" ({})", list(false)),
    };
    if !is_columnstore && parts.iter().any(|part| part.2) {
        body.push_str(&format!(" INCLUDE ({})", list(true)));
    }
    if let Some(predicate) = &index.predicate {
        body.push_str(&format!(" WHERE {predicate}"));
    }
    index.definition = Some(format!(
        "CREATE {}{} INDEX {} ON {}.{}{body}",
        if index.is_unique { "UNIQUE " } else { "" },
        kind.to_ascii_uppercase(),
        quote(&index.name),
        quote(schema),
        quote(table),
    ));
}

fn quote(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// Expressions are stored with parentheses that the clause writes itself.
fn unwrap(expression: &str) -> &str {
    let expression = expression.trim();
    let mut depth = 0i32;
    let mut close = None;
    for (index, c) in expression.char_indices() {
        match (close, c) {
            (Some(expected), _) if expected == c => close = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => close = Some(c),
            (None, '[') => close = Some(']'),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            let is_whole = index + 1 == expression.len() && expression.starts_with('(');
            return if is_whole {
                &expression[1..index]
            } else {
                expression
            };
        }
    }
    expression
}

#[cfg(test)]
mod tests {
    use super::unwrap;

    #[test]
    fn only_parentheses_around_the_whole_expression_go() {
        assert_eq!(unwrap("([a]>(0))"), "[a]>(0)");
        assert_eq!(unwrap("(a) + (b)"), "(a) + (b)");
        assert_eq!(unwrap("([a)]=')' AND (1=1))"), "[a)]=')' AND (1=1)");
        assert_eq!(unwrap("[a]"), "[a]");
        assert_eq!(unwrap("é"), "é");
    }
}
