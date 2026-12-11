//! Peripheral services (scheduled prompts, learning, team context, templates)
//! over HTTP, for clients without the Desktop window such as browsers.

use super::super::AppState;
use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use deepseek_code_core::services::{EnvironmentCredentials, ServiceContext};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize)]
struct Body {
    request: crate::peripheral::Request,
}

async fn peripheral(State(state): State<AppState>, Json(mut body): Json<Body>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let fail = |error: String| (StatusCode::BAD_REQUEST, Json(json!({ "error": error })));
    if let Some(workspace) = deepseek_code_core::runtime::confined_workspace() {
        body.request.confine_paths(&workspace).map_err(|path| {
            (StatusCode::FORBIDDEN, Json(json!({"code": "outside_workspace",
                "error": format!("{} is outside your workspace; on this server your projects live in {}", path.display(), workspace.display())})))
        })?;
    }
    let context = ServiceContext {
        paths: deepseek_code_core::runtime::RuntimePaths::new(state.data_dir.as_ref().clone()).map_err(|e| fail(e.to_string()))?,
        db: state.db_manager.clone(),
        // Server deployments provide service credentials through the environment.
        credentials: Arc::new(EnvironmentCredentials),
    };
    crate::peripheral::run(context, &state.peripheral_host, body.request)
        .await
        .map(Json)
        .map_err(|e| fail(e.to_string()))
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/peripheral", post(peripheral))
}
