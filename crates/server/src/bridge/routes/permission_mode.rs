//! `GET`/`PUT /api/permissions/mode`: the execution host's permission mode.
//!
//! Desktop's native commands and these routes act on the same PermissionManager,
//! so web and remote clients of a server can change the mode as Desktop does.
use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use serde::Deserialize;

use super::super::AppState;
use crate::permissions::{PermissionManager, PermissionMode};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/permissions/mode", get(get_mode).put(put_mode))
}

#[derive(Deserialize)]
struct ModeRequest {
    mode: String,
}

fn mode_body(manager: &PermissionManager) -> serde_json::Value {
    serde_json::json!({
        "mode": manager.get_mode().as_str(),
        "bypass_available": manager.bypass_available(),
    })
}

/// Applies `mode`; bypass is refused unless this host was started with it allowed.
fn apply_mode(manager: &PermissionManager, mode: &str) -> Result<serde_json::Value, (StatusCode, String)> {
    let mode = PermissionMode::parse(mode).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    if mode == PermissionMode::BypassPermissions && !manager.bypass_available() {
        return Err((StatusCode::FORBIDDEN, "Bypass is unavailable for this execution host".into()));
    }
    manager.set_mode(mode);
    Ok(mode_body(manager))
}

async fn get_mode(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(mode_body(&state.permission_manager))
}

async fn put_mode(
    State(state): State<AppState>,
    Json(request): Json<ModeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    apply_mode(&state.permission_manager, &request.mode)
        .map(Json)
        .map_err(|(status, error)| (status, Json(serde_json::json!({ "error": error }))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::AuditLogger;
    use std::sync::Arc;

    fn manager() -> PermissionManager {
        PermissionManager::new(Arc::new(AuditLogger::new(10)))
    }

    #[test]
    fn sets_and_reports_the_mode() {
        let manager = manager();
        let body = apply_mode(&manager, "plan_mode").unwrap();
        assert_eq!(body["mode"], "plan_mode");
        assert_eq!(manager.get_mode(), PermissionMode::PlanMode);
        assert_eq!(mode_body(&manager)["bypass_available"], false);
    }

    #[test]
    fn rejects_unknown_modes_and_unavailable_bypass() {
        let manager = manager();
        manager.set_mode(PermissionMode::AcceptEdits);
        assert_eq!(apply_mode(&manager, "everything").unwrap_err().0, StatusCode::BAD_REQUEST);
        assert_eq!(apply_mode(&manager, "bypass_permissions").unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(manager.get_mode(), PermissionMode::AcceptEdits);
    }
}
