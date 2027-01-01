// SPDX-License-Identifier: Apache-2.0

//! Commands for managing saved connections and vault lock.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use crate::SharedState;
use crate::commands::workspace::SharedWorkspaceManager;
use crate::engine::types::MssqlAuthMode;
use crate::observability::Sensitive;
use crate::vault::backend::KeyringProvider;
use crate::vault::credentials::{
    Environment, ProxyInfo, SavedConnection, SshTunnelInfo, StoredCredentials,
};
use crate::vault::storage::VaultStorage;
use crate::workspace::connection_store::{WorkspaceConnectionStore, destination_changed};
use crate::workspace::types::WorkspaceSource;
use qore_core::masking::ConnectionMasking;

async fn has_pro_license(state: &State<'_, SharedState>) -> bool {
    let tier = state.lock().await.license_manager.effective_status().tier;
    tier.includes(crate::license::status::LicenseTier::Pro)
}

/// Adding or tightening masking needs Pro; removing it never does, so a lapsed
/// licence cannot leave a user with masks they are no longer allowed to edit.
fn masking_change_allowed(
    pro: bool,
    previous: &ConnectionMasking,
    next: &ConnectionMasking,
) -> Result<(), String> {
    if pro || next.is_subset_of(previous) {
        Ok(())
    } else {
        Err("Column masking requires a QoreDB Pro license".to_string())
    }
}

async fn refresh_session_masking(
    state: &State<'_, SharedState>,
    workspace_id: &str,
    connection_id: &str,
    masking: &ConnectionMasking,
) {
    let session_manager = std::sync::Arc::clone(&state.lock().await.session_manager);
    session_manager
        .update_connection_masking(workspace_id, connection_id, masking)
        .await;
}

/// Resolve storage and identity together for one requested workspace.
/// A switch after resolution cannot redirect the returned store.
pub(crate) async fn get_workspace_context(
    ws_manager: &SharedWorkspaceManager,
    requested_project_id: &str,
) -> Result<(String, Option<WorkspaceConnectionStore>), String> {
    let mgr = ws_manager.lock().await;
    require_workspace(workspace_context(&mgr), requested_project_id)
}

fn workspace_context(
    mgr: &crate::workspace::WorkspaceManager,
) -> (String, Option<WorkspaceConnectionStore>) {
    let project_id = mgr.project_id();
    let ws = mgr.active();
    let store = (ws.source != WorkspaceSource::Default).then(|| {
        WorkspaceConnectionStore::new(
            ws.path.join("connections"),
            qore_service::workspace::keyring_service(&project_id),
            Box::new(KeyringProvider::new()),
        )
    });
    (project_id, store)
}

fn require_workspace(
    context: (String, Option<WorkspaceConnectionStore>),
    requested_project_id: &str,
) -> Result<(String, Option<WorkspaceConnectionStore>), String> {
    if context.0 != requested_project_id {
        return Err("Workspace changed; retry the operation in the current workspace".into());
    }
    Ok(context)
}

#[derive(Debug, Serialize)]
pub struct VaultResponse {
    pub success: bool,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DuplicateConnectionResponse {
    pub success: bool,
    pub connection: Option<SavedConnection>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct VaultStatusResponse {
    pub is_locked: bool,
    pub has_master_password: bool,
}

#[derive(Debug, Deserialize)]
pub struct SaveConnectionInput {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub environment: Environment,
    pub read_only: bool,
    /// `None` keeps the stored value, for callers that do not carry the flag.
    #[serde(default)]
    pub expose_to_agents: Option<bool>,
    /// `None` keeps the stored value, for callers that do not carry the flag.
    #[serde(default)]
    pub allow_cli_migrations: Option<bool>,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub database: Option<String>,
    pub ssl: bool,
    #[serde(default)]
    pub ssl_mode: Option<String>,
    pub pool_max_connections: Option<u32>,
    pub pool_min_connections: Option<u32>,
    pub pool_acquire_timeout_secs: Option<u32>,
    pub project_id: String,
    pub ssh_tunnel: Option<SshTunnelInput>,
    pub proxy: Option<ProxyInput>,
    #[serde(default)]
    pub mssql_auth: Option<MssqlAuthMode>,
    #[serde(default)]
    pub clickhouse_cluster: Option<String>,
    #[serde(default)]
    pub search_auth_mode: Option<String>,
    #[serde(default)]
    pub ssl_ca_cert: Option<String>,
    #[serde(default)]
    pub ssl_client_cert: Option<String>,
    #[serde(default)]
    pub ssl_client_key: Option<String>,
    #[serde(default)]
    pub options: std::collections::HashMap<String, String>,
    /// `None` keeps the stored rules.
    #[serde(default)]
    pub masking: Option<ConnectionMasking>,
}

#[derive(Debug, Deserialize)]
pub struct SshTunnelInput {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_type: String,
    pub password: Option<String>,
    pub key_path: Option<String>,
    pub key_passphrase: Option<String>,

    pub host_key_policy: String,

    pub proxy_jump: Option<String>,

    pub connect_timeout_secs: u32,
    pub keepalive_interval_secs: u32,
    pub keepalive_count_max: u32,
}

#[derive(Debug, Deserialize)]
pub struct ProxyInput {
    pub proxy_type: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub connect_timeout_secs: u32,
}

#[tauri::command]
pub async fn get_vault_status(
    state: State<'_, SharedState>,
) -> Result<VaultStatusResponse, String> {
    let state = state.lock().await;

    let has_master_password = state
        .vault_lock
        .has_master_password()
        .map_err(|e| e.sanitized_message())?;

    Ok(VaultStatusResponse {
        is_locked: state.vault_lock.is_locked(),
        has_master_password,
    })
}

#[tauri::command]
pub async fn setup_master_password(
    state: State<'_, SharedState>,
    password: String,
) -> Result<VaultResponse, String> {
    let mut state = state.lock().await;

    match state.vault_lock.setup_master_password(&password) {
        Ok(()) => Ok(VaultResponse {
            success: true,
            error: None,
        }),
        Err(e) => Ok(VaultResponse {
            success: false,
            error: Some(e.sanitized_message()),
        }),
    }
}

#[tauri::command]
pub async fn unlock_vault(
    state: State<'_, SharedState>,
    password: String,
) -> Result<VaultResponse, String> {
    wait_for_backoff(&state).await;
    let mut state = state.lock().await;

    match state.vault_lock.unlock(&password).await {
        Ok(true) => Ok(VaultResponse {
            success: true,
            error: None,
        }),
        Ok(false) => Ok(VaultResponse {
            success: false,
            error: Some("Invalid password".to_string()),
        }),
        Err(e) => Ok(VaultResponse {
            success: false,
            error: Some(e.sanitized_message()),
        }),
    }
}

/// The delay after a wrong password must not freeze the queries that run
/// meanwhile, so it is waited for without holding the application state.
async fn wait_for_backoff(state: &SharedState) {
    let delay = state.lock().await.vault_lock.current_backoff();
    if let Some(delay) = delay {
        tokio::time::sleep(delay).await;
    }
}

#[tauri::command]
pub async fn change_master_password(
    state: State<'_, SharedState>,
    current: String,
    password: String,
) -> Result<VaultResponse, String> {
    wait_for_backoff(&state).await;
    let mut state = state.lock().await;
    let result = state
        .vault_lock
        .change_master_password(&current, &password)
        .await;
    Ok(VaultResponse {
        success: result.is_ok(),
        error: result.err().map(|e| e.sanitized_message()),
    })
}

#[tauri::command]
pub async fn remove_master_password(
    state: State<'_, SharedState>,
    password: String,
) -> Result<VaultResponse, String> {
    wait_for_backoff(&state).await;
    let mut state = state.lock().await;
    let result = state.vault_lock.remove_master_password(&password).await;
    Ok(VaultResponse {
        success: result.is_ok(),
        error: result.err().map(|e| e.sanitized_message()),
    })
}

#[tauri::command]
pub async fn lock_vault(
    app: AppHandle,
    state: State<'_, SharedState>,
) -> Result<VaultResponse, String> {
    state.lock().await.vault_lock.lock();

    #[cfg(feature = "pro")]
    if let Some(api_state) = app.try_state::<crate::commands::instant_api::SharedInstantApi>() {
        crate::commands::instant_api::stop_if_running(api_state.inner()).await?;
    }
    #[cfg(not(feature = "pro"))]
    let _ = app;

    Ok(VaultResponse {
        success: true,
        error: None,
    })
}

/// Secrets carried by a save request. A `None` secondary secret means
/// "unchanged": the edit form never repopulates them.
struct IncomingSecrets {
    db_password: String,
    ssh: Option<(Option<String>, Option<String>)>,
    proxy: Option<Option<String>>,
}

impl IncomingSecrets {
    fn merge_with(&self, previous: Option<&StoredCredentials>) -> StoredCredentials {
        fn keep(
            sent: Option<&String>,
            stored: Option<&Sensitive<String>>,
        ) -> Option<Sensitive<String>> {
            match sent {
                Some(value) => Some(Sensitive::new(value.clone())),
                None => stored.cloned(),
            }
        }

        let (ssh_password, ssh_key_passphrase) = match &self.ssh {
            Some((password, passphrase)) => (
                keep(
                    password.as_ref(),
                    previous.and_then(|p| p.ssh_password.as_ref()),
                ),
                keep(
                    passphrase.as_ref(),
                    previous.and_then(|p| p.ssh_key_passphrase.as_ref()),
                ),
            ),
            None => (None, None),
        };

        StoredCredentials {
            db_password: Sensitive::new(self.db_password.clone()),
            ssh_password,
            ssh_key_passphrase,
            proxy_password: match &self.proxy {
                Some(password) => keep(
                    password.as_ref(),
                    previous.and_then(|p| p.proxy_password.as_ref()),
                ),
                None => None,
            },
        }
    }
}

#[tauri::command]
pub async fn save_connection(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    input: SaveConnectionInput,
) -> Result<VaultResponse, String> {
    let app_state = state.lock().await;

    if app_state.vault_lock.is_locked() {
        return Ok(VaultResponse {
            success: false,
            error: Some("Vault is locked".to_string()),
        });
    }
    drop(app_state);

    let input_project_id = input.project_id.clone();
    let ssh_tunnel = input.ssh_tunnel.as_ref().map(|ssh| SshTunnelInfo {
        host: ssh.host.clone(),
        port: ssh.port,
        username: ssh.username.clone(),
        auth_type: ssh.auth_type.clone(),
        key_path: ssh.key_path.clone(),
        host_key_policy: ssh.host_key_policy.clone(),
        proxy_jump: ssh.proxy_jump.clone(),
        connect_timeout_secs: ssh.connect_timeout_secs,
        keepalive_interval_secs: ssh.keepalive_interval_secs,
        keepalive_count_max: ssh.keepalive_count_max,
    });

    let proxy = input.proxy.as_ref().map(|p| ProxyInfo {
        proxy_type: p.proxy_type.clone(),
        host: p.host.clone(),
        port: p.port,
        username: p.username.clone(),
        connect_timeout_secs: p.connect_timeout_secs,
    });

    let incoming = IncomingSecrets {
        db_password: input.password.clone(),
        ssh: input
            .ssh_tunnel
            .as_ref()
            .map(|s| (s.password.clone(), s.key_passphrase.clone())),
        proxy: input.proxy.as_ref().map(|p| p.password.clone()),
    };

    let keep_exposure = input.expose_to_agents.is_none();
    let keep_cli_migrations = input.allow_cli_migrations.is_none();
    let requested_masking = input.masking.clone();
    let pro = has_pro_license(&state).await;
    let mut connection = SavedConnection {
        options: input.options.clone(),
        id: input.id.clone(),
        name: input.name,
        driver: input.driver,
        environment: input.environment,
        read_only: input.read_only,
        expose_to_agents: input.expose_to_agents.unwrap_or(false),
        allow_cli_migrations: input.allow_cli_migrations.unwrap_or(false),
        host: input.host,
        port: input.port,
        username: input.username,
        database: input.database,
        ssl: input.ssl,
        ssl_mode: input.ssl_mode,
        pool_max_connections: input.pool_max_connections,
        pool_min_connections: input.pool_min_connections,
        pool_acquire_timeout_secs: input.pool_acquire_timeout_secs,
        ssh_tunnel,
        proxy,
        mssql_auth: input.mssql_auth,
        clickhouse_cluster: input.clickhouse_cluster,
        search_auth_mode: input.search_auth_mode,
        ssl_ca_cert: input.ssl_ca_cert,
        ssl_client_cert: input.ssl_client_cert,
        ssl_client_key: input.ssl_client_key,
        masking: ConnectionMasking::default(),
        project_id: input.project_id,
    };

    let (workspace_id, workspace_store) =
        get_workspace_context(&ws_manager, &input_project_id).await?;
    let result = match workspace_store {
        Some(ws_store) => {
            let stored = ws_store.get_connection(&connection.id).ok();
            if keep_exposure {
                connection.expose_to_agents = stored.as_ref().is_some_and(|c| c.expose_to_agents);
            }
            if keep_cli_migrations {
                connection.allow_cli_migrations =
                    stored.as_ref().is_some_and(|c| c.allow_cli_migrations);
            }
            let previous_masking = stored.map(|c| c.masking).unwrap_or_default();
            connection.masking = requested_masking.unwrap_or_else(|| previous_masking.clone());
            if let Err(error) = masking_change_allowed(pro, &previous_masking, &connection.masking)
            {
                return Ok(VaultResponse {
                    success: false,
                    error: Some(error),
                });
            }
            let previous = ws_store.get_credentials(&connection.id).ok();
            let credentials = incoming.merge_with(previous.as_ref());
            ws_store.save_connection(&connection, &credentials)
        }
        None => {
            let storage_dir = app
                .path()
                .app_config_dir()
                .map_err(|e: tauri::Error| e.to_string())?;
            let storage = VaultStorage::new(
                &input_project_id,
                storage_dir,
                Box::new(KeyringProvider::new()),
            );
            let stored = storage.get_connection(&connection.id).ok();
            if keep_exposure {
                connection.expose_to_agents = stored.as_ref().is_some_and(|c| c.expose_to_agents);
            }
            if keep_cli_migrations {
                connection.allow_cli_migrations =
                    stored.as_ref().is_some_and(|c| c.allow_cli_migrations);
            }
            let previous_masking = stored.map(|c| c.masking).unwrap_or_default();
            connection.masking = requested_masking.unwrap_or_else(|| previous_masking.clone());
            if let Err(error) = masking_change_allowed(pro, &previous_masking, &connection.masking)
            {
                return Ok(VaultResponse {
                    success: false,
                    error: Some(error),
                });
            }
            let previous = storage.get_credentials(&connection.id).ok();
            let credentials = incoming.merge_with(previous.as_ref());
            storage.save_connection(&connection, &credentials)
        }
    };

    match result {
        Ok(()) => {
            refresh_session_masking(&state, &workspace_id, &connection.id, &connection.masking)
                .await;
            let session_manager = std::sync::Arc::clone(&state.lock().await.session_manager);
            session_manager
                .update_connection_policy(
                    &workspace_id,
                    &connection.id,
                    connection.environment.as_str(),
                    connection.read_only,
                )
                .await;
            Ok(VaultResponse {
                success: true,
                error: None,
            })
        }
        Err(e) => Ok(VaultResponse {
            success: false,
            error: Some(e.sanitized_message()),
        }),
    }
}

/// Flips the agent exposure flag without touching credentials.
#[tauri::command]
pub async fn set_connection_exposed(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
    exposed: bool,
) -> Result<VaultResponse, String> {
    update_stored_connection(
        app,
        state,
        ws_manager,
        project_id,
        connection_id,
        |connection| connection.expose_to_agents = exposed,
    )
    .await
}

/// Lets `qore migrate apply` write through a connection, or withdraws it.
#[tauri::command]
pub async fn set_connection_cli_migrations(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
    allowed: bool,
) -> Result<VaultResponse, String> {
    update_stored_connection(
        app,
        state,
        ws_manager,
        project_id,
        connection_id,
        |connection| connection.allow_cli_migrations = allowed,
    )
    .await
}

async fn update_stored_connection(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
    update: impl FnOnce(&mut SavedConnection),
) -> Result<VaultResponse, String> {
    if state.lock().await.vault_lock.is_locked() {
        return Ok(VaultResponse {
            success: false,
            error: Some("Vault is locked".to_string()),
        });
    }

    let (_, workspace_store) = get_workspace_context(&ws_manager, &project_id).await?;
    let result = match workspace_store {
        Some(ws_store) => ws_store
            .get_connection(&connection_id)
            .and_then(|mut connection| {
                let credentials = ws_store.get_credentials(&connection_id)?;
                update(&mut connection);
                ws_store.save_connection(&connection, &credentials)
            }),
        None => {
            let storage_dir = app
                .path()
                .app_config_dir()
                .map_err(|e: tauri::Error| e.to_string())?;
            let storage =
                VaultStorage::new(&project_id, storage_dir, Box::new(KeyringProvider::new()));
            storage
                .get_connection(&connection_id)
                .and_then(|mut connection| {
                    let credentials = storage.get_credentials(&connection_id)?;
                    update(&mut connection);
                    storage.save_connection(&connection, &credentials)
                })
        }
    };

    Ok(match result {
        Ok(()) => VaultResponse {
            success: true,
            error: None,
        },
        Err(e) => VaultResponse {
            success: false,
            error: Some(e.sanitized_message()),
        },
    })
}

/// Replaces a connection's masking rules and applies them to its open sessions.
#[tauri::command]
pub async fn set_connection_masking(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
    masking: ConnectionMasking,
) -> Result<VaultResponse, String> {
    if state.lock().await.vault_lock.is_locked() {
        return Ok(VaultResponse {
            success: false,
            error: Some("Vault is locked".to_string()),
        });
    }
    let pro = has_pro_license(&state).await;

    let update = |mut connection: SavedConnection| -> Result<SavedConnection, String> {
        masking_change_allowed(pro, &connection.masking, &masking)?;
        connection.masking = masking.clone();
        Ok(connection)
    };

    let (workspace_id, workspace_store) = get_workspace_context(&ws_manager, &project_id).await?;
    let result = match workspace_store {
        Some(ws_store) => ws_store
            .get_connection(&connection_id)
            .map_err(|e| e.sanitized_message())
            .and_then(update)
            .and_then(|connection| {
                let credentials = ws_store
                    .get_credentials(&connection_id)
                    .map_err(|e| e.sanitized_message())?;
                ws_store
                    .save_connection(&connection, &credentials)
                    .map_err(|e| e.sanitized_message())
            }),
        None => {
            let storage_dir = app
                .path()
                .app_config_dir()
                .map_err(|e: tauri::Error| e.to_string())?;
            let storage =
                VaultStorage::new(&project_id, storage_dir, Box::new(KeyringProvider::new()));
            storage
                .get_connection(&connection_id)
                .map_err(|e| e.sanitized_message())
                .and_then(update)
                .and_then(|connection| {
                    let credentials = storage
                        .get_credentials(&connection_id)
                        .map_err(|e| e.sanitized_message())?;
                    storage
                        .save_connection(&connection, &credentials)
                        .map_err(|e| e.sanitized_message())
                })
        }
    };

    Ok(match result {
        Ok(()) => {
            refresh_session_masking(&state, &workspace_id, &connection_id, &masking).await;
            VaultResponse {
                success: true,
                error: None,
            }
        }
        Err(error) => VaultResponse {
            success: false,
            error: Some(error),
        },
    })
}

/// Lists all saved connections (metadata only, no passwords)
#[tauri::command]
pub async fn list_saved_connections(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
) -> Result<Vec<SavedConnection>, String> {
    let state = state.lock().await;

    if state.vault_lock.is_locked() {
        return Err("Vault is locked".to_string());
    }
    drop(state);

    let (_, workspace_store) = get_workspace_context(&ws_manager, &project_id).await?;
    if let Some(ws_store) = workspace_store {
        return ws_store
            .list_connections()
            .map_err(|e| e.sanitized_message());
    }

    let storage_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let storage = VaultStorage::new(&project_id, storage_dir, Box::new(KeyringProvider::new()));

    storage
        .list_connections_full()
        .map_err(|e| e.sanitized_message())
}

#[tauri::command]
pub async fn delete_saved_connection(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
) -> Result<VaultResponse, String> {
    let app_state = state.lock().await;

    if app_state.vault_lock.is_locked() {
        return Ok(VaultResponse {
            success: false,
            error: Some("Vault is locked".to_string()),
        });
    }
    drop(app_state);

    let (_, workspace_store) = get_workspace_context(&ws_manager, &project_id).await?;
    let result = match workspace_store {
        Some(ws_store) => ws_store.delete_connection(&connection_id),
        None => {
            let storage_dir = app
                .path()
                .app_config_dir()
                .map_err(|e: tauri::Error| e.to_string())?;
            let storage =
                VaultStorage::new(&project_id, storage_dir, Box::new(KeyringProvider::new()));
            storage.delete_connection(&connection_id)
        }
    };

    match result {
        Ok(()) => Ok(VaultResponse {
            success: true,
            error: None,
        }),
        Err(e) => Ok(VaultResponse {
            success: false,
            error: Some(e.sanitized_message()),
        }),
    }
}

/// Duplicates a saved connection (metadata + secrets) entirely within the vault.
#[tauri::command]
pub async fn duplicate_saved_connection(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
) -> Result<DuplicateConnectionResponse, String> {
    let app_state = state.lock().await;

    if app_state.vault_lock.is_locked() {
        return Ok(DuplicateConnectionResponse {
            success: false,
            connection: None,
            error: Some("Vault is locked".to_string()),
        });
    }
    drop(app_state);

    let (_, workspace_store) = get_workspace_context(&ws_manager, &project_id).await?;
    let result = match workspace_store {
        Some(ws_store) => ws_store.duplicate_connection(&connection_id),
        None => {
            let storage_dir = app
                .path()
                .app_config_dir()
                .map_err(|e: tauri::Error| e.to_string())?;
            let storage =
                VaultStorage::new(&project_id, storage_dir, Box::new(KeyringProvider::new()));
            storage.duplicate_connection(&connection_id)
        }
    };

    match result {
        Ok(connection) => Ok(DuplicateConnectionResponse {
            success: true,
            connection: Some(connection),
            error: None,
        }),
        Err(e) => Ok(DuplicateConnectionResponse {
            success: false,
            connection: None,
            error: Some(e.sanitized_message()),
        }),
    }
}

#[derive(Debug, Serialize)]
pub struct CredentialsResponse {
    pub success: bool,
    pub password: Option<String>,
    pub error: Option<String>,
    /// The master password has to be entered again before this read.
    pub reauthentication_required: bool,
}

#[tauri::command]
pub async fn get_connection_credentials(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
) -> Result<CredentialsResponse, String> {
    let app_state = state.lock().await;

    if app_state.vault_lock.is_locked() {
        return Ok(CredentialsResponse {
            success: false,
            password: None,
            error: Some("Vault is locked".to_string()),
            reauthentication_required: false,
        });
    }
    // Sensitive read: require the user to have unlocked the vault recently
    // (cf. audit B6-H3). Without this, a vault unlocked at app start stays
    // open for the entire session and any IPC caller can read passwords.
    if !app_state.vault_lock.is_fresh_authentication() {
        return Ok(CredentialsResponse {
            success: false,
            password: None,
            error: Some(
                "Vault session expired — re-unlock the vault to access credentials".to_string(),
            ),
            reauthentication_required: true,
        });
    }
    tracing::info!(
        connection_id = %connection_id,
        "vault credential read"
    );
    drop(app_state);

    let (_, workspace_store) = get_workspace_context(&ws_manager, &project_id).await?;
    let result = match workspace_store {
        Some(ws_store) => ws_store.get_credentials(&connection_id),
        None => {
            let storage_dir = app
                .path()
                .app_config_dir()
                .map_err(|e: tauri::Error| e.to_string())?;
            let storage =
                VaultStorage::new(&project_id, storage_dir, Box::new(KeyringProvider::new()));
            storage.get_credentials(&connection_id)
        }
    };

    match result {
        Ok(creds) => Ok(CredentialsResponse {
            success: true,
            password: Some(creds.db_password.expose().clone()),
            error: None,
            reauthentication_required: false,
        }),
        // The form still has to open, for the password to be entered again.
        Err(e) if destination_changed(&e) => Ok(CredentialsResponse {
            success: true,
            password: Some(String::new()),
            error: Some(e.sanitized_message()),
            reauthentication_required: false,
        }),
        Err(e) => Ok(CredentialsResponse {
            success: false,
            password: None,
            error: Some(e.sanitized_message()),
            reauthentication_required: false,
        }),
    }
}

#[cfg(test)]
mod workspace_context_tests {
    use super::*;

    #[tokio::test]
    async fn requested_workspace_resolution_rejects_stale_operations() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut manager = crate::workspace::WorkspaceManager::new(dir.path().join("config"));
        let a = manager
            .create_workspace(&dir.path().join("a"), "A")
            .unwrap();
        let origin_a = manager.project_id();
        let b = manager
            .create_workspace(&dir.path().join("b"), "B")
            .unwrap();
        let origin_b = manager.project_id();
        for workspace in [&a, &b] {
            std::fs::write(
                workspace.path.join("connections/same-id.json"),
                b"synthetic sentinel",
            )
            .unwrap();
        }
        let shared = std::sync::Arc::new(tokio::sync::Mutex::new(manager));
        assert!(get_workspace_context(&shared, &origin_a).await.is_err());
        assert!(get_workspace_context(&shared, "default").await.is_err());
        assert!(get_workspace_context(&shared, &origin_b).await.is_ok());
        shared.lock().await.switch_to_default();
        assert!(get_workspace_context(&shared, &origin_b).await.is_err());
        assert!(
            get_workspace_context(&shared, "default")
                .await
                .unwrap()
                .1
                .is_none()
        );
        for workspace in [&a, &b] {
            assert_eq!(
                std::fs::read(workspace.path.join("connections/same-id.json")).unwrap(),
                b"synthetic sentinel"
            );
        }
    }

    #[tokio::test]
    async fn queued_workspace_resolution_checks_the_project_after_acquiring_the_lock() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut manager = crate::workspace::WorkspaceManager::new(dir.path().join("config"));
        manager
            .create_workspace(&dir.path().join("a"), "A")
            .unwrap();
        let origin_a = manager.project_id();
        let shared = std::sync::Arc::new(tokio::sync::Mutex::new(manager));
        let mut guard = shared.lock().await;
        let pending = get_workspace_context(&shared, &origin_a);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("resolution must wait for the workspace lock"),
            _ = tokio::task::yield_now() => {}
        }
        guard.create_workspace(&dir.path().join("b"), "B").unwrap();
        drop(guard);
        assert!(pending.await.is_err());
    }

    #[test]
    fn requested_connection_project_must_match_the_resolved_workspace() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut manager = crate::workspace::WorkspaceManager::new(dir.path().join("config"));
        assert!(require_workspace(workspace_context(&manager), "default").is_ok());
        assert!(require_workspace(workspace_context(&manager), "stale").is_err());
        let a = manager
            .create_workspace(&dir.path().join("a"), "A")
            .unwrap();
        let origin_a = manager.project_id();
        let resolved_a = require_workspace(workspace_context(&manager), &origin_a).unwrap();
        manager
            .create_workspace(&dir.path().join("b"), "B")
            .unwrap();
        assert!(require_workspace(workspace_context(&manager), &origin_a).is_err());
        assert!(require_workspace(workspace_context(&manager), "default").is_err());
        assert!(require_workspace(workspace_context(&manager), &manager.project_id()).is_ok());
        // A store resolved before the switch still reads A, never the active B.
        let connection = serde_json::json!({
            "id": "fixture", "name": "A", "driver": "sqlite", "environment": "development",
            "read_only": true, "host": "fixture.db", "port": 0, "username": "", "ssl": false,
            "project_id": origin_a
        });
        std::fs::write(
            a.path.join("connections/fixture.json"),
            serde_json::to_vec(&connection).unwrap(),
        )
        .unwrap();
        assert_eq!(resolved_a.1.unwrap().list_connections().unwrap().len(), 1);
        let current_b =
            require_workspace(workspace_context(&manager), &manager.project_id()).unwrap();
        assert!(current_b.1.unwrap().list_connections().unwrap().is_empty());
        manager.switch_to_default();
        assert!(require_workspace(workspace_context(&manager), &origin_a).is_err());
    }

    #[test]
    fn connection_store_and_identity_stay_bound_after_workspace_switch() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut manager = crate::workspace::WorkspaceManager::new(dir.path().join("config"));
        let (default_id, default_store) = workspace_context(&manager);
        assert_eq!(default_id, "default");
        assert!(default_store.is_none());
        let write_connection = |workspace: &crate::workspace::types::WorkspaceInfo, name: &str| {
            let connection = serde_json::json!({
                "id": "copied-id", "name": name, "driver": "sqlite", "environment": "development",
                "read_only": false, "host": "fixture.db", "port": 0, "username": "", "ssl": false,
                "project_id": "default"
            });
            std::fs::write(
                workspace.path.join("connections/copied-id.json"),
                serde_json::to_vec(&connection).unwrap(),
            )
            .unwrap();
        };
        let a = manager
            .create_workspace(&dir.path().join("a"), "Workspace A")
            .unwrap();
        write_connection(&a, "Connection A");
        let (origin_a, store_a) = workspace_context(&manager);
        let b = manager
            .create_workspace(&dir.path().join("b"), "Workspace B")
            .unwrap();
        write_connection(&b, "Connection B");
        let (origin_b, store_b) = workspace_context(&manager);
        assert_ne!(origin_a, origin_b);
        assert_ne!(origin_a, "default");
        // Metadata may carry a copied/default project label; backend context owns the origin.
        assert_eq!(
            store_a.unwrap().get_connection("copied-id").unwrap().name,
            "Connection A"
        );
        assert_eq!(
            store_b.unwrap().get_connection("copied-id").unwrap().name,
            "Connection B"
        );
        manager.switch_to(&a.path, WorkspaceSource::Manual).unwrap();
        assert_eq!(workspace_context(&manager).0, origin_a);
    }
}
