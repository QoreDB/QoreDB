// SPDX-License-Identifier: Apache-2.0

//! Session Manager
//!
//! Centralized management of all active database sessions.
//! This is the SINGLE SOURCE OF TRUTH for all connection state.
//! Includes smart keep-alive with proactive health monitoring and
//! automatic SSH tunnel reconnection.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock};
use tokio::time::{Duration, timeout};
use tracing::instrument;

use crate::proxy::ProxyTunnel;
use crate::ssh_tunnel::SshTunnel;
use qore_core::DriverRegistry;
use qore_core::error::{EngineError, EngineResult};
use qore_core::masking::{ConnectionMasking, SessionMasking};
use qore_core::traits::DataEngine;
use qore_core::types::{ConnectionConfig, SessionId, SshHostKeyPolicy};

/// Rejects an insecure SSH host-key policy (`StrictHostKeyChecking=no`) when the
/// connection targets a production environment.
fn enforce_ssh_host_key_policy(config: &ConnectionConfig) -> EngineResult<()> {
    if let Some(ssh) = &config.ssh_tunnel {
        if config.environment.eq_ignore_ascii_case("production")
            && matches!(ssh.host_key_policy, SshHostKeyPolicy::InsecureNoCheck)
        {
            return Err(EngineError::SshError {
                message: "Insecure host key checking is not allowed for production connections. \
                          Use 'strict' or 'accept_new' instead."
                    .to_string(),
            });
        }
    }
    Ok(())
}

/// Rejects the proxy + SSH combination: `ssh -L` resolves the forwarding target
/// on the bastion, so chaining them lands on the bastion's own loopback.
fn enforce_supported_topology(config: &ConnectionConfig) -> EngineResult<()> {
    if config.proxy.is_some() && config.ssh_tunnel.is_some() {
        return Err(EngineError::ConnectionFailed {
            message: "Combining a network proxy with an SSH tunnel is not supported. \
                      Keep one of the two on this connection."
                .to_string(),
        });
    }
    Ok(())
}

/// The proxy or SSH forwarding of a connection, open for as long as it is held.
pub struct NetworkPath {
    tunnel: Option<SshTunnel>,
    proxy_tunnel: Option<ProxyTunnel>,
}

/// Opens the forwarding `config` asks for. The returned configuration targets
/// its local end, or `config` itself when the connection is direct.
pub async fn open_network_path(
    config: &ConnectionConfig,
) -> EngineResult<(ConnectionConfig, NetworkPath)> {
    enforce_ssh_host_key_policy(config)?;
    enforce_supported_topology(config)?;

    let mut effective_config = config.clone();

    let proxy_tunnel = match config.proxy {
        Some(ref proxy_config) => {
            let proxy_tunnel = ProxyTunnel::open(proxy_config, &config.host, config.port).await?;
            effective_config.host = "127.0.0.1".to_string();
            effective_config.port = proxy_tunnel.local_port();
            Some(proxy_tunnel)
        }
        None => None,
    };

    let tunnel = match config.ssh_tunnel {
        Some(ref ssh_config) => {
            let tunnel = SshTunnel::open(ssh_config, &config.host, config.port).await?;
            effective_config.host = "127.0.0.1".to_string();
            effective_config.port = tunnel.local_port();
            Some(tunnel)
        }
        None => None,
    };

    Ok((
        effective_config,
        NetworkPath {
            tunnel,
            proxy_tunnel,
        },
    ))
}

/// Disconnects a session the driver opened when the connect future is cancelled
/// before registration: nothing else can reach it afterwards.
struct ConnectCleanup {
    driver: Arc<dyn DataEngine>,
    session_id: Option<SessionId>,
}

impl ConnectCleanup {
    fn disarm(&mut self) {
        self.session_id = None;
    }
}

impl Drop for ConnectCleanup {
    fn drop(&mut self) {
        let Some(session_id) = self.session_id.take() else {
            return;
        };
        let driver = Arc::clone(&self.driver);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = driver.disconnect(session_id).await;
            });
        }
    }
}

/// A process that opens a DuckDB file twice loses its lock when either is
/// closed: whoever opens one waits for the others to be done with it.
#[derive(Default)]
struct FileGates(std::sync::Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>);

fn locked_file(config: &ConnectionConfig) -> Option<PathBuf> {
    if config.driver != "duckdb" || config.host == ":memory:" {
        return None;
    }
    let path = PathBuf::from(&config.host);
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

impl FileGates {
    async fn enter(&self, config: &ConnectionConfig) -> Option<OwnedMutexGuard<()>> {
        let path = locked_file(config)?;
        let gate = {
            let mut gates = self.0.lock().unwrap_or_else(|error| error.into_inner());
            gates.retain(|_, gate| Arc::strong_count(gate) > 1);
            Arc::clone(gates.entry(path).or_default())
        };
        Some(gate.lock_owned().await)
    }
}

/// A session on a database file for the time of an operation. No other one
/// opens on that file until it is closed.
pub struct FileSession {
    pub driver: Arc<dyn DataEngine>,
    pub session: SessionId,
    /// `None` when the session is one that was already open.
    cleanup: Option<ConnectCleanup>,
    _gate: Option<OwnedMutexGuard<()>>,
}

impl FileSession {
    pub async fn close(mut self) {
        if let Some(mut cleanup) = self.cleanup.take() {
            let _ = self.driver.disconnect(self.session).await;
            cleanup.disarm();
        }
    }
}

/// Connection health status for a single session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionHealth {
    Healthy,
    Unhealthy,
    Reconnecting,
}

/// Event payload emitted to the frontend when health changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionHealthEvent {
    pub session_id: String,
    pub health: ConnectionHealth,
}

/// Active session with its connection pool and optional tunnel
pub struct ActiveSession {
    pub driver_id: String,
    pub config: ConnectionConfig,
    pub display_name: String,
    /// Stable id of the saved connection that opened this session. Direct
    /// debug connections leave this unset.
    pub saved_connection_id: Option<String>,
    /// Workspace resolved by the backend that opened this session.
    pub workspace_id: Option<String>,
    pub masking: Option<Arc<SessionMasking>>,
    pub tunnel: Option<SshTunnel>,
    pub proxy_tunnel: Option<ProxyTunnel>,
    pub health: ConnectionHealth,
    /// Consecutive ping failures (reset on success).
    pub consecutive_failures: u32,
}

pub struct SessionManager {
    registry: Arc<DriverRegistry>,
    sessions: RwLock<HashMap<SessionId, ActiveSession>>,
    files: FileGates,
}

/// Tauri event name for connection health changes.
pub const EVENT_CONNECTION_HEALTH: &str = "connection_health";

impl SessionManager {
    const CONNECT_TIMEOUT_MS: u64 = 15000;
    const TEST_TIMEOUT_MS: u64 = 10000;
    const PING_TIMEOUT_MS: u64 = 5000;
    #[cfg(feature = "tauri")]
    const HEALTH_CHECK_INTERVAL_SECS: u64 = 30;
    const RECONNECT_THRESHOLD: u32 = 2;

    pub fn new(registry: Arc<DriverRegistry>) -> Self {
        Self {
            registry,
            sessions: RwLock::new(HashMap::new()),
            files: FileGates::default(),
        }
    }

    /// Tests a connection without persisting it
    #[instrument(
        skip(self, config),
        fields(
            driver = %config.driver,
            host = %config.host,
            port = config.port,
            database = ?config.database,
            ssh = config.ssh_tunnel.is_some()
        )
    )]
    pub async fn test_connection(&self, config: &ConnectionConfig) -> EngineResult<()> {
        enforce_ssh_host_key_policy(config)?;
        enforce_supported_topology(config)?;

        let driver = self
            .registry
            .get(&config.driver)
            .ok_or_else(|| EngineError::driver_not_found(&config.driver))?;

        let test_future = async {
            let _gate = self.files.enter(config).await;
            if let Some(ref proxy_config) = config.proxy {
                let mut proxy_tunnel =
                    ProxyTunnel::open(proxy_config, &config.host, config.port).await?;
                let mut tunneled_config = config.clone();
                tunneled_config.host = "127.0.0.1".to_string();
                tunneled_config.port = proxy_tunnel.local_port();

                let result = driver.test_connection(&tunneled_config).await;
                let _ = proxy_tunnel.close().await;
                return result;
            }

            if let Some(ref ssh_config) = config.ssh_tunnel {
                let mut tunnel = SshTunnel::open(ssh_config, &config.host, config.port).await?;
                let mut tunneled_config = config.clone();
                tunneled_config.host = "127.0.0.1".to_string();
                tunneled_config.port = tunnel.local_port();
                let result = driver.test_connection(&tunneled_config).await;
                let _ = tunnel.close().await;
                return result;
            }

            driver.test_connection(config).await
        };

        match timeout(Duration::from_millis(Self::TEST_TIMEOUT_MS), test_future).await {
            Ok(result) => result,
            Err(_) => Err(EngineError::Timeout {
                timeout_ms: Self::TEST_TIMEOUT_MS,
            }),
        }
    }

    /// Establishes a new connection and returns its session ID
    #[instrument(
        skip(self, config),
        fields(
            driver = %config.driver,
            host = %config.host,
            port = config.port,
            database = ?config.database,
            ssh = config.ssh_tunnel.is_some()
        )
    )]
    pub async fn connect(&self, config: ConnectionConfig) -> EngineResult<SessionId> {
        let driver = self
            .registry
            .get(&config.driver)
            .ok_or_else(|| EngineError::driver_not_found(&config.driver))?;

        let connect_future = async {
            let _gate = self.files.enter(&config).await;
            let (
                effective_config,
                NetworkPath {
                    tunnel,
                    proxy_tunnel,
                },
            ) = open_network_path(&config).await?;

            let mut cleanup = ConnectCleanup {
                driver: Arc::clone(&driver),
                session_id: None,
            };

            let session_id = driver.connect(&effective_config).await?;
            cleanup.session_id = Some(session_id);

            let suffix = match (proxy_tunnel.is_some(), tunnel.is_some()) {
                (true, _) => " (Proxy)",
                (false, true) => " (SSH)",
                (false, false) => "",
            };

            let display_name = format!(
                "{}@{}:{}{}",
                config.username,
                config.host,
                config.database.as_deref().unwrap_or("default"),
                suffix
            );

            let session = ActiveSession {
                driver_id: config.driver.clone(),
                config,
                display_name,
                saved_connection_id: None,
                workspace_id: None,
                masking: None,
                tunnel,
                proxy_tunnel,
                health: ConnectionHealth::Healthy,
                consecutive_failures: 0,
            };

            let mut sessions = self.sessions.write().await;
            sessions.insert(session_id, session);
            cleanup.disarm();

            Ok(session_id)
        };

        match timeout(
            Duration::from_millis(Self::CONNECT_TIMEOUT_MS),
            connect_future,
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(EngineError::Timeout {
                timeout_ms: Self::CONNECT_TIMEOUT_MS,
            }),
        }
    }

    pub fn driver(&self, driver_id: &str) -> Option<Arc<dyn DataEngine>> {
        self.registry.get(driver_id)
    }

    /// Opens the file of `config`, or borrows the session that already holds it
    /// when the engine accepts only one. The session is listed nowhere.
    pub async fn open_file(&self, config: &ConnectionConfig) -> EngineResult<FileSession> {
        let driver = self
            .registry
            .get(&config.driver)
            .ok_or_else(|| EngineError::driver_not_found(&config.driver))?;
        let gate = self.files.enter(config).await;
        if let Some(path) = locked_file(config) {
            let sessions = self.sessions.read().await;
            let open = sessions
                .iter()
                .find(|(_, session)| locked_file(&session.config).as_ref() == Some(&path));
            if let Some((session, _)) = open {
                return Ok(FileSession {
                    driver,
                    session: *session,
                    cleanup: None,
                    _gate: gate,
                });
            }
        }
        let session = driver.connect(config).await?;
        Ok(FileSession {
            cleanup: Some(ConnectCleanup {
                driver: Arc::clone(&driver),
                session_id: Some(session),
            }),
            driver,
            session,
            _gate: gate,
        })
    }

    /// Sessions opened from a saved connection, whatever its workspace.
    pub async fn sessions_of_connection(&self, connection_id: &str) -> Vec<SessionId> {
        self.sessions
            .read()
            .await
            .iter()
            .filter(|(_, session)| session.saved_connection_id.as_deref() == Some(connection_id))
            .map(|(id, _)| *id)
            .collect()
    }

    #[instrument(skip(self), fields(session_id = %session_id.0))]
    pub async fn disconnect(&self, session_id: SessionId) -> EngineResult<()> {
        let mut session = {
            let mut sessions = self.sessions.write().await;
            sessions
                .remove(&session_id)
                .ok_or_else(|| EngineError::session_not_found(session_id.0.to_string()))?
        };

        let driver = self
            .registry
            .get(&session.driver_id)
            .ok_or_else(|| EngineError::driver_not_found(&session.driver_id))?;

        // Disconnect from database; restore session on failure.
        if let Err(err) = driver.disconnect(session_id).await {
            let mut sessions = self.sessions.write().await;
            sessions.insert(session_id, session);
            return Err(err);
        }

        // The session is already out of the map: a second `disconnect` is impossible.
        let mut first_error = None;

        if let Some(ref mut tunnel) = session.tunnel {
            if let Err(e) = tunnel.close().await {
                first_error = Some(e);
            }
        }

        if let Some(ref mut proxy_tunnel) = session.proxy_tunnel {
            if let Err(e) = proxy_tunnel.close().await {
                first_error = first_error.or(Some(e));
            }
        }

        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub async fn get_driver(&self, session_id: SessionId) -> EngineResult<Arc<dyn DataEngine>> {
        let sessions = self.sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| EngineError::session_not_found(session_id.0.to_string()))?;

        self.registry
            .get(&session.driver_id)
            .ok_or_else(|| EngineError::driver_not_found(&session.driver_id))
    }

    pub async fn list_sessions(&self) -> Vec<(SessionId, String)> {
        let sessions = self.sessions.read().await;
        sessions
            .iter()
            .map(|(id, session)| (*id, session.display_name.clone()))
            .collect()
    }

    pub async fn get_session_info(&self, session_id: SessionId) -> Option<String> {
        let sessions = self.sessions.read().await;
        sessions.get(&session_id).map(|s| s.display_name.clone())
    }

    /// Returns the stable saved-connection id and current display name for a
    /// session. `None` means the session came from a direct/debug connection
    /// and cannot be matched safely to workspace-scoped features.
    pub async fn get_saved_connection_identity(
        &self,
        session_id: SessionId,
    ) -> Option<(String, String)> {
        let sessions = self.sessions.read().await;
        let session = sessions.get(&session_id)?;
        Some((
            session.saved_connection_id.clone()?,
            session.display_name.clone(),
        ))
    }

    pub async fn workspace_id(&self, session_id: SessionId) -> Option<String> {
        self.sessions
            .read()
            .await
            .get(&session_id)?
            .workspace_id
            .clone()
    }

    /// Workspace-scoped operations must reject sessions with unknown origins too.
    pub async fn require_workspace(
        &self,
        session_id: SessionId,
        workspace_id: &str,
    ) -> EngineResult<()> {
        if !workspace_id.is_empty()
            && self.workspace_id(session_id).await.as_deref() == Some(workspace_id)
        {
            Ok(())
        } else {
            Err(EngineError::internal(
                "Session does not belong to the active workspace",
            ))
        }
    }

    /// Bind once, before publishing the session: an active-workspace switch must
    /// not relabel pending writes or sessions kept open by another surface.
    pub async fn bind_workspace(
        &self,
        session_id: SessionId,
        workspace_id: &str,
    ) -> EngineResult<()> {
        if workspace_id.is_empty() {
            return Err(EngineError::internal("Missing workspace identity"));
        }
        let mut sessions = self.sessions.write().await;
        let session = sessions
            .get_mut(&session_id)
            .ok_or_else(|| EngineError::session_not_found(session_id.0.to_string()))?;
        if session
            .workspace_id
            .as_deref()
            .is_some_and(|current| current != workspace_id)
        {
            return Err(EngineError::internal("Session workspace cannot be changed"));
        }
        session.workspace_id = Some(workspace_id.to_owned());
        Ok(())
    }

    /// Returns a stable identifier for the *connection* backing a session.
    pub async fn connection_key(&self, session_id: SessionId) -> Option<String> {
        let sessions = self.sessions.read().await;
        sessions.get(&session_id).map(|s| {
            let c = &s.config;
            format!(
                "{}|{}|{}|{}|{}|{}",
                c.driver,
                c.host,
                c.port,
                c.username,
                c.database.as_deref().unwrap_or(""),
                c.environment,
            )
        })
    }

    pub async fn set_display_name(&self, session_id: SessionId, name: String) {
        let mut sessions = self.sessions.write().await;
        if let Some(session) = sessions.get_mut(&session_id) {
            session.display_name = name;
        }
    }

    /// Associates a newly-opened session with its saved connection. Keeping
    /// this identity in the session manager prevents callers from spoofing a
    /// connection id when executing workspace-scoped operations.
    pub async fn set_saved_connection_identity(
        &self,
        session_id: SessionId,
        connection_id: String,
        display_name: String,
    ) {
        let mut sessions = self.sessions.write().await;
        if let Some(session) = sessions.get_mut(&session_id) {
            session.saved_connection_id = Some(connection_id);
            session.display_name = display_name;
        }
    }

    /// Masking every result of the session goes through; `None` when the
    /// saved connection has no rules or the session is a direct connection.
    pub async fn masking(&self, session_id: SessionId) -> Option<Arc<SessionMasking>> {
        self.sessions.read().await.get(&session_id)?.masking.clone()
    }

    /// Binds a session opened from a saved connection to its masking rules.
    pub async fn set_masking(&self, session_id: SessionId, config: &ConnectionMasking) {
        let mut sessions = self.sessions.write().await;
        if let Some(session) = sessions.get_mut(&session_id) {
            session.masking = session
                .saved_connection_id
                .as_deref()
                .and_then(|id| SessionMasking::for_connection(id, config));
        }
    }

    /// Rules changed in the app apply to the sessions already open.
    pub async fn update_connection_masking(
        &self,
        workspace_id: &str,
        connection_id: &str,
        config: &ConnectionMasking,
    ) {
        let masking = SessionMasking::for_connection(connection_id, config);
        let mut sessions = self.sessions.write().await;
        for session in sessions.values_mut() {
            if session.saved_connection_id.as_deref() == Some(connection_id)
                && session.workspace_id.as_deref() == Some(workspace_id)
            {
                session.masking = masking.clone();
            }
        }
    }

    pub async fn update_connection_policy(
        &self,
        workspace_id: &str,
        connection_id: &str,
        environment: &str,
        read_only: bool,
    ) {
        let mut changed = Vec::new();
        let mut sessions = self.sessions.write().await;
        for (id, session) in sessions.iter_mut() {
            if session.saved_connection_id.as_deref() == Some(connection_id)
                && session.workspace_id.as_deref() == Some(workspace_id)
            {
                session.config.environment = environment.to_owned();
                session.config.read_only = read_only;
                changed.push((*id, session.config.driver.clone()));
            }
        }
        drop(sessions);
        for (id, driver_id) in changed {
            if let Some(driver) = self.registry.get(&driver_id) {
                driver.set_read_only(id, read_only).await;
            }
        }
    }

    pub async fn is_read_only(&self, session_id: SessionId) -> EngineResult<bool> {
        let sessions = self.sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| EngineError::session_not_found(session_id.0.to_string()))?;

        Ok(session.config.read_only)
    }

    pub async fn is_production(&self, session_id: SessionId) -> EngineResult<bool> {
        let sessions = self.sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| EngineError::session_not_found(session_id.0.to_string()))?;

        Ok(session.config.environment == "production")
    }

    /// Gets the session environment (development/staging/production)
    pub async fn get_environment(&self, session_id: SessionId) -> EngineResult<String> {
        let sessions = self.sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| EngineError::session_not_found(session_id.0.to_string()))?;

        Ok(session.config.environment.clone())
    }

    pub async fn session_exists(&self, session_id: SessionId) -> bool {
        let sessions = self.sessions.read().await;
        sessions.contains_key(&session_id)
    }

    pub async fn get_health(&self, session_id: SessionId) -> EngineResult<ConnectionHealth> {
        let sessions = self.sessions.read().await;
        let session = sessions
            .get(&session_id)
            .ok_or_else(|| EngineError::session_not_found(session_id.0.to_string()))?;
        Ok(session.health)
    }

    /// Pings a session to check connectivity (with timeout).
    pub async fn ping(&self, session_id: SessionId) -> EngineResult<()> {
        let driver = self.get_driver(session_id).await?;
        match timeout(
            Duration::from_millis(Self::PING_TIMEOUT_MS),
            driver.ping(session_id),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(EngineError::Timeout {
                timeout_ms: Self::PING_TIMEOUT_MS,
            }),
        }
    }

    /// Checks if the SSH tunnel for a session is alive by probing the local port.
    async fn is_tunnel_alive(tunnel: &SshTunnel) -> bool {
        tokio::net::TcpStream::connect(("127.0.0.1", tunnel.local_port()))
            .await
            .is_ok()
    }

    /// Reopens a broken SSH tunnel on the port the pool already targets. The
    /// caller must close the previous tunnel first so ssh can rebind it.
    async fn reconnect_tunnel(
        config: &ConnectionConfig,
        local_port: u16,
    ) -> EngineResult<SshTunnel> {
        enforce_ssh_host_key_policy(config)?;

        let ssh_config = config
            .ssh_tunnel
            .as_ref()
            .ok_or_else(|| EngineError::SshError {
                message: "No SSH tunnel configured for this session".into(),
            })?;

        tracing::info!(
            "Reconnecting SSH tunnel to {}:{} on local port {}",
            ssh_config.host,
            ssh_config.port,
            local_port
        );

        SshTunnel::open_on_port(ssh_config, &config.host, config.port, local_port).await
    }

    /// Runs one health-check cycle across all sessions.
    /// Returns a list of (session_id, new_health) for sessions whose health changed.
    pub async fn run_health_check(&self) -> Vec<ConnectionHealthEvent> {
        let session_ids: Vec<SessionId> = {
            let sessions = self.sessions.read().await;
            sessions.keys().copied().collect()
        };

        let mut events = Vec::new();

        for sid in session_ids {
            let previous_health = {
                let sessions = self.sessions.read().await;
                match sessions.get(&sid) {
                    Some(s) => s.health,
                    None => continue,
                }
            };

            let tunnel_ok = {
                let sessions = self.sessions.read().await;
                match sessions.get(&sid) {
                    Some(s) => match &s.tunnel {
                        Some(tunnel) => Self::is_tunnel_alive(tunnel).await,
                        None => true,
                    },
                    None => continue,
                }
            };

            if !tunnel_ok {
                // What the frontend was told, so the terminal state is announced.
                let mut announced = previous_health;

                let should_reconnect = {
                    let mut sessions = self.sessions.write().await;
                    match sessions.get_mut(&sid) {
                        Some(s) => {
                            s.consecutive_failures += 1;
                            s.consecutive_failures >= Self::RECONNECT_THRESHOLD
                        }
                        None => continue,
                    }
                };

                if should_reconnect {
                    {
                        let mut sessions = self.sessions.write().await;
                        if let Some(s) = sessions.get_mut(&sid) {
                            s.health = ConnectionHealth::Reconnecting;
                        }
                    }

                    if announced != ConnectionHealth::Reconnecting {
                        announced = ConnectionHealth::Reconnecting;
                        events.push(ConnectionHealthEvent {
                            session_id: sid.0.to_string(),
                            health: ConnectionHealth::Reconnecting,
                        });
                    }

                    let reconnect = {
                        let mut sessions = self.sessions.write().await;
                        match sessions.get_mut(&sid) {
                            Some(s) => match s.tunnel.take() {
                                Some(mut old_tunnel) => {
                                    let local_port = old_tunnel.local_port();
                                    let _ = old_tunnel.close().await;
                                    Some((s.config.clone(), local_port))
                                }
                                None => None,
                            },
                            None => continue,
                        }
                    };

                    let Some((config, local_port)) = reconnect else {
                        continue;
                    };

                    match Self::reconnect_tunnel(&config, local_port).await {
                        Ok(new_tunnel) => {
                            {
                                let mut sessions = self.sessions.write().await;
                                match sessions.get_mut(&sid) {
                                    Some(s) => s.tunnel = Some(new_tunnel),
                                    None => continue,
                                }
                            }

                            // A live forwarding says nothing about the pooled
                            // connections behind it.
                            let health = if self.ping(sid).await.is_ok() {
                                ConnectionHealth::Healthy
                            } else {
                                ConnectionHealth::Unhealthy
                            };

                            {
                                let mut sessions = self.sessions.write().await;
                                if let Some(s) = sessions.get_mut(&sid) {
                                    s.health = health;
                                    if health == ConnectionHealth::Healthy {
                                        s.consecutive_failures = 0;
                                    } else {
                                        s.consecutive_failures += 1;
                                    }
                                }
                            }

                            if health == ConnectionHealth::Healthy {
                                tracing::info!("SSH tunnel reconnected for session {}", sid.0);
                            }
                            if health != announced {
                                events.push(ConnectionHealthEvent {
                                    session_id: sid.0.to_string(),
                                    health,
                                });
                            }
                            continue;
                        }
                        Err(e) => {
                            tracing::warn!(
                                "SSH tunnel reconnection failed for session {}: {}",
                                sid.0,
                                e
                            );
                        }
                    }
                }

                let mut sessions = self.sessions.write().await;
                if let Some(s) = sessions.get_mut(&sid) {
                    s.health = ConnectionHealth::Unhealthy;
                }
                if announced != ConnectionHealth::Unhealthy {
                    events.push(ConnectionHealthEvent {
                        session_id: sid.0.to_string(),
                        health: ConnectionHealth::Unhealthy,
                    });
                }
                continue;
            }

            let ping_result = self.ping(sid).await;

            let new_health = if ping_result.is_ok() {
                ConnectionHealth::Healthy
            } else {
                ConnectionHealth::Unhealthy
            };

            {
                let mut sessions = self.sessions.write().await;
                if let Some(s) = sessions.get_mut(&sid) {
                    if ping_result.is_ok() {
                        s.consecutive_failures = 0;
                    } else {
                        s.consecutive_failures += 1;
                    }
                    s.health = new_health;
                }
            }

            if new_health != previous_health {
                events.push(ConnectionHealthEvent {
                    session_id: sid.0.to_string(),
                    health: new_health,
                });
            }
        }

        events
    }

    /// Starts the background health monitor.
    /// Spawns a tokio task that periodically checks all sessions
    /// and emits Tauri events when health changes.
    #[cfg(feature = "tauri")]
    pub fn start_health_monitor(self: &Arc<Self>, app_handle: tauri::AppHandle) {
        use tauri::Emitter;

        let manager = Arc::clone(self);
        let interval_secs = Self::HEALTH_CHECK_INTERVAL_SECS;

        tauri::async_runtime::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
            // Skip the immediate first tick that tokio::time::interval fires.
            interval.tick().await;

            loop {
                interval.tick().await;
                let events = manager.run_health_check().await;
                for event in events {
                    let _ = app_handle.emit_to("main", EVENT_CONNECTION_HEALTH, &event);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qore_core::types::{SshAuth, SshTunnelConfig};

    fn config_with(environment: &str, ssh: Option<SshTunnelConfig>) -> ConnectionConfig {
        ConnectionConfig {
            options: Default::default(),
            driver: "postgres".into(),
            host: "db.example.com".into(),
            port: 5432,
            username: "u".into(),
            password: String::new(),
            database: Some("app".into()),
            ssl: false,
            ssl_mode: None,
            environment: environment.into(),
            read_only: false,
            pool_max_connections: None,
            pool_min_connections: None,
            pool_acquire_timeout_secs: None,
            ssh_tunnel: ssh,
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        }
    }

    fn ssh_with(policy: SshHostKeyPolicy) -> SshTunnelConfig {
        SshTunnelConfig {
            host: "bastion.example.com".into(),
            port: 22,
            username: "tunnel".into(),
            auth: SshAuth::Key {
                private_key_path: "id_ed25519".into(),
                passphrase: None,
            },
            host_key_policy: policy,
            known_hosts_path: None,
            proxy_jump: None,
            connect_timeout_secs: 10,
            keepalive_interval_secs: 15,
            keepalive_count_max: 3,
        }
    }

    #[test]
    fn rejects_insecure_host_key_in_production() {
        let config = config_with(
            "production",
            Some(ssh_with(SshHostKeyPolicy::InsecureNoCheck)),
        );
        assert!(enforce_ssh_host_key_policy(&config).is_err());
    }

    #[test]
    fn allows_insecure_host_key_outside_production() {
        let config = config_with(
            "development",
            Some(ssh_with(SshHostKeyPolicy::InsecureNoCheck)),
        );
        assert!(enforce_ssh_host_key_policy(&config).is_ok());
    }

    #[test]
    fn allows_strict_host_key_in_production() {
        let config = config_with("production", Some(ssh_with(SshHostKeyPolicy::Strict)));
        assert!(enforce_ssh_host_key_policy(&config).is_ok());
    }

    #[test]
    fn allows_production_without_ssh_tunnel() {
        let config = config_with("production", None);
        assert!(enforce_ssh_host_key_policy(&config).is_ok());
    }

    async fn workspace_session(manager: &SessionManager, connection_id: &str) -> SessionId {
        let id = SessionId(uuid::Uuid::new_v4());
        manager.sessions.write().await.insert(
            id,
            ActiveSession {
                driver_id: "postgres".into(),
                config: config_with("development", None),
                display_name: "Fixture".into(),
                saved_connection_id: Some(connection_id.into()),
                workspace_id: None,
                masking: None,
                tunnel: None,
                proxy_tunnel: None,
                health: ConnectionHealth::Healthy,
                consecutive_failures: 0,
            },
        );
        id
    }

    #[tokio::test]
    async fn workspace_operations_require_a_live_session_with_known_matching_origin() {
        let manager = SessionManager::new(Arc::new(DriverRegistry::new()));
        let session = workspace_session(&manager, "same-id").await;
        assert!(manager.require_workspace(session, "default").await.is_err());
        assert!(manager.require_workspace(session, "").await.is_err());
        manager
            .bind_workspace(session, "workspace-a")
            .await
            .unwrap();
        assert!(
            manager
                .require_workspace(session, "workspace-a")
                .await
                .is_ok()
        );
        assert!(
            manager
                .require_workspace(session, "workspace-b")
                .await
                .is_err()
        );
        manager.sessions.write().await.remove(&session);
        assert!(
            manager
                .require_workspace(session, "workspace-a")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn workspace_binding_is_immutable_and_missing_sessions_cannot_be_bound() {
        let manager = SessionManager::new(Arc::new(DriverRegistry::new()));
        let session = workspace_session(&manager, "same-id").await;
        assert!(manager.workspace_id(session).await.is_none());
        assert!(manager.bind_workspace(session, "").await.is_err());
        manager
            .bind_workspace(session, "workspace-a")
            .await
            .unwrap();
        manager
            .bind_workspace(session, "workspace-a")
            .await
            .unwrap();
        assert!(
            manager
                .bind_workspace(session, "workspace-b")
                .await
                .is_err()
        );
        assert_eq!(
            manager.workspace_id(session).await.as_deref(),
            Some("workspace-a")
        );
        manager.sessions.write().await.remove(&session);
        assert!(
            manager
                .bind_workspace(session, "workspace-a")
                .await
                .is_err()
        );
        assert!(manager.workspace_id(session).await.is_none());
    }

    #[tokio::test]
    async fn saved_environment_and_read_only_apply_to_open_sessions_of_that_connection() {
        let manager = SessionManager::new(Arc::new(DriverRegistry::new()));
        let edited = workspace_session(&manager, "same-id").await;
        let other_workspace = workspace_session(&manager, "same-id").await;
        let other_connection = workspace_session(&manager, "other-id").await;
        let unbound = workspace_session(&manager, "same-id").await;
        manager.bind_workspace(edited, "workspace-a").await.unwrap();
        manager
            .bind_workspace(other_workspace, "workspace-b")
            .await
            .unwrap();
        manager
            .bind_workspace(other_connection, "workspace-a")
            .await
            .unwrap();

        manager
            .update_connection_policy("workspace-a", "same-id", "production", true)
            .await;
        assert_eq!(manager.get_environment(edited).await.unwrap(), "production");
        assert!(manager.is_production(edited).await.unwrap());
        assert!(manager.is_read_only(edited).await.unwrap());
        for session in [other_workspace, other_connection, unbound] {
            assert_eq!(
                manager.get_environment(session).await.unwrap(),
                "development"
            );
            assert!(!manager.is_read_only(session).await.unwrap());
        }

        manager
            .update_connection_policy("workspace-a", "same-id", "development", false)
            .await;
        assert!(!manager.is_production(edited).await.unwrap());
        assert!(!manager.is_read_only(edited).await.unwrap());
    }

    #[tokio::test]
    async fn workspace_masking_updates_never_change_a_copied_connections_other_sessions() {
        use qore_core::masking::{MaskMode, MaskingRule};
        let manager = SessionManager::new(Arc::new(DriverRegistry::new()));
        let a1 = workspace_session(&manager, "same-id").await;
        let a2 = workspace_session(&manager, "same-id").await;
        let b = workspace_session(&manager, "same-id").await;
        let unrelated = workspace_session(&manager, "other-id").await;
        let legacy = workspace_session(&manager, "same-id").await;
        for session in [a1, a2, unrelated] {
            manager
                .bind_workspace(session, "workspace-a")
                .await
                .unwrap();
        }
        manager.bind_workspace(b, "workspace-b").await.unwrap();
        let rules = ConnectionMasking {
            rules: vec![MaskingRule {
                table: "users".into(),
                column: "secret".into(),
                mode: MaskMode::Hidden,
            }],
            mask_detected_columns: false,
        };
        for session in [a1, a2, b, unrelated, legacy] {
            manager.set_masking(session, &rules).await;
        }
        manager
            .update_connection_masking("workspace-a", "same-id", &ConnectionMasking::default())
            .await;
        assert!(manager.masking(a1).await.is_none());
        assert!(manager.masking(a2).await.is_none());
        for session in [b, unrelated, legacy] {
            assert!(manager.masking(session).await.is_some());
        }
        manager
            .update_connection_masking("workspace-a", "same-id", &rules)
            .await;
        assert!(manager.masking(a1).await.is_some());
    }
}
