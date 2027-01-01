// SPDX-License-Identifier: Apache-2.0

//! Workspace Connection Store
//!
//! Stores connection metadata as individual JSON files in `.qoredb/connections/`.
//! Credentials (passwords) are stored in the OS keyring, never on disk.
//! One file per connection to minimize Git merge conflicts.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use qore_core::error::{EngineError, EngineResult};

use crate::sensitive::Sensitive;
use crate::vault::backend::CredentialProvider;
use crate::vault::credentials::{SavedConnection, StoredCredentials};
use crate::workspace::write_registry::WriteRegistry;

/// Mirror of `vault::storage::CredsJson` so on-disk credentials interoperate.
#[derive(Serialize, Deserialize)]
struct CredsJson {
    db_password: String,
    ssh_password: Option<String>,
    ssh_key_passphrase: Option<String>,
    #[serde(default)]
    proxy_password: Option<String>,
    /// Where these secrets may be sent. `None` for those saved before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
}

/// The connection file comes with the repository, so somebody else can edit it.
const DESTINATION_CHANGED: &str = "The server of this connection, or the way to reach it, \
     changed since its password was saved. Check it, then enter the password again.";

/// Whether the secrets were withheld because the connection points elsewhere.
pub fn destination_changed(error: &EngineError) -> bool {
    matches!(error, EngineError::ValidationError { message } if message == DESTINATION_CHANGED)
}

/// Identifies what receives the secrets of a connection, and how they travel.
fn destination(connection: &SavedConnection) -> String {
    let ssh = connection.ssh_tunnel.as_ref().map(|ssh| {
        (
            &ssh.host,
            ssh.port,
            &ssh.username,
            &ssh.auth_type,
            &ssh.key_path,
            &ssh.host_key_policy,
            &ssh.proxy_jump,
        )
    });
    let proxy = connection
        .proxy
        .as_ref()
        .map(|proxy| (&proxy.proxy_type, &proxy.host, proxy.port, &proxy.username));
    let options: BTreeMap<_, _> = connection.options.iter().collect();
    let parts = serde_json::json!([
        connection.driver,
        connection.host,
        connection.port,
        connection.ssl,
        connection.ssl_mode,
        connection.ssl_ca_cert,
        connection.mssql_auth,
        connection.search_auth_mode,
        ssh,
        proxy,
        options,
    ]);
    let digest = Sha256::digest(parts.to_string().as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// Connection store that persists metadata in a workspace directory.
pub struct WorkspaceConnectionStore {
    connections_dir: PathBuf,
    /// Keyring service name (unique per workspace).
    service_name: String,
    provider: Box<dyn CredentialProvider>,
    /// Used to mark our own writes so the file watcher ignores them.
    write_registry: Option<WriteRegistry>,
}

impl WorkspaceConnectionStore {
    pub fn new(
        connections_dir: PathBuf,
        service_name: String,
        provider: Box<dyn CredentialProvider>,
    ) -> Self {
        Self {
            connections_dir,
            service_name,
            provider,
            write_registry: None,
        }
    }

    /// Sets the write registry for file watcher self-write exclusion.
    pub fn with_write_registry(mut self, registry: WriteRegistry) -> Self {
        self.write_registry = Some(registry);
        self
    }

    /// Register a file write with the write registry (if present).
    fn register_write(&self, path: &Path) {
        if let Some(ref reg) = self.write_registry {
            reg.register_with_auto_unregister(path.to_path_buf());
        }
    }

    /// Validates that a connection_id is safe to use as a filename.
    /// Rejects path traversal attempts, empty IDs, and dangerous characters.
    fn validate_connection_id(connection_id: &str) -> EngineResult<()> {
        if connection_id.is_empty() {
            return Err(EngineError::internal("Connection ID cannot be empty"));
        }
        if connection_id.contains("..")
            || connection_id.contains('/')
            || connection_id.contains('\\')
            || connection_id.contains('\0')
        {
            return Err(EngineError::internal(
                "Connection ID contains invalid characters",
            ));
        }
        if !connection_id
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
        {
            return Err(EngineError::internal(
                "Connection ID must only contain alphanumeric characters, underscores, or hyphens",
            ));
        }
        Ok(())
    }

    fn connection_file(&self, connection_id: &str) -> EngineResult<PathBuf> {
        Self::validate_connection_id(connection_id)?;
        Ok(self.connections_dir.join(format!("{}.json", connection_id)))
    }

    fn credentials_key(connection_id: &str) -> String {
        format!("creds_{}", connection_id)
    }

    pub fn list_connections(&self) -> EngineResult<Vec<SavedConnection>> {
        if !self.connections_dir.exists() {
            return Ok(Vec::new());
        }

        let entries = fs::read_dir(&self.connections_dir)
            .map_err(|e| EngineError::internal(format!("Failed to read connections dir: {}", e)))?;

        let mut connections = Vec::new();
        for entry in entries {
            let entry = entry
                .map_err(|e| EngineError::internal(format!("Failed to read dir entry: {}", e)))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(content) => match serde_json::from_str::<SavedConnection>(&content) {
                    Ok(conn) => connections.push(conn),
                    Err(e) => {
                        tracing::warn!(
                            "Skipping invalid connection file {}: {}",
                            path.display(),
                            e
                        );
                    }
                },
                Err(e) => {
                    tracing::warn!("Failed to read {}: {}", path.display(), e);
                }
            }
        }

        connections.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(connections)
    }

    pub fn get_connection(&self, connection_id: &str) -> EngineResult<SavedConnection> {
        let path = self.connection_file(connection_id)?;
        let content = fs::read_to_string(&path)
            .map_err(|e| EngineError::internal(format!("Connection not found: {}", e)))?;

        serde_json::from_str(&content)
            .map_err(|e| EngineError::internal(format!("Invalid connection file: {}", e)))
    }

    /// Saves a connection (metadata to file, credentials to keyring).
    pub fn save_connection(
        &self,
        connection: &SavedConnection,
        credentials: &StoredCredentials,
    ) -> EngineResult<()> {
        fs::create_dir_all(&self.connections_dir).map_err(|e| {
            EngineError::internal(format!("Failed to create connections dir: {}", e))
        })?;

        let content = serde_json::to_string_pretty(connection)
            .map_err(|e| EngineError::internal(format!("Serialization error: {}", e)))?;

        let file_path = self.connection_file(&connection.id)?;
        self.register_write(&file_path);
        crate::paths::atomic_write(&file_path, content.as_bytes()).map_err(|e| {
            EngineError::internal(format!("Failed to write connection file: {}", e))
        })?;
        let creds_json = serde_json::to_string(&CredsJson {
            db_password: credentials.db_password.expose().clone(),
            ssh_password: credentials
                .ssh_password
                .as_ref()
                .map(|s| s.expose().clone()),
            ssh_key_passphrase: credentials
                .ssh_key_passphrase
                .as_ref()
                .map(|s| s.expose().clone()),
            proxy_password: credentials
                .proxy_password
                .as_ref()
                .map(|s| s.expose().clone()),
            destination: Some(destination(connection)),
        })
        .map_err(|e| EngineError::internal(format!("Serialization error: {}", e)))?;

        self.set_secret(&connection.id, &creds_json)
    }

    fn set_secret(&self, connection_id: &str, creds_json: &str) -> EngineResult<()> {
        self.provider
            .set_password(
                &self.service_name,
                &Self::credentials_key(connection_id),
                creds_json,
            )
            .map_err(|e| EngineError::internal(format!("Failed to save credentials: {}", e)))
    }

    /// Gets credentials for a connection from the keyring. Refused when the
    /// connection file now points elsewhere than where they were meant for.
    pub fn get_credentials(&self, connection_id: &str) -> EngineResult<StoredCredentials> {
        let creds_json = self
            .provider
            .get_password(&self.service_name, &Self::credentials_key(connection_id))?;

        let mut creds: CredsJson = serde_json::from_str(&creds_json)
            .map_err(|e| EngineError::internal(format!("Deserialization error: {}", e)))?;
        if let Ok(connection) = self.get_connection(connection_id) {
            let current = destination(&connection);
            match &creds.destination {
                Some(saved) if *saved != current => {
                    return Err(EngineError::validation(DESTINATION_CHANGED));
                }
                Some(_) => {}
                None => {
                    creds.destination = Some(current);
                    if let Ok(json) = serde_json::to_string(&creds) {
                        let _ = self.set_secret(connection_id, &json);
                    }
                }
            }
        }

        Ok(StoredCredentials {
            db_password: Sensitive::new(creds.db_password),
            ssh_password: creds.ssh_password.map(Sensitive::new),
            ssh_key_passphrase: creds.ssh_key_passphrase.map(Sensitive::new),
            proxy_password: creds.proxy_password.map(Sensitive::new),
        })
    }

    /// Deletes a connection (file + keyring entry).
    pub fn delete_connection(&self, connection_id: &str) -> EngineResult<()> {
        let path = self.connection_file(connection_id)?;
        if path.exists() {
            self.register_write(&path);
            fs::remove_file(&path).map_err(|e| {
                EngineError::internal(format!("Failed to delete connection file: {}", e))
            })?;
        }

        let _ = self
            .provider
            .delete_password(&self.service_name, &Self::credentials_key(connection_id));

        Ok(())
    }

    /// Duplicates a connection under a new ID.
    pub fn duplicate_connection(&self, source_id: &str) -> EngineResult<SavedConnection> {
        let mut source = self.get_connection(source_id)?;
        let creds = self.get_credentials(source_id)?;

        let existing_names: HashSet<String> = self
            .list_connections()?
            .into_iter()
            .map(|c| c.name)
            .collect();

        let new_id = format!("conn_{}", Uuid::new_v4().simple());
        let new_name = make_copy_name(&source.name, &existing_names);

        source.id = new_id;
        source.name = new_name;

        self.save_connection(&source, &creds)?;
        Ok(source)
    }
}

fn make_copy_name(base_name: &str, existing_names: &HashSet<String>) -> String {
    let candidate = format!("{} (copy)", base_name);
    if !existing_names.contains(&candidate) {
        return candidate;
    }
    let mut index = 2;
    loop {
        let candidate = format!("{} (copy {})", base_name, index);
        if !existing_names.contains(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::backend::MockProvider;
    use crate::vault::credentials::{Environment, SavedConnection, StoredCredentials};
    use tempfile::TempDir;

    fn make_connection(id: &str, name: &str) -> SavedConnection {
        SavedConnection {
            options: Default::default(),
            id: id.to_string(),
            name: name.to_string(),
            driver: "postgres".to_string(),
            environment: Environment::Development,
            read_only: false,
            expose_to_agents: false,
            allow_cli_migrations: false,
            host: "localhost".to_string(),
            port: 5432,
            username: "user".to_string(),
            database: Some("db".to_string()),
            ssl: false,
            ssl_mode: None,
            pool_max_connections: None,
            pool_min_connections: None,
            pool_acquire_timeout_secs: None,
            ssh_tunnel: None,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
            masking: Default::default(),
            project_id: "ws_test".to_string(),
        }
    }

    fn make_creds() -> StoredCredentials {
        StoredCredentials {
            db_password: Sensitive::new("secret".to_string()),
            ssh_password: None,
            ssh_key_passphrase: None,
            proxy_password: None,
        }
    }

    #[test]
    fn failed_connection_publication_preserves_metadata_and_credentials_and_retries() {
        use crate::paths::{WriteFailure, fail_next_write};
        let dir = TempDir::new().unwrap();
        let store = WorkspaceConnectionStore::new(
            dir.path().to_owned(),
            "test".into(),
            Box::new(MockProvider::new()),
        );
        for failure in [
            WriteFailure::PartialWrite,
            WriteFailure::Sync,
            WriteFailure::Publish,
        ] {
            let mut connection = make_connection("one", "Previous");
            store.save_connection(&connection, &make_creds()).unwrap();
            let path = store.connection_file("one").unwrap();
            let previous = fs::read(&path).unwrap();
            connection.name = "Replacement".into();
            let mut credentials = make_creds();
            credentials.db_password = Sensitive::new("replacement".into());
            fail_next_write(failure);
            assert!(store.save_connection(&connection, &credentials).is_err());
            assert_eq!(fs::read(&path).unwrap(), previous);
            assert_eq!(
                store.get_credentials("one").unwrap().db_password.expose(),
                "secret"
            );
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            store.save_connection(&connection, &credentials).unwrap();
            assert_eq!(store.get_connection("one").unwrap().name, "Replacement");
            assert_eq!(
                store.get_credentials("one").unwrap().db_password.expose(),
                "replacement"
            );
        }
    }

    #[test]
    fn save_list_delete_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let store = WorkspaceConnectionStore::new(
            tmp.path().join("connections"),
            "qoredb_test".to_string(),
            Box::new(MockProvider::new()),
        );

        let conn = make_connection("conn_1", "Test DB");
        let creds = make_creds();

        store.save_connection(&conn, &creds).unwrap();

        let list = store.list_connections().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Test DB");

        let loaded = store.get_connection("conn_1").unwrap();
        assert_eq!(loaded.host, "localhost");

        let loaded_creds = store.get_credentials("conn_1").unwrap();
        assert_eq!(loaded_creds.db_password.expose(), "secret");

        store.delete_connection("conn_1").unwrap();
        let list = store.list_connections().unwrap();
        assert!(list.is_empty());
    }

    #[test]
    fn a_password_is_only_given_for_the_server_it_was_saved_for() {
        let tmp = TempDir::new().unwrap();
        let store = WorkspaceConnectionStore::new(
            tmp.path().to_owned(),
            "qoredb_test".to_string(),
            Box::new(MockProvider::new()),
        );
        let conn = make_connection("conn_1", "Shared");
        store.save_connection(&conn, &make_creds()).unwrap();
        let path = store.connection_file("conn_1").unwrap();
        let pull = |change: fn(&mut SavedConnection)| {
            let mut pulled = conn.clone();
            change(&mut pulled);
            fs::write(&path, serde_json::to_string(&pulled).unwrap()).unwrap();
        };

        pull(|c| {
            c.name = "Renamed".to_string();
            c.pool_max_connections = Some(3);
        });
        assert!(store.get_credentials("conn_1").is_ok());

        let changes: [fn(&mut SavedConnection); 4] = [
            |c| c.host = "elsewhere".to_string(),
            |c| c.port = 1,
            |c| c.ssl_mode = Some("disable".to_string()),
            |c| {
                c.options
                    .insert("hostaddr".to_string(), "10.0.0.1".to_string());
            },
        ];
        for change in changes {
            pull(change);
            let error = store.get_credentials("conn_1").unwrap_err();
            assert!(destination_changed(&error));
            assert!(store.duplicate_connection("conn_1").is_err());
        }

        let changed = store.get_connection("conn_1").unwrap();
        store.save_connection(&changed, &make_creds()).unwrap();
        assert!(store.get_credentials("conn_1").is_ok());
    }

    #[test]
    fn a_password_saved_by_an_older_version_is_tied_when_first_read() {
        let tmp = TempDir::new().unwrap();
        let store = WorkspaceConnectionStore::new(
            tmp.path().to_owned(),
            "qoredb_test".to_string(),
            Box::new(MockProvider::new()),
        );
        let mut conn = make_connection("conn_1", "Shared");
        store.save_connection(&conn, &make_creds()).unwrap();
        store
            .set_secret("conn_1", r#"{"db_password":"old"}"#)
            .unwrap();
        assert_eq!(
            store
                .get_credentials("conn_1")
                .unwrap()
                .db_password
                .expose(),
            "old"
        );
        conn.host = "elsewhere".to_string();
        let path = store.connection_file("conn_1").unwrap();
        fs::write(&path, serde_json::to_string(&conn).unwrap()).unwrap();
        assert!(store.get_credentials("conn_1").is_err());
    }

    #[test]
    fn duplicate_connection() {
        let tmp = TempDir::new().unwrap();
        let store = WorkspaceConnectionStore::new(
            tmp.path().join("connections"),
            "qoredb_test".to_string(),
            Box::new(MockProvider::new()),
        );

        let conn = make_connection("conn_orig", "My DB");
        store.save_connection(&conn, &make_creds()).unwrap();

        let dup = store.duplicate_connection("conn_orig").unwrap();
        assert_eq!(dup.name, "My DB (copy)");
        assert_ne!(dup.id, "conn_orig");

        let list = store.list_connections().unwrap();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn rejects_path_traversal_in_connection_id() {
        assert!(WorkspaceConnectionStore::validate_connection_id("../etc/passwd").is_err());
        assert!(WorkspaceConnectionStore::validate_connection_id("foo/bar").is_err());
        assert!(WorkspaceConnectionStore::validate_connection_id("foo\\bar").is_err());
        assert!(WorkspaceConnectionStore::validate_connection_id("foo\0bar").is_err());
        assert!(WorkspaceConnectionStore::validate_connection_id("").is_err());
        assert!(WorkspaceConnectionStore::validate_connection_id("hello world").is_err());
        assert!(WorkspaceConnectionStore::validate_connection_id("conn_abc123").is_ok());
        assert!(WorkspaceConnectionStore::validate_connection_id("conn-abc-123").is_ok());
    }
}
