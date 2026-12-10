use super::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use deepseek_code_core::knowledge::{KnowledgeBase, KnowledgeGraph, KnowledgeNode};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

type Store = Arc<KnowledgeBase>;
type Error = (StatusCode, Json<Value>);

fn error(status: StatusCode, message: &str) -> Error {
    (status, Json(json!({ "error": message })))
}

fn storage_error(message: String) -> Error {
    error(StatusCode::INTERNAL_SERVER_ERROR, &message)
}

fn missing() -> Error {
    error(StatusCode::NOT_FOUND, "Knowledge node not found")
}

// The core uses the ID as a filename. Never pass an HTTP-supplied path to it.
fn validate_id(id: &str) -> Result<(), Error> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "Node ID must be 1–128 letters, digits, hyphens or underscores",
        ));
    }
    if matches!(id, "search" | "graph" | "import") {
        return Err(error(StatusCode::BAD_REQUEST, "Reserved node ID"));
    }
    Ok(())
}

pub(super) fn routes(kb: Store) -> Router<AppState> {
    Router::new()
        .route("/api/knowledge", get(list).post(add))
        .route("/api/knowledge/{id}", get(node).delete(remove))
        .route("/api/knowledge/search", get(search))
        .route("/api/knowledge/graph", get(graph))
        .route("/api/knowledge/import", post(import))
        .with_state(kb)
}

async fn list(State(kb): State<Store>) -> Json<Vec<KnowledgeNode>> {
    Json(kb.list_nodes().await)
}

async fn node(
    State(kb): State<Store>,
    Path(id): Path<String>,
) -> Result<Json<KnowledgeNode>, Error> {
    validate_id(&id)?;
    kb.get_node(&id).await.map(Json).ok_or_else(missing)
}

async fn add(State(kb): State<Store>, Json(node): Json<KnowledgeNode>) -> Result<Json<()>, Error> {
    validate_id(&node.id)?;
    if node.title.trim().is_empty() {
        return Err(error(StatusCode::BAD_REQUEST, "Node title is required"));
    }
    kb.add_node(node).await.map(Json).map_err(storage_error)
}

async fn remove(State(kb): State<Store>, Path(id): Path<String>) -> Result<Json<()>, Error> {
    validate_id(&id)?;
    kb.get_node(&id).await.ok_or_else(missing)?;
    kb.delete_node(&id).await.map(Json).map_err(storage_error)
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

async fn search(
    State(kb): State<Store>,
    Query(query): Query<Search>,
) -> Result<Json<Vec<KnowledgeNode>>, Error> {
    if query.q.trim().is_empty() {
        return Err(error(StatusCode::BAD_REQUEST, "Search query is required"));
    }
    Ok(Json(kb.search(&query.q).await))
}

async fn graph(State(kb): State<Store>) -> Json<KnowledgeGraph> {
    Json(kb.get_graph().await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Import {
    file_name: String,
    content: String,
}

async fn import(State(kb): State<Store>, Json(body): Json<Import>) -> Result<Json<String>, Error> {
    if body.file_name.trim().is_empty() || body.file_name.contains(['/', '\\']) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "Provide a filename, not a path",
        ));
    }
    if body.content.trim().is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "Markdown content is required",
        ));
    }
    kb.import_markdown(&body.file_name, &body.content)
        .await
        .map(Json)
        .map_err(storage_error)
}
