use super::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/computer-use/diagnostics", get(diagnostics))
        .route(
            "/api/computer-use/request-permission",
            post(request_permission),
        )
}

async fn diagnostics(State(_state): State<AppState>) -> impl IntoResponse {
    let session = deepseek_code_core::computer_use::new_session();
    match session.dispatch_tool("diagnostics", &json!({})).await {
        Ok(res) => (StatusCode::OK, Json(res.value)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string(), "ready": false })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct RequestPermissionBody {
    kind: String,
}

async fn request_permission(
    State(_state): State<AppState>,
    Json(body): Json<RequestPermissionBody>,
) -> impl IntoResponse {
    let session = deepseek_code_core::computer_use::new_session();
    match session
        .dispatch_tool("request_permission", &json!({ "kind": body.kind }))
        .await
    {
        Ok(res) => (StatusCode::OK, Json(res.value)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string(), "opened": false })),
        )
            .into_response(),
    }
}
