//! Unified IM channel standard and runtime for `deepseek-code`.
//!
//! Architecture:
//! - [`channel::ImChannel`] defines the standard channel contract and capability
//!   declaration ([`channel::ChannelCapabilities`]). Any built-in IM platform
//!   (WeChat iLink, Feishu, Lark, DingTalk, Telegram, ...) implements this trait.
//! - [`agent_port::AgentPort`] decouples IM routing from the underlying agent
//!   engine (`NativeEngine` in Desktop/Server or CLI session).
//! - [`hub::ImHub`] is the channel-agnostic runtime: command routing, session
//!   binding, interaction approval/question parsing, attachment merging,
//!   per-session turn queuing, paragraph-based reply splitting, quote caching,
//!   and proactive notifications.

pub mod agent_port;
pub mod channel;
pub mod channels;
pub mod hub;
pub mod i18n;
pub mod interactions;
pub mod router;
pub mod state;

use thiserror::Error;

/// Unified error type across the IM core and channel adapters.
#[derive(Debug, Error)]
pub enum ImError {
    #[error("operation not supported by channel")]
    Unsupported,

    #[error("channel reply window closed or quota exhausted: {0}")]
    ReplyWindowClosed(String),

    #[error("channel session expired or token stale (code={code:?}): {message}")]
    SessionExpired { code: Option<i64>, message: String },

    #[error("authentication required: {0}")]
    AuthRequired(String),

    #[error("channel not found: {0}")]
    ChannelNotFound(String),

    #[error("account not configured: {0}")]
    AccountNotFound(String),

    #[error("workspace path rejected: {0}")]
    InvalidWorkspace(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("transport error: {0}")]
    Transport(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub type ImResult<T> = Result<T, ImError>;
