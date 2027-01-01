// SPDX-License-Identifier: BUSL-1.1

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use base64::Engine as _;
use rand::RngCore;

pub const DEFAULT_PORT: u16 = 8088;
pub use qore_service::paths::{PROJECT_ID, QUERY_TIMEOUT_MS};

pub struct ServerConfig {
    pub addr: SocketAddr,
    pub token: String,
    pub token_generated: bool,
    pub config_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
}

impl ServerConfig {
    /// Whoever creates the first administrator owns the instance. Nobody can know
    /// a generated token, so without a chosen one only this machine is trusted.
    /// `is_local` tells whether the request was made from it, which a page of
    /// another site, or a proxy in front, can usurp.
    pub fn may_register(&self, bearer: Option<&str>, is_local: bool) -> Result<(), &'static str> {
        if !self.token_generated {
            let is_known = bearer.is_some_and(|token| {
                crate::auth::constant_time_eq(token.as_bytes(), self.token.as_bytes())
            });
            return match is_known {
                true => Ok(()),
                false => Err("the server token (QORE_SERVER_TOKEN) is required"),
            };
        }
        match self.addr.ip().is_loopback() && is_local {
            true => Ok(()),
            false => Err("set QORE_SERVER_TOKEN to create the first administrator"),
        }
    }

    pub fn from_env() -> Self {
        let host = std::env::var("QORE_SERVER_HOST")
            .ok()
            .and_then(|h| h.parse::<IpAddr>().ok())
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let port = std::env::var("QORE_SERVER_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(DEFAULT_PORT);
        let (token, token_generated) = match std::env::var("QORE_SERVER_TOKEN") {
            Ok(t) if !t.is_empty() => (t, false),
            _ => (generate_token(), true),
        };
        let web_dir = std::env::var("QORE_SERVER_WEB_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let tls_cert = std::env::var("QORE_SERVER_TLS_CERT")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let tls_key = std::env::var("QORE_SERVER_TLS_KEY")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        Self {
            addr: SocketAddr::new(host, port),
            token,
            token_generated,
            config_dir: qore_service::paths::config_dir(),
            web_dir,
            tls_cert,
            tls_key,
        }
    }
}

fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    format!("qsrv-{raw}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(host: [u8; 4], token_generated: bool) -> ServerConfig {
        ServerConfig {
            addr: SocketAddr::from((host, DEFAULT_PORT)),
            token: "chosen".to_string(),
            token_generated,
            config_dir: PathBuf::new(),
            web_dir: None,
            tls_cert: None,
            tls_key: None,
        }
    }

    #[test]
    fn the_first_administrator_holds_the_token_or_the_machine() {
        let exposed = config([0, 0, 0, 0], false);
        assert!(exposed.may_register(None, true).is_err());
        assert!(exposed.may_register(Some("other"), true).is_err());
        assert!(exposed.may_register(Some("chosen"), false).is_ok());
        assert!(config([0, 0, 0, 0], true).may_register(None, true).is_err());
        let local = config([127, 0, 0, 1], true);
        assert!(local.may_register(None, true).is_ok());
        assert!(local.may_register(None, false).is_err());
    }
}
