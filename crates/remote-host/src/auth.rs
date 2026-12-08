use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::state::AppState;

#[derive(Deserialize)]
pub struct RootQuery {
    pub token: Option<String>,
}

/// Computes the exact cookie name `dsh_client` expects:
/// `dsh-auth-<base64url(sha256(authority))>`.
pub fn cookie_name_for_authority(authority: &str) -> String {
    let digest = Sha256::digest(authority.as_bytes());
    format!("dsh-auth-{}", URL_SAFE_NO_PAD.encode(digest))
}

pub fn expected_cookie_value(token: &str) -> String {
    format!("v1.{token}")
}

/// Validates whether the incoming request carries a valid `dsh-auth-*` cookie.
pub fn is_authenticated(headers: &HeaderMap, state: &AppState) -> bool {
    let Some(raw) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let expected_val = expected_cookie_value(&state.launch_token);
    for pair in raw.split(';') {
        let trimmed = pair.trim();
        if let Some((name, value)) = trimmed.split_once('=') {
            if name.trim().starts_with("dsh-auth-") && value.trim() == expected_val {
                return true;
            }
        }
    }
    false
}

/// `GET /?token=<launch_token>` exchanges the launch token for a `dsh-auth-*` cookie
/// via `303 See Other` (`Location: ./`).
/// `GET /` with a valid cookie returns `200 OK` (used by `DshConnection.checkHealth`).
pub async fn root_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RootQuery>,
) -> Response {
    if let Some(token) = query.token {
        if token != state.launch_token {
            return (StatusCode::UNAUTHORIZED, "invalid launch token").into_response();
        }
        let authority = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or(&state.default_authority);
        let name = cookie_name_for_authority(authority);
        let value = expected_cookie_value(&state.launch_token);
        let set_cookie = format!(
            "{name}={value}; Max-Age=2592000; Path=/; HttpOnly; SameSite=Strict"
        );
        return (
            StatusCode::SEE_OTHER,
            [
                (header::LOCATION, "./".to_string()),
                (header::SET_COOKIE, set_cookie),
            ],
            "",
        )
            .into_response();
    }

    if is_authenticated(&headers, &state) {
        return (StatusCode::OK, "ds-go ok").into_response();
    }

    (StatusCode::UNAUTHORIZED, "unauthorized").into_response()
}
