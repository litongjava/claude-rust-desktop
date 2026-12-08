//! Host-only DeepSeek speech proxy (`/dsh-go/v1/speech`, `/tts`, `/asr`).
//!
//! Matches `dsh-Go/runtime/bridge/dsh-go-bridge/lib/speech.js`:
//! - `GET  /dsh-go/v1/speech`     -> `{ "v": 1, "credential": "account" | "api-key" | null }`
//! - `POST /dsh-go/v1/speech/tts` -> proxies JSON `{ text, voice }` to `https://api.deepseek.com/v1/tools/tts`
//!                                   and streams 24 kHz PCM16 mono (`application/octet-stream`)
//! - `POST /dsh-go/v1/speech/asr` -> proxies `audio/wav` or `audio/ogg` to `https://api.deepseek.com/v1/tools/asr`
//!                                   and returns `{ "text": "...", "duration_ms": ... }`

use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

use crate::PlatformState;

const DEEPSEEK_API_ORIGIN: &str = "https://api.deepseek.com";
const TTS_LIMIT: usize = 64 * 1024;
const ASR_LIMIT: usize = 8 * 1024 * 1024;

enum SpeechCredential {
    Account(String),
    ApiKey(String),
}

impl SpeechCredential {
    fn kind(&self) -> &'static str {
        match self {
            Self::Account(_) => "account",
            Self::ApiKey(_) => "api-key",
        }
    }
}

async fn resolve_credential(state: &PlatformState) -> Option<SpeechCredential> {
    if let Some(token) = state.account.current_token().await {
        if !token.trim().is_empty() {
            return Some(SpeechCredential::Account(token));
        }
    }
    let pm = state.provider_manager.lock().await;
    for p in pm.list_providers().iter() {
        if !p.enabled || p.id == crate::account::DEEPSEEK_ACCOUNT_PROVIDER_ID {
            continue;
        }
        let is_deepseek = p.id.to_ascii_lowercase().contains("deepseek")
            || p.base_url.to_ascii_lowercase().contains("api.deepseek.com");
        if is_deepseek && !p.api_key.trim().is_empty() {
            return Some(SpeechCredential::ApiKey(p.api_key.clone()));
        }
    }
    None
}

fn speech_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "error": {
                "code": code,
                "message": message.into(),
            }
        })),
    )
        .into_response()
}

fn map_upstream_error(status: u16, is_account: bool, body_snippet: &str) -> Response {
    let (mapped, code) = match status {
        401 => (
            StatusCode::UNAUTHORIZED,
            if is_account {
                "speech/sign-in-required"
            } else {
                "speech/unauthorized"
            },
        ),
        402 => (StatusCode::PAYMENT_REQUIRED, "speech/insufficient-balance"),
        413 => (StatusCode::PAYLOAD_TOO_LARGE, "speech/too-large"),
        429 => (StatusCode::TOO_MANY_REQUESTS, "speech/rate-limited"),
        500..=599 => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            "speech/busy",
        ),
        400..=499 => (StatusCode::BAD_REQUEST, "speech/rejected"),
        _ => (StatusCode::BAD_GATEWAY, "speech/upstream-unreachable"),
    };
    let msg = if body_snippet.is_empty() {
        format!("DeepSeek speech request failed (HTTP {status})")
    } else {
        format!("DeepSeek speech request failed (HTTP {status}): {body_snippet}")
    };
    speech_error(mapped, code, msg)
}

/// `GET /dsh-go/v1/speech`
pub async fn handle_speech_status(State(state): State<PlatformState>) -> Response {
    let cred = resolve_credential(&state).await;
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "v": 1,
            "credential": cred.as_ref().map(SpeechCredential::kind),
        })),
    )
        .into_response()
}

/// `POST /dsh-go/v1/speech/tts`
pub async fn handle_speech_tts(
    State(state): State<PlatformState>,
    body: Bytes,
) -> Response {
    if body.len() > TTS_LIMIT {
        return speech_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "speech/too-large",
            "Speech request body is too large",
        );
    }
    let Ok(val) = serde_json::from_slice::<Value>(&body) else {
        return speech_error(
            StatusCode::BAD_REQUEST,
            "speech/rejected",
            "Speech request body must be valid UTF-8 JSON",
        );
    };
    let Some(text) = val.get("text").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
        return speech_error(
            StatusCode::BAD_REQUEST,
            "speech/rejected",
            "Speech text must be a non-empty string",
        );
    };
    let voice = val.get("voice").and_then(Value::as_str).unwrap_or("stella");
    if voice != "stella" && voice != "tide" {
        return speech_error(
            StatusCode::BAD_REQUEST,
            "speech/rejected",
            "Speech voice must be stella or tide",
        );
    }

    let Some(cred) = resolve_credential(&state).await else {
        return speech_error(
            StatusCode::UNAUTHORIZED,
            "speech/no-credential",
            "Sign in to DeepSeek or configure a host DeepSeek API key",
        );
    };

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return speech_error(
                StatusCode::BAD_GATEWAY,
                "speech/upstream-unreachable",
                format!("HTTP client error: {err}"),
            );
        }
    };

    let payload = json!({
        "text": text,
        "voice_id": voice,
        "format": "pcm",
        "filter_markdown": true,
    });
    let mut req = client
        .post(format!("{DEEPSEEK_API_ORIGIN}/v1/tools/tts"))
        .header("content-type", "application/json")
        .header("x-client-platform", "web")
        .json(&payload);
    let is_account = match &cred {
        SpeechCredential::Account(tok) => {
            req = req.header("x-dsh-auth-token", tok);
            true
        }
        SpeechCredential::ApiKey(key) => {
            req = req.header("authorization", format!("Bearer {key}"));
            false
        }
    };

    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if !resp.status().is_success() {
                let err_text = resp.text().await.unwrap_or_default();
                let snippet: String = err_text.chars().take(300).collect();
                tracing::warn!(status, "[speech/tts] upstream error: {snippet}");
                return map_upstream_error(status, is_account, &snippet);
            }
            let stream = resp.bytes_stream();
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(header::CACHE_CONTROL, "no-store")
                .header("x-content-type-options", "nosniff")
                .body(Body::from_stream(stream))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(err) => {
            tracing::warn!("[speech/tts] upstream request failed: {err}");
            speech_error(
                StatusCode::BAD_GATEWAY,
                "speech/upstream-unreachable",
                format!("Unable to reach DeepSeek speech service: {err}"),
            )
        }
    }
}

/// `POST /dsh-go/v1/speech/asr`
pub async fn handle_speech_asr(
    State(state): State<PlatformState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > ASR_LIMIT {
        return speech_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "speech/too-large",
            "Speech request body is too large",
        );
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if content_type != "audio/wav" && content_type != "audio/ogg" {
        return speech_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported-media-type",
            "Content-Type must be audio/wav or audio/ogg",
        );
    }

    let Some(cred) = resolve_credential(&state).await else {
        return speech_error(
            StatusCode::UNAUTHORIZED,
            "speech/no-credential",
            "Sign in to DeepSeek or configure a host DeepSeek API key",
        );
    };

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return speech_error(
                StatusCode::BAD_GATEWAY,
                "speech/upstream-unreachable",
                format!("HTTP client error: {err}"),
            );
        }
    };

    let filename = if content_type == "audio/wav" {
        "speech.wav"
    } else {
        "speech.ogg"
    };
    let part = match reqwest::multipart::Part::bytes(body.to_vec())
        .file_name(filename)
        .mime_str(&content_type)
    {
        Ok(p) => p,
        Err(err) => {
            return speech_error(
                StatusCode::BAD_REQUEST,
                "speech/rejected",
                format!("Invalid audio MIME type: {err}"),
            );
        }
    };
    let form = reqwest::multipart::Form::new().part("file", part);

    let mut req = client
        .post(format!("{DEEPSEEK_API_ORIGIN}/v1/tools/asr"))
        .header("x-client-platform", "web")
        .multipart(form);
    let is_account = match &cred {
        SpeechCredential::Account(tok) => {
            req = req.header("x-dsh-auth-token", tok);
            true
        }
        SpeechCredential::ApiKey(key) => {
            req = req.header("authorization", format!("Bearer {key}"));
            false
        }
    };

    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if !resp.status().is_success() {
                let err_text = resp.text().await.unwrap_or_default();
                let snippet: String = err_text.chars().take(300).collect();
                tracing::warn!(status, "[speech/asr] upstream error: {snippet}");
                return map_upstream_error(status, is_account, &snippet);
            }
            match resp.json::<Value>().await {
                Ok(val) => {
                    let text = val.get("text").and_then(Value::as_str).unwrap_or("");
                    let duration_ms = val.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0);
                    (
                        StatusCode::OK,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({
                            "text": text,
                            "duration_ms": duration_ms,
                        })),
                    )
                        .into_response()
                }
                Err(err) => {
                    tracing::warn!("[speech/asr] invalid upstream JSON: {err}");
                    speech_error(
                        StatusCode::BAD_GATEWAY,
                        "speech/upstream-unreachable",
                        "DeepSeek returned an invalid speech response",
                    )
                }
            }
        }
        Err(err) => {
            tracing::warn!("[speech/asr] upstream request failed: {err}");
            speech_error(
                StatusCode::BAD_GATEWAY,
                "speech/upstream-unreachable",
                format!("Unable to reach DeepSeek speech service: {err}"),
            )
        }
    }
}
