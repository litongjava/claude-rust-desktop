//! `POST /api/design/generate`: one tool-free model answer for the design page.
//!
//! Design generation must not run the coding agent: the chat route offers tools,
//! so a request for a page could write files instead of returning HTML. This
//! route resolves the chosen provider/model, then generates without holding the
//! engine lock. Closing the connection drops the request, which cancels it.
use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde::Deserialize;

use super::super::AppState;
use crate::config::ConfigManager;
use crate::native_engine::NativeEngine;

/// Room for a complete single-file page; reduced to the model's own limits.
const DEFAULT_OUTPUT_TOKENS: u32 = 16_000;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/design/generate", post(generate))
}

#[derive(Deserialize)]
struct GenerateRequest {
    model: String,
    provider_id: String,
    system: String,
    prompt: String,
}

fn invalid(request: &GenerateRequest) -> Option<&'static str> {
    if request.model.trim().is_empty() || request.provider_id.trim().is_empty() {
        Some("Choose a configured model first")
    } else if request.prompt.trim().is_empty() {
        Some("Describe the design first")
    } else {
        None
    }
}

async fn generate(
    State(state): State<AppState>,
    Json(request): Json<GenerateRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let fail = |status: StatusCode, message: String| {
        (status, Json(serde_json::json!({ "error": message })))
    };
    if let Some(message) = invalid(&request) {
        return Err(fail(StatusCode::BAD_REQUEST, message.into()));
    }
    let providers = {
        let guard: tokio::sync::MutexGuard<'_, Option<ConfigManager>> =
            state.config_manager.lock().await;
        guard
            .as_ref()
            .map(|cm| {
                cm.get_config()
                    .providers
                    .iter()
                    .map(crate::runtime::provider_from_config)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let provider = {
        let mut guard: tokio::sync::MutexGuard<'_, Option<NativeEngine>> =
            state.native_engine.lock().await;
        let engine = guard.as_mut().ok_or_else(|| {
            fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "Native engine is not initialized".into(),
            )
        })?;
        engine.sync_providers(providers).await;
        engine
            .resolved_provider(&request.provider_id, &request.model)
            .await
            .map_err(|error| fail(StatusCode::BAD_REQUEST, error.to_string()))?
    };
    let budget = provider
        .model
        .max_tokens
        .unwrap_or(DEFAULT_OUTPUT_TOKENS)
        .min(DEFAULT_OUTPUT_TOKENS);
    let text = crate::native_engine::generation::generate_with_output_budget(
        provider,
        &request.system,
        &request.prompt,
        budget,
        "design",
    )
    .await
    .map_err(|error| fail(StatusCode::BAD_GATEWAY, format!("{error:#}")))?;
    Ok(Json(serde_json::json!({ "text": text })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(model: &str, provider: &str, prompt: &str) -> GenerateRequest {
        GenerateRequest {
            model: model.into(),
            provider_id: provider.into(),
            system: String::new(),
            prompt: prompt.into(),
        }
    }

    #[test]
    fn requires_a_model_provider_and_prompt() {
        assert!(invalid(&request("", "cli", "page")).is_some());
        assert!(invalid(&request("deepseek-chat", " ", "page")).is_some());
        assert!(invalid(&request("deepseek-chat", "cli", "  ")).is_some());
        assert!(invalid(&request("deepseek-chat", "cli", "page")).is_none());
    }
}
