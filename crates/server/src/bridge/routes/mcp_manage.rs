//! `/api/mcp/manage/*`: the MCP settings page's operations over HTTP.
//!
//! Each route mirrors one Desktop `mcp_*` command but acts on the Bridge's
//! manager, which is the one the engine runs tools through. Web and server
//! clients get the page this way, and Desktop edits reach the engine at once.
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;
use std::collections::BTreeMap;

use super::super::AppState;
use crate::mcp::states::{self as mcp_states, McpState};
use crate::mcp::{McpServerConfig, McpServerStatus, McpTool};

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<serde_json::Value>)>;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/mcp/manage/servers",
            get(list_servers).post(add_server),
        )
        .route(
            "/api/mcp/manage/servers/{id}",
            put(update_server).delete(remove_server),
        )
        .route("/api/mcp/manage/servers/{id}/start", post(start_server))
        .route("/api/mcp/manage/servers/{id}/stop", post(stop_server))
        .route("/api/mcp/manage/servers/{id}/restart", post(restart_server))
        .route("/api/mcp/manage/servers/{id}/state", put(set_state))
        .route("/api/mcp/manage/states", get(get_states))
        .route("/api/mcp/manage/tools", get(list_tools))
        .route("/api/mcp/manage/import", post(import_legacy))
}

fn failed(
    status: StatusCode,
    error: impl std::fmt::Display,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        status,
        Json(serde_json::json!({ "error": error.to_string() })),
    )
}

fn done(result: anyhow::Result<()>) -> ApiResult<serde_json::Value> {
    result
        .map(|()| Json(serde_json::json!({ "ok": true })))
        .map_err(|error| failed(StatusCode::BAD_REQUEST, format!("{error:#}")))
}

async fn list_servers(State(state): State<AppState>) -> Json<Vec<McpServerStatus>> {
    Json(state.mcp_manager.list_servers().await)
}

async fn list_tools(State(state): State<AppState>) -> Json<Vec<McpTool>> {
    Json(state.mcp_manager.get_all_tools().await)
}

async fn get_states(State(state): State<AppState>) -> Json<BTreeMap<String, String>> {
    let stored = mcp_states::load(&state.data_dir);
    Json(
        state
            .mcp_manager
            .list_servers()
            .await
            .into_iter()
            .map(|server| {
                let shown = mcp_states::shown(&stored, &server.id, server.enabled);
                (server.id, shown.label().to_owned())
            })
            .collect(),
    )
}

async fn add_server(
    State(state): State<AppState>,
    Json(config): Json<McpServerConfig>,
) -> ApiResult<serde_json::Value> {
    done(state.mcp_manager.add_server(config).await)
}

async fn update_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(config): Json<McpServerConfig>,
) -> ApiResult<serde_json::Value> {
    done(state.mcp_manager.update_server(&id, config).await)
}

async fn remove_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    done(state.mcp_manager.remove_server(&id).await)
}

async fn start_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    done(state.mcp_manager.start_server(&id).await)
}

async fn stop_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    done(state.mcp_manager.stop_server(&id).await)
}

async fn restart_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    done(state.mcp_manager.restart_server(&id).await)
}

#[derive(Deserialize)]
struct StateRequest {
    state: String,
}

async fn set_state(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<StateRequest>,
) -> ApiResult<serde_json::Value> {
    let requested = request
        .state
        .parse::<McpState>()
        .map_err(|error| failed(StatusCode::BAD_REQUEST, error))?;
    let shown = mcp_states::apply_state(&state.mcp_manager, &state.data_dir, &id, requested)
        .await
        .map_err(|error| failed(StatusCode::BAD_REQUEST, format!("{error:#}")))?;
    Ok(Json(serde_json::json!({ "state": shown.label() })))
}

#[derive(Deserialize)]
struct ImportRequest {
    source: String,
    #[serde(default)]
    preview: bool,
}

async fn import_legacy(
    State(state): State<AppState>,
    Json(request): Json<ImportRequest>,
) -> ApiResult<deepseek_code_core::mcp::transfer::Report> {
    state
        .mcp_manager
        .import_legacy(std::path::Path::new(&request.source), request.preview)
        .await
        .map(Json)
        .map_err(|error| failed(StatusCode::BAD_REQUEST, format!("{error:#}")))
}
