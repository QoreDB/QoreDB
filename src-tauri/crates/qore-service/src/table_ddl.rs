// SPDX-License-Identifier: Apache-2.0

//! What the forms that create and change a table are built on.

use qore_core::types::{Namespace, SessionId};
use qore_drivers::session_manager::SessionManager;
use qore_sql::ddl::{DdlDialect, alter_table, create_table, diff_tables};
pub use qore_sql::ddl::{DdlScript, Renames, TableDefinition};

use crate::error::ServiceError;

pub async fn read_table_definition(
    session_manager: &SessionManager,
    session: SessionId,
    namespace: &Namespace,
    table: &str,
) -> Result<TableDefinition, ServiceError> {
    let driver = session_manager.get_driver(session).await?;
    let schema = driver.describe_table(session, namespace, table).await?;
    Ok(TableDefinition::from_schema(&schema, namespace, table))
}

/// Writes what creates `after`, or what turns `before` into it.
pub fn build_table_ddl(
    driver_id: &str,
    before: Option<&TableDefinition>,
    after: &TableDefinition,
    renames: &Renames,
) -> Result<DdlScript, ServiceError> {
    let dialect = DdlDialect::from_driver_id(driver_id).ok_or_else(|| {
        ServiceError::Message(format!("No DDL can be written for the driver {driver_id}"))
    })?;
    Ok(match before {
        None => create_table(after, dialect),
        Some(before) => {
            let changes = diff_tables(before, after, dialect, renames);
            alter_table(after, &changes, dialect)
        }
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn definition(value: serde_json::Value) -> TableDefinition {
        serde_json::from_value(value).expect("what the interface sends")
    }

    fn orders(columns: serde_json::Value) -> TableDefinition {
        definition(json!({
            "namespace": { "database": "shop", "schema": "public" },
            "tableName": "orders",
            "columns": columns,
        }))
    }

    #[test]
    fn creates_or_changes_depending_on_what_is_known() {
        let id =
            json!({ "name": "id", "type": "integer", "nullable": false, "isPrimaryKey": true });
        let before = orders(json!([id]));
        let after = orders(json!([id, { "name": "note", "type": "text", "nullable": true }]));
        let renames = Renames::default();

        let created = build_table_ddl("supabase", None, &after, &renames).unwrap();
        assert!(created.statements[0].starts_with("CREATE TABLE \"public\".\"orders\""));

        let changed = build_table_ddl("supabase", Some(&before), &after, &renames).unwrap();
        assert_eq!(
            changed.statements,
            ["ALTER TABLE \"public\".\"orders\" ADD COLUMN \"note\" text;"]
        );
    }

    #[test]
    fn a_driver_without_tables_is_refused() {
        let table = orders(json!([]));
        assert!(build_table_ddl("redis", None, &table, &Renames::default()).is_err());
    }
}
