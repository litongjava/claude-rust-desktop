//! Health check endpoints — no auth required.

use deepseek_code_core::db::session_store::HostAccess;
use crate::api::state::AppState;
use axum::{Router, routing::get, extract::State, response::IntoResponse, Json};
use serde_json::json;

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let db_healthy = state.db_manager.directory_healthy();

    let active_sse = crate::metrics::ACTIVE_SSE_CONNECTIONS.get();

    let status = if db_healthy { "healthy" } else { "unhealthy" };
    let http_status = if db_healthy { axum::http::StatusCode::OK } else { axum::http::StatusCode::SERVICE_UNAVAILABLE };

    (http_status, Json(json!({
        "status": status,
        "database": db_healthy,
        "active_sse_connections": active_sse,
    })))
}

/// Opt-in gate for `GET /metrics`, shared with the Bridge route. The route stays
/// registered so a disabled endpoint answers 404 instead of the SPA shell.
async fn metrics(
    endpoint: Option<axum::extract::Extension<crate::bridge::MetricsEndpoint>>,
) -> impl IntoResponse {
    let enabled = endpoint.is_some_and(|endpoint| endpoint.0.enabled);
    if !enabled {
        return (
            axum::http::StatusCode::NOT_FOUND,
            [(axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            String::new(),
        );
    }
    (
        axum::http::StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        crate::metrics::gather_metrics(),
    )
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics))
}
