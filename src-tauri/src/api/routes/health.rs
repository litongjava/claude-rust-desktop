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

#[cfg(test)]
mod metrics_endpoint_tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::Extension;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    fn router() -> Router {
        Router::new().route("/metrics", get(metrics))
    }

    async fn status_with(router: Router) -> (StatusCode, String) {
        let response = router
            .oneshot(Request::builder().uri("/metrics").body(Body::empty()).unwrap())
            .await
            .expect("router response");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8(body.to_vec()).expect("utf8 body"))
    }

    #[tokio::test]
    async fn metrics_without_the_switch_answers_not_found() {
        assert_eq!(status_with(router()).await.0, StatusCode::NOT_FOUND);
        let disabled = router().layer(Extension(crate::bridge::MetricsEndpoint { enabled: false }));
        assert_eq!(status_with(disabled).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn enabling_the_switch_serves_prometheus_text() {
        let enabled = router().layer(Extension(crate::bridge::MetricsEndpoint { enabled: true }));
        let (status, body) = status_with(enabled).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("# HELP http_requests_total"), "{body}");
        assert!(body.contains("# TYPE http_requests_total counter"), "{body}");
        assert!(body.contains("http_request_duration_seconds_bucket{le=\"+Inf\"}"), "{body}");
    }
}
