// SPDX-License-Identifier: Apache-2.0

//! Saved connection credentials
//!
//! Represents a saved database connection with credentials.

use serde::{Deserialize, Serialize};

use qore_core::error::{EngineError, EngineResult};
use qore_core::masking::ConnectionMasking;
use qore_core::types::{ConnectionConfig, MssqlAuthMode, SshTunnelConfig};

/// Environment classification for connections
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    #[default]
    Development,
    Staging,
    Production,
}

impl Environment {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }
}

/// A saved connection (credentials stored separately in vault)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedConnection {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub environment: Environment,
    pub read_only: bool,
    /// Opt-in: visible to AI agents through the MCP server and the CLI.
    #[serde(default)]
    pub expose_to_agents: bool,
    /// Opt-in: `qore migrate apply` may write through this connection. Distinct
    /// from `expose_to_agents`, which never grants a write.
    #[serde(default)]
    pub allow_cli_migrations: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub database: Option<String>,
    pub ssl: bool,
    /// Optional SSL mode override (e.g. "verify-full", "verify-ca")
    #[serde(default)]
    pub ssl_mode: Option<String>,
    #[serde(default)]
    pub pool_max_connections: Option<u32>,
    #[serde(default)]
    pub pool_min_connections: Option<u32>,
    #[serde(default)]
    pub pool_acquire_timeout_secs: Option<u32>,
    pub ssh_tunnel: Option<SshTunnelInfo>,
    #[serde(default)]
    pub proxy: Option<ProxyInfo>,
    /// SQL Server authentication mode. `None` on legacy saved connections.
    #[serde(default)]
    pub mssql_auth: Option<MssqlAuthMode>,
    /// ClickHouse distributed cluster name. When set, DDL operations are
    /// issued with `ON CLUSTER <name>` so they propagate to every replica.
    /// `None` for non-clustered installs (single-node behaviour).
    #[serde(default)]
    pub clickhouse_cluster: Option<String>,
    /// Auth mode for search engines (Elasticsearch / OpenSearch):
    /// `"none" | "basic" | "api_key" | "bearer"`. `None` on legacy connections.
    #[serde(default)]
    pub search_auth_mode: Option<String>,
    /// Path to a custom CA certificate (PEM) for TLS verification. `None` on
    /// legacy connections.
    #[serde(default)]
    pub ssl_ca_cert: Option<String>,
    /// Path to a TLS client certificate (PEM). `None` on legacy connections.
    #[serde(default)]
    pub ssl_client_cert: Option<String>,
    /// Path to the TLS client private key (PEM). `None` on legacy connections.
    #[serde(default)]
    pub ssl_client_key: Option<String>,
    /// Driver options preserved from a parsed connection URL.
    #[serde(default)]
    pub options: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "ConnectionMasking::is_empty")]
    pub masking: ConnectionMasking,
    pub project_id: String,
}

/// SSH tunnel info (credentials stored separately)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshTunnelInfo {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// "password", "key" or "agent"
    pub auth_type: String,
    /// Path to private key (if key auth)
    pub key_path: Option<String>,

    /// Host key policy (e.g. "accept_new", "strict", "insecure_no_check")
    pub host_key_policy: String,

    /// Optional jump host/bastion (e.g. "user@bastion:22")
    pub proxy_jump: Option<String>,

    /// Connection timeout in seconds for the SSH TCP handshake.
    pub connect_timeout_secs: u32,

    /// SSH keepalive interval in seconds.
    pub keepalive_interval_secs: u32,

    /// Max number of keepalive failures before disconnect.
    pub keepalive_count_max: u32,
}

/// Proxy info (credentials stored separately)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyInfo {
    /// "http_connect" or "socks5"
    pub proxy_type: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub connect_timeout_secs: u32,
}

use crate::sensitive::Sensitive;

/// Credentials stored in the vault (never serialized to frontend)
#[derive(Debug, Clone)]
pub struct StoredCredentials {
    pub db_password: Sensitive<String>,
    pub ssh_password: Option<Sensitive<String>>,
    pub ssh_key_passphrase: Option<Sensitive<String>>,
    pub proxy_password: Option<Sensitive<String>>,
}

impl SavedConnection {
    /// Converts to a ConnectionConfig for connecting
    pub fn to_connection_config(
        &self,
        creds: &StoredCredentials,
    ) -> EngineResult<ConnectionConfig> {
        let ssh_tunnel = match self.ssh_tunnel.as_ref() {
            Some(ssh) => {
                use qore_core::types::SshAuth;
                use qore_core::types::SshHostKeyPolicy;

                let auth = match ssh.auth_type.as_str() {
                    "key" => {
                        let key_path = ssh.key_path.clone().ok_or_else(|| {
                            EngineError::internal("key_path must be set when auth_type is 'key'")
                        })?;
                        SshAuth::Key {
                            private_key_path: key_path,
                            passphrase: creds
                                .ssh_key_passphrase
                                .as_ref()
                                .map(|s| s.expose().clone()),
                        }
                    }
                    "agent" => SshAuth::Agent {},
                    "password" => SshAuth::Password {
                        password: creds
                            .ssh_password
                            .as_ref()
                            .ok_or_else(|| EngineError::internal("ssh_password is missing"))?
                            .expose()
                            .clone(),
                    },
                    other => {
                        return Err(EngineError::internal(format!(
                            "Invalid ssh auth_type: {}",
                            other
                        )));
                    }
                };

                let host_key_policy = match ssh.host_key_policy.as_str() {
                    "accept_new" => SshHostKeyPolicy::AcceptNew,
                    "strict" => SshHostKeyPolicy::Strict,
                    "insecure_no_check" => SshHostKeyPolicy::InsecureNoCheck,
                    other => {
                        return Err(EngineError::internal(format!(
                            "Invalid ssh host_key_policy: {}",
                            other
                        )));
                    }
                };

                Some(SshTunnelConfig {
                    host: ssh.host.clone(),
                    port: ssh.port,
                    username: ssh.username.clone(),
                    auth,

                    host_key_policy,
                    known_hosts_path: None,
                    proxy_jump: ssh.proxy_jump.clone(),
                    connect_timeout_secs: ssh.connect_timeout_secs,
                    keepalive_interval_secs: ssh.keepalive_interval_secs,
                    keepalive_count_max: ssh.keepalive_count_max,
                })
            }
            None => None,
        };

        let proxy = match self.proxy.as_ref() {
            Some(proxy_info) => {
                use qore_core::types::{ProxyConfig, ProxyType};

                let proxy_type = match proxy_info.proxy_type.as_str() {
                    "http_connect" => ProxyType::HttpConnect,
                    "socks5" => ProxyType::Socks5,
                    other => {
                        return Err(EngineError::internal(format!(
                            "Invalid proxy_type: {}",
                            other
                        )));
                    }
                };

                Some(ProxyConfig {
                    proxy_type,
                    host: proxy_info.host.clone(),
                    port: proxy_info.port,
                    username: proxy_info.username.clone(),
                    password: creds.proxy_password.as_ref().map(|s| s.expose().clone()),
                    connect_timeout_secs: proxy_info.connect_timeout_secs,
                })
            }
            None => None,
        };

        Ok(ConnectionConfig {
            options: self.options.clone(),
            driver: self.driver.clone(),
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            password: creds.db_password.expose().clone(),
            database: self.database.clone(),
            ssl: self.ssl,
            ssl_mode: self.ssl_mode.clone(),
            environment: self.environment.as_str().to_string(),
            read_only: self.read_only,
            pool_max_connections: self.pool_max_connections,
            pool_min_connections: self.pool_min_connections,
            pool_acquire_timeout_secs: self.pool_acquire_timeout_secs,
            ssh_tunnel,
            proxy,
            mssql_auth: self.mssql_auth,
            clickhouse_cluster: self.clickhouse_cluster.clone(),
            search_auth_mode: self.search_auth_mode.clone(),
            ssl_ca_cert: self.ssl_ca_cert.clone(),
            ssl_client_cert: self.ssl_client_cert.clone(),
            ssl_client_key: self.ssl_client_key.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qore_core::types::{SshAuth, SshHostKeyPolicy};

    fn base_connection(auth_type: &str, host_key_policy: &str) -> SavedConnection {
        SavedConnection {
            options: Default::default(),
            id: "conn1".to_string(),
            name: "Test".to_string(),
            driver: "postgres".to_string(),
            environment: Environment::Development,
            read_only: false,
            expose_to_agents: false,
            allow_cli_migrations: false,
            host: "localhost".to_string(),
            port: 5432,
            username: "qoredb".to_string(),
            database: Some("testdb".to_string()),
            ssl: false,
            ssl_mode: None,
            pool_max_connections: None,
            pool_min_connections: None,
            pool_acquire_timeout_secs: None,
            ssh_tunnel: Some(SshTunnelInfo {
                host: "ssh.local".to_string(),
                port: 22,
                username: "sshuser".to_string(),
                auth_type: auth_type.to_string(),
                key_path: Some("id_ed25519".to_string()),
                host_key_policy: host_key_policy.to_string(),
                proxy_jump: None,
                connect_timeout_secs: 10,
                keepalive_interval_secs: 30,
                keepalive_count_max: 3,
            }),
            proxy: None,
            mssql_auth: None,
            clickhouse_cluster: None,
            search_auth_mode: None,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
            masking: Default::default(),
            project_id: "proj".to_string(),
        }
    }

    #[test]
    fn ssh_password_config_is_built() -> EngineResult<()> {
        let mut connection = base_connection("password", "accept_new");
        if let Some(ref mut ssh) = connection.ssh_tunnel {
            ssh.key_path = None;
        }

        let creds = StoredCredentials {
            db_password: Sensitive::new("db".to_string()),
            ssh_password: Some(Sensitive::new("sshpw".to_string())),
            ssh_key_passphrase: None,
            proxy_password: None,
        };

        let config = connection.to_connection_config(&creds)?;
        let ssh = config.ssh_tunnel.expect("ssh config missing");

        match ssh.auth {
            SshAuth::Password { password } => assert_eq!(password, "sshpw"),
            other => panic!("unexpected auth: {other:?}"),
        }
        assert_eq!(ssh.host_key_policy, SshHostKeyPolicy::AcceptNew);

        Ok(())
    }

    #[test]
    fn ssh_key_config_is_built() -> EngineResult<()> {
        let connection = base_connection("key", "strict");
        let creds = StoredCredentials {
            db_password: Sensitive::new("db".to_string()),
            ssh_password: None,
            ssh_key_passphrase: Some(Sensitive::new("passphrase".to_string())),
            proxy_password: None,
        };

        let config = connection.to_connection_config(&creds)?;
        let ssh = config.ssh_tunnel.expect("ssh config missing");

        match ssh.auth {
            SshAuth::Key {
                private_key_path,
                passphrase,
            } => {
                assert_eq!(private_key_path, "id_ed25519");
                assert_eq!(passphrase.as_deref(), Some("passphrase"));
            }
            other => panic!("unexpected auth: {other:?}"),
        }
        assert_eq!(ssh.host_key_policy, SshHostKeyPolicy::Strict);

        Ok(())
    }

    #[test]
    fn ssh_agent_config_needs_no_key_file() -> EngineResult<()> {
        let mut connection = base_connection("agent", "accept_new");
        if let Some(ref mut ssh) = connection.ssh_tunnel {
            ssh.key_path = None;
        }
        let creds = StoredCredentials {
            db_password: Sensitive::new("db".to_string()),
            ssh_password: None,
            ssh_key_passphrase: None,
            proxy_password: None,
        };

        let config = connection.to_connection_config(&creds)?;
        let ssh = config.ssh_tunnel.expect("ssh config missing");
        assert!(matches!(ssh.auth, SshAuth::Agent {}), "{:?}", ssh.auth);

        Ok(())
    }

    #[test]
    fn rejects_invalid_auth_type() {
        let connection = base_connection("token", "accept_new");
        let creds = StoredCredentials {
            db_password: Sensitive::new("db".to_string()),
            ssh_password: Some(Sensitive::new("sshpw".to_string())),
            ssh_key_passphrase: None,
            proxy_password: None,
        };

        let err = connection
            .to_connection_config(&creds)
            .expect_err("invalid auth_type should error");
        assert!(err.to_string().contains("Invalid ssh auth_type"));
    }

    #[test]
    fn rejects_invalid_host_key_policy() {
        let connection = base_connection("password", "unknown");
        let creds = StoredCredentials {
            db_password: Sensitive::new("db".to_string()),
            ssh_password: Some(Sensitive::new("sshpw".to_string())),
            ssh_key_passphrase: None,
            proxy_password: None,
        };

        let err = connection
            .to_connection_config(&creds)
            .expect_err("invalid host_key_policy should error");
        assert!(err.to_string().contains("Invalid ssh host_key_policy"));
    }

    #[test]
    fn mssql_auth_is_propagated_to_connection_config() -> EngineResult<()> {
        let mut connection = base_connection("password", "accept_new");
        connection.driver = "sqlserver".to_string();
        connection.username = "CORP\\jdoe".to_string();
        connection.mssql_auth = Some(MssqlAuthMode::WindowsNtlm);

        let creds = StoredCredentials {
            db_password: Sensitive::new("db".to_string()),
            ssh_password: Some(Sensitive::new("sshpw".to_string())),
            ssh_key_passphrase: None,
            proxy_password: None,
        };

        let config = connection.to_connection_config(&creds)?;
        assert_eq!(config.mssql_auth, Some(MssqlAuthMode::WindowsNtlm));
        assert_eq!(config.username, "CORP\\jdoe");
        Ok(())
    }

    #[test]
    fn saved_connection_roundtrips_through_json_with_windows_ntlm() {
        let mut connection = base_connection("password", "accept_new");
        connection.driver = "sqlserver".to_string();
        connection.mssql_auth = Some(MssqlAuthMode::WindowsNtlm);

        let json = serde_json::to_string(&connection).expect("serialize");
        let parsed: SavedConnection = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.mssql_auth, Some(MssqlAuthMode::WindowsNtlm));
    }

    #[test]
    fn saved_connection_accepts_legacy_json_without_mssql_auth() {
        let legacy = r#"{
            "id":"c1","name":"legacy","driver":"sqlserver",
            "environment":"development","read_only":false,
            "host":"localhost","port":1433,"username":"sa","database":null,
            "ssl":false,"ssh_tunnel":null,"project_id":"proj"
        }"#;
        let parsed: SavedConnection = serde_json::from_str(legacy).expect("legacy json must parse");
        assert!(parsed.mssql_auth.is_none());
    }
}
