use axum::{
    extract::DefaultBodyLimit,
    routing::{delete, get, post},
    Router,
};
use super::super::AppState;

/// 100 MiB upload ceiling so large scanned PDFs can be uploaded by reference
/// without hitting Axum's 2 MiB default multipart limit.
const MAX_UPLOAD_BODY_BYTES: usize = 100 * 1024 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/upload",
            post(super::super::upload_handler).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)),
        )
        .route(
            "/api/uploads/local-ref",
            post(super::super::upload_local_ref_handler),
        )
        .route("/api/uploads/{id}/raw", get(super::super::upload_get_handler))
        .route("/api/uploads/{id}", delete(super::super::upload_delete_handler))
}
