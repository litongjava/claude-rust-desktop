//! DeepSeek Platform integration crate:
//! - `account`: PKCE OAuth login, balance/profile, `deepseek-account` provider sync, and loopback streaming proxy
//! - `speech`: DeepSeek ASR / TTS proxy endpoints

pub mod account;
pub mod speech;

use std::sync::Arc;

use axum::{
    routing::{get, post},
    Router,
};
use deepseek_code_core::native_engine::provider_manager::ProviderManager;
use tokio::sync::Mutex;

use crate::account::AccountService;

#[derive(Clone)]
pub struct PlatformState {
    pub account: Arc<AccountService>,
    pub provider_manager: Arc<Mutex<ProviderManager>>,
    pub default_authority: String,
}

/// Mountable Axum router providing DeepSeek Platform OAuth callback, loopback
/// chat-completions proxy, and speech (ASR/TTS) endpoints.
pub fn router(state: PlatformState) -> Router {
    Router::new()
        .route("/oauth/callback", get(account::handle_oauth_callback))
        .route(
            "/_deepseek-account/v1/chat/completions",
            post(account::proxy_chat_completions),
        )
        .route("/dsh-go/v1/speech", get(speech::handle_speech_status))
        .route("/dsh-go/v1/speech/tts", post(speech::handle_speech_tts))
        .route("/dsh-go/v1/speech/asr", post(speech::handle_speech_asr))
        .with_state(state)
}
