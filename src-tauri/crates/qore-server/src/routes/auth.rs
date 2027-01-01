// SPDX-License-Identifier: BUSL-1.1

use std::net::IpAddr;
use std::sync::LazyLock;

use axum::Json;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, HOST, HeaderName, ORIGIN};
use axum::http::{HeaderMap, uri::Authority};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::parse_bearer;
use crate::controlplane::auth::{hash_password, issue_jwt, verify_password};
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct LoginRequest {
    email: String,
    password: String,
}

pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<Value>, ApiError> {
    let found = state
        .control
        .find_user_by_email(&req.email)
        .await
        .map_err(ApiError::internal)?;

    // As slow for an unknown address: the delay must not tell which ones exist.
    static NOBODY: LazyLock<String> = LazyLock::new(|| hash_password("nobody").unwrap_or_default());
    let hash = found.as_ref().map_or(&*NOBODY, |(_, hash)| hash);
    let is_right = verify_password(&req.password, hash);
    let Some((user, _)) = found.filter(|_| is_right) else {
        return Err(ApiError::unauthorized("invalid credentials"));
    };

    let token = issue_jwt(&state.config.token, &user.id, &user.email, user.is_admin)
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "token": token,
        "email": user.email,
        "isAdmin": user.is_admin,
    })))
}

/// Bootstrap registration: allowed only while the instance has no users, where
/// it creates the first admin, and only to who holds the server token. Once any user exists it is closed (403) and
/// further accounts are created through the admin API.
pub async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Result<Json<Value>, ApiError> {
    let count = state
        .control
        .count_users()
        .await
        .map_err(ApiError::internal)?;
    if count > 0 {
        return Err(ApiError::forbidden("registration is closed"));
    }
    let bearer = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_bearer);
    state
        .config
        .may_register(bearer, comes_from_this_machine(&headers))
        .map_err(ApiError::forbidden)?;
    let user = state
        .control
        .create_user(&req.email, &req.password, true)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(
        json!({ "email": user.email, "isAdmin": user.is_admin }),
    ))
}

/// Whether nothing shows that the request crossed a proxy, or was written by a
/// page of another site.
fn comes_from_this_machine(headers: &HeaderMap) -> bool {
    let names_loopback = |authority: &str| {
        authority.parse::<Authority>().is_ok_and(|authority| {
            let host = authority.host().trim_matches(['[', ']']);
            host.eq_ignore_ascii_case("localhost")
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        })
    };
    let all = |name: HeaderName, is_local: &dyn Fn(&str) -> bool| {
        headers
            .get_all(name)
            .iter()
            .all(|value| value.to_str().is_ok_and(is_local))
    };
    let is_forwarded = headers.keys().any(|name| {
        let name = name.as_str();
        name == "forwarded"
            || name == "via"
            || name.starts_with("x-forwarded")
            || name == "x-real-ip"
    });
    !is_forwarded
        && all(HOST, &names_loopback)
        && all(ORIGIN, &|origin| {
            origin
                .split_once("://")
                .is_some_and(|(_, authority)| names_loopback(authority))
        })
}

/// Public setup probe: tells the web whether the first admin still needs to be
/// created (`setupRequired`) so the UI can route to register vs login.
pub async fn status(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let count = state
        .control
        .count_users()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "setupRequired": count == 0,
        "setupTokenRequired": !state.config.token_generated,
        "ssoEnabled": state.oidc.is_some(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_another_site_is_not_this_machine() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let pairs = pairs.iter().map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    axum::http::HeaderValue::from_static(value),
                )
            });
            HeaderMap::from_iter(pairs)
        };
        for local in [
            &[("host", "localhost:8088")][..],
            &[
                ("host", "127.0.0.1:8088"),
                ("origin", "http://127.0.0.1:8088"),
            ],
            &[("host", "[::1]:8088"), ("origin", "http://localhost:1420")],
        ] {
            assert!(comes_from_this_machine(&headers(local)), "{local:?}");
        }
        for other in [
            &[
                ("host", "127.0.0.1:8088"),
                ("origin", "https://example.com"),
            ][..],
            &[("host", "127.0.0.1:8088"), ("origin", "null")],
            &[
                ("host", "127.0.0.1:8088"),
                ("origin", "http://localhost.example.com"),
            ],
            &[("host", "db.example.com")],
            &[
                ("host", "127.0.0.1:8088"),
                ("x-forwarded-for", "203.0.113.9"),
            ],
        ] {
            assert!(!comes_from_this_machine(&headers(other)), "{other:?}");
        }
    }
}
