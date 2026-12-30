// SPDX-License-Identifier: Apache-2.0

//! Writes the tables of a schema as a script that creates them again.

use qore_core::types::{Namespace, TableSchema};
use qore_sql::ddl::{
    DdlDialect, DdlScript, TableDefinition, create_tables, describe_gap, referenced_first,
};
use qore_sql::generator::SqlDialect;

/// The tables, in an order in which the script can be run: each comes after
/// those that it references, and the foreign keys of a cycle come last. What
/// the statements leave out is said in comments. Null when the driver does not
/// speak SQL.
pub fn generate_tables_ddl(
    tables: &[(String, TableSchema)],
    namespace: &Namespace,
    driver_id: &str,
) -> Option<String> {
    let Some(dialect) = DdlDialect::from_driver_id(driver_id) else {
        let dialect = SqlDialect::from_driver_id(driver_id)?;
        let tables = tables
            .iter()
            .map(|(name, schema)| generate_create_table_ddl(schema, name, namespace, dialect));
        return Some(tables.map(|table| table + "\n").collect());
    };

    let definitions: Vec<TableDefinition> = tables
        .iter()
        .map(|(name, schema)| TableDefinition::from_schema(schema, namespace, name))
        .collect();
    let ordered = referenced_first(definitions.iter().collect(), dialect);
    let (created, added) = create_tables(&ordered, dialect);

    let mut output = String::new();
    for (table, script) in &created {
        let name = dialect.qualify(&table.namespace, &table.table_name);
        output.push_str(&format!("-- Table: {}\n", in_comment(&name)));
        for gap in &table.gaps {
            let gap = in_comment(&describe_gap(gap));
            output.push_str(&format!("-- WARNING: not exported: {gap}\n"));
        }
        write_script(&mut output, script);
        output.push('\n');
    }
    if !added.is_empty() {
        output.push_str("-- Foreign keys between tables that reference each other\n");
        for (_, script) in &added {
            write_script(&mut output, script);
        }
        output.push('\n');
    }
    Some(output)
}

fn write_script(output: &mut String, script: &DdlScript) {
    for warning in &script.warnings {
        let mut line = warning.code.to_string();
        for (name, value) in &warning.params {
            line.push_str(&format!(" {name}={value}"));
        }
        output.push_str(&format!("-- WARNING: {}\n", in_comment(&line)));
    }
    for statement in &script.statements {
        output.push_str(statement);
        output.push('\n');
    }
}

/// A name holding a line break must not end the comment that shows it.
pub fn in_comment(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

/// For the warehouses whose DDL is not covered: columns, keys and indexes only.
fn generate_create_table_ddl(
    schema: &TableSchema,
    table_name: &str,
    namespace: &Namespace,
    dialect: SqlDialect,
) -> String {
    let mut output = String::new();
    let qualified = dialect.qualified_table(namespace, table_name);

    output.push_str(&format!("-- Table: {}\n", in_comment(&qualified)));
    output.push_str(&format!("CREATE TABLE {} (\n", qualified));

    let mut parts: Vec<String> = Vec::new();

    for col in &schema.columns {
        let mut def = format!("  {} {}", dialect.quote_ident(&col.name), col.data_type);

        if !col.nullable {
            def.push_str(" NOT NULL");
        }

        if let Some(ref default_val) = col.default_value {
            if !default_val.is_empty() {
                def.push_str(&format!(" DEFAULT {}", default_val));
            }
        }

        parts.push(def);
    }

    if let Some(ref pk_cols) = schema.primary_key {
        if !pk_cols.is_empty() {
            let pk_quoted: Vec<String> = pk_cols.iter().map(|c| dialect.quote_ident(c)).collect();
            parts.push(format!("  PRIMARY KEY ({})", pk_quoted.join(", ")));
        }
    }

    // Skip virtual relations: only emit real FK constraints.
    for fk in &schema.foreign_keys {
        if fk.is_virtual {
            continue;
        }

        let constraint_prefix = if let Some(ref name) = fk.constraint_name {
            format!("  CONSTRAINT {} ", dialect.quote_ident(name))
        } else {
            "  ".to_string()
        };

        let ref_table = if let Some(ref ref_schema) = fk.referenced_schema {
            format!(
                "{}.{}",
                dialect.quote_ident(ref_schema),
                dialect.quote_ident(&fk.referenced_table)
            )
        } else {
            dialect.quote_ident(&fk.referenced_table)
        };

        parts.push(format!(
            "{}FOREIGN KEY ({}) REFERENCES {} ({})",
            constraint_prefix,
            dialect.quote_ident(&fk.column),
            ref_table,
            dialect.quote_ident(&fk.referenced_column),
        ));
    }

    output.push_str(&parts.join(",\n"));
    output.push_str("\n);\n");

    for idx in &schema.indexes {
        if idx.is_primary {
            continue;
        }

        let idx_cols: Vec<String> = idx.columns.iter().map(|c| dialect.quote_ident(c)).collect();
        let unique = if idx.is_unique { "UNIQUE " } else { "" };

        output.push_str(&format!(
            "CREATE {}INDEX {} ON {} ({});\n",
            unique,
            dialect.quote_ident(&idx.name),
            qualified,
            idx_cols.join(", "),
        ));
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use qore_core::types::{ForeignKey, SchemaGap, SchemaGapKind, TableColumn, TableIndex};

    fn table(name: &str, references: &[&str]) -> (String, TableSchema) {
        let column = |name: &str| TableColumn {
            name: name.to_string(),
            data_type: "integer".to_string(),
            is_primary_key: name == "id",
            nullable: name != "id",
            ..Default::default()
        };
        let mut columns = vec![column("id")];
        columns.extend(references.iter().map(|target| column(target)));
        let schema = TableSchema {
            columns,
            primary_key: Some(vec!["id".to_string()]),
            foreign_keys: references
                .iter()
                .map(|target| ForeignKey {
                    column: target.to_string(),
                    referenced_table: target.to_string(),
                    referenced_column: "id".to_string(),
                    referenced_schema: Some("public".to_string()),
                    constraint_name: Some(format!("{name}_{target}")),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        (name.to_string(), schema)
    }

    fn position(script: &str, part: &str) -> usize {
        script
            .find(part)
            .unwrap_or_else(|| panic!("{part} is not in {script}"))
    }

    #[test]
    fn a_table_comes_after_those_it_references() {
        let namespace = Namespace::with_schema("testdb", "public");
        let tables = [table("a", &["b"]), table("b", &[])];
        let script = generate_tables_ddl(&tables, &namespace, "postgres").unwrap();
        assert!(position(&script, "-- Table: \"public\".\"b\"") < position(&script, "\"a\""));
        assert!(!script.contains("ALTER TABLE"));
    }

    #[test]
    fn the_keys_of_a_cycle_come_last() {
        let namespace = Namespace::with_schema("testdb", "public");
        let tables = [table("a", &["b"]), table("b", &["a"])];
        let script = generate_tables_ddl(&tables, &namespace, "postgres").unwrap();
        let added = position(
            &script,
            "ALTER TABLE \"public\".\"a\" ADD CONSTRAINT \"a_b\"",
        );
        assert!(added > position(&script, "CREATE TABLE \"public\".\"b\""));
        assert_eq!(script.matches("FOREIGN KEY").count(), 2);
    }

    #[test]
    fn what_is_left_out_is_said() {
        let namespace = Namespace::with_schema("testdb", "public");
        let mut events = table("events", &[]);
        events.1.gaps = Some(vec![SchemaGap {
            kind: SchemaGapKind::Trigger,
            name: "audit\nDROP TABLE x;".to_string(),
            detail: None,
        }]);
        let script = generate_tables_ddl(&[events], &namespace, "postgres").unwrap();
        assert!(script.contains("-- WARNING: not exported: TRIGGER audit DROP TABLE x;\n"));
    }

    #[test]
    fn warehouses_keep_columns_keys_and_indexes() {
        let namespace = Namespace::with_schema("testdb", "public");
        let mut orders = table("orders", &["users"]);
        orders.1.foreign_keys[0].is_virtual = true;
        orders.1.indexes = vec![TableIndex {
            name: "by_user".to_string(),
            columns: vec!["users".to_string()],
            ..Default::default()
        }];
        let script = generate_tables_ddl(&[orders], &namespace, "snowflake").unwrap();
        assert!(script.contains("\"id\" integer NOT NULL"));
        assert!(script.contains("PRIMARY KEY (\"id\")"));
        assert!(script.contains("CREATE INDEX \"by_user\""));
        assert!(!script.contains("FOREIGN KEY"));
        assert!(generate_tables_ddl(&[], &namespace, "mongodb").is_none());
    }
}
