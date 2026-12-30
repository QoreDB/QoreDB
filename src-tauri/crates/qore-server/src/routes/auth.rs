// SPDX-License-Identifier: BUSL-1.1

use std::sync::LazyLock;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, header::AUTHORIZATION};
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
        .may_register(bearer)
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
