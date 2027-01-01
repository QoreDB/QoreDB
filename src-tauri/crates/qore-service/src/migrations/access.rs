// SPDX-License-Identifier: Apache-2.0

//! What `qore migrate` may do with a saved connection. Applying needs its own
//! opt-in: exposing a connection to agents promises read-only access, and must
//! never turn into a write.

use qore_core::{ConnectionConfig, SessionId};
use qore_drivers::session_manager::SessionManager;

use super::drivers::{has_search_path, is_mysql_family, is_sqlserver};
use crate::agent_access::AgentVault;
use crate::vault::credentials::{SavedConnection, StoredCredentials};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationAccess {
    /// `status` and `plan`.
    Inspect,
    /// `apply`.
    Apply,
}

/// Checks the opt-in before any secret is read, then opens a session that can
/// only write when `access` asks for it.
pub async fn open_session(
    vault: &AgentVault,
    session_manager: &SessionManager,
    connection_id: &str,
    access: MigrationAccess,
    database: Option<&str>,
) -> Result<SessionId, String> {
    let mut saved = vault.get(connection_id)?;
    require_access(&saved, access)?;
    if let Some(database) = database {
        aim_at(&mut saved, database)?;
    }
    let creds = vault.credentials(connection_id)?;
    let session = crate::connection::connect(session_manager, config(&saved, &creds, access)?)
        .await
        .map_err(|e| e.sanitized())?;
    session_manager
        .set_saved_connection_identity(session, saved.id.clone(), saved.name.clone())
        .await;
    Ok(session)
}

/// Statements run in the database of the session on most engines, whatever they
/// are told: it has to be the one asked for.
fn aim_at(connection: &mut SavedConnection, database: &str) -> Result<(), String> {
    let driver = connection.driver.as_str();
    if has_search_path(driver) || is_sqlserver(driver) || is_mysql_family(driver) {
        connection.database = Some(database.to_string());
        return Ok(());
    }
    // The only one of an embedded engine.
    if database == "main" || connection.database.as_deref() == Some(database) {
        return Ok(());
    }
    Err(format!(
        "Driver '{driver}' does not support choosing a target database"
    ))
}

fn require_access(connection: &SavedConnection, access: MigrationAccess) -> Result<(), String> {
    match access {
        MigrationAccess::Inspect
            if connection.expose_to_agents || connection.allow_cli_migrations =>
        {
            Ok(())
        }
        _ if !connection.allow_cli_migrations => Err(format!(
            "Connection '{}' does not allow migrations from the command line. Enable it in \
             QoreDB under Settings > AI agents.",
            connection.id
        )),
        MigrationAccess::Apply if connection.read_only => {
            Err(format!("Connection '{}' is read-only.", connection.id))
        }
        _ => Ok(()),
    }
}

fn config(
    connection: &SavedConnection,
    creds: &StoredCredentials,
    access: MigrationAccess,
) -> Result<ConnectionConfig, String> {
    let mut config = connection
        .to_connection_config(creds)
        .map_err(|e| e.sanitized_message())?;
    config.read_only = access == MigrationAccess::Inspect;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensitive::Sensitive;

    fn connection(exposed: bool, migrations: bool, read_only: bool) -> SavedConnection {
        serde_json::from_value(serde_json::json!({
            "id": "c1", "name": "c1", "driver": "postgres",
            "environment": "production", "read_only": read_only,
            "expose_to_agents": exposed, "allow_cli_migrations": migrations,
            "host": "localhost", "port": 5432, "username": "u", "database": null,
            "ssl": false, "ssh_tunnel": null, "project_id": "default"
        }))
        .unwrap()
    }

    #[test]
    fn exposure_to_agents_never_grants_a_write() {
        let exposed = connection(true, false, false);
        assert!(require_access(&exposed, MigrationAccess::Inspect).is_ok());
        let error = require_access(&exposed, MigrationAccess::Apply).unwrap_err();
        assert!(error.contains("does not allow migrations"), "{error}");
    }

    #[test]
    fn a_connection_without_any_opt_in_is_not_even_read() {
        let hidden = connection(false, false, false);
        for access in [MigrationAccess::Inspect, MigrationAccess::Apply] {
            assert!(require_access(&hidden, access).is_err());
        }
    }

    #[test]
    fn the_opt_in_does_not_lift_read_only() {
        let allowed = connection(false, true, false);
        assert!(require_access(&allowed, MigrationAccess::Inspect).is_ok());
        assert!(require_access(&allowed, MigrationAccess::Apply).is_ok());
        let read_only = connection(false, true, true);
        assert!(require_access(&read_only, MigrationAccess::Inspect).is_ok());
        assert!(require_access(&read_only, MigrationAccess::Apply).is_err());
    }

    #[test]
    fn the_session_opens_on_the_chosen_database() {
        let mut saved = connection(false, true, false);
        aim_at(&mut saved, "other").unwrap();
        assert_eq!(saved.database.as_deref(), Some("other"));

        saved.driver = "sqlite".into();
        saved.database = None;
        assert!(aim_at(&mut saved, "main").is_ok());
        assert!(aim_at(&mut saved, "other").is_err());
    }

    #[test]
    fn only_apply_opens_a_writable_session() {
        let creds = StoredCredentials {
            db_password: Sensitive::new("pw".to_string()),
            ssh_password: None,
            ssh_key_passphrase: None,
            proxy_password: None,
        };
        let allowed = connection(false, true, false);
        let read_only = |access| config(&allowed, &creds, access).unwrap().read_only;
        assert!(read_only(MigrationAccess::Inspect));
        assert!(!read_only(MigrationAccess::Apply));
    }
}
