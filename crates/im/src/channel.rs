//! Standard IM channel trait, capability matrix, and wire-agnostic message types.

use crate::{ImError, ImResult};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// How a channel supports streaming assistant replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMode {
    /// Channel cannot edit sent messages (e.g. WeChat iLink). The hub settles
    /// the turn and sends the final reply while refreshing typing indicators.
    #[default]
    None,
    /// Channel supports editing a previously sent text message (e.g. Telegram).
    EditInPlace,
    /// Channel supports patching an interactive card (e.g. Feishu / Lark).
    CardPatch,
}

/// How a channel supports interactive approval/question buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonMode {
    /// No native buttons (e.g. WeChat iLink). The hub renders numbered text
    /// prompts and parses user replies via [`crate::interactions`].
    #[default]
    None,
    /// Native button callbacks (e.g. Feishu card actions, Telegram inline keyboards).
    NativeCallback,
}

/// Static capability declaration for an [`ImChannel`].
///
/// The shared [`crate::hub::ImHub`] uses these capabilities to degrade
/// gracefully (cards → numbered text, streaming edit → final message, long text
/// → `.md` attachment or chunked text) without channel-specific branches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelCapabilities {
    pub stream_mode: StreamMode,
    pub buttons: ButtonMode,
    pub supports_typing: bool,
    pub supports_media_send: bool,
    pub supports_quote: bool,
    pub supports_qr_login: bool,
    pub max_text_chars: usize,
    pub max_file_bytes: u64,
    /// Optional per-reply-window outbound message quota (WeChat iLink = `Some(10)`).
    pub reply_window_quota: Option<u32>,
}

impl Default for ChannelCapabilities {
    fn default() -> Self {
        Self {
            stream_mode: StreamMode::None,
            buttons: ButtonMode::None,
            supports_typing: false,
            supports_media_send: false,
            supports_quote: false,
            supports_qr_login: false,
            max_text_chars: 4000,
            max_file_bytes: 20 * 1024 * 1024,
            reply_window_quota: None,
        }
    }
}

/// Logical destination of an outbound message or source of an inbound message.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChatTarget {
    pub channel_id: String,
    pub account_id: String,
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

impl ChatTarget {
    /// Stable conversation binding key `(channel, account, chat, thread)`.
    pub fn conversation_key(&self) -> String {
        match &self.thread_id {
            Some(thread) if !thread.is_empty() => {
                format!("{}:{}:{}:{}", self.channel_id, self.account_id, self.chat_id, thread)
            }
            _ => format!("{}:{}:{}", self.channel_id, self.account_id, self.chat_id),
        }
    }
}

/// Kind of media attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Video,
    Audio,
    File,
}

impl AttachmentKind {
    /// Classify a file path by its extension.
    pub fn from_path(path: &std::path::Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => Self::Image,
            "mp4" | "mov" | "mkv" | "webm" | "avi" => Self::Video,
            "mp3" | "wav" | "ogg" | "m4a" | "silk" | "amr" => Self::Audio,
            _ => Self::File,
        }
    }
}

/// An inbound or outbound file/media attachment stored on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub kind: AttachmentKind,
    pub path: PathBuf,
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

/// Normalized inbound message emitted by any [`ImChannel`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundMessage {
    pub message_id: String,
    pub target: ChatTarget,
    pub sender_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_text: Option<String>,
    pub timestamp: DateTime<Utc>,
    /// True if the message came from a group chat (hub applies @-mention rules).
    #[serde(default)]
    pub is_group: bool,
    /// True if the bot was explicitly mentioned or replied to in a group chat.
    #[serde(default)]
    pub mentioned_bot: bool,
}

/// Native button callback event (for channels with `ButtonMode::NativeCallback`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardActionEvent {
    pub action_id: String,
    pub target: ChatTarget,
    pub sender_id: String,
    pub callback_data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// Channel authentication / lifecycle state update.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AuthState {
    Disconnected { reason: Option<String> },
    Connecting,
    QrReady { qr_content: String, qr_svg: Option<String> },
    QrScanned,
    VerifyCodeRequired,
    Connected { account_id: String, display_name: Option<String> },
    TokenExpired { account_id: String, message: String },
    Error { message: String },
}

/// All events an [`ImChannel`] can push up to [`crate::hub::ImHub`].
#[derive(Debug, Clone)]
pub enum InboundEvent {
    Message(InboundMessage),
    CardAction(CardActionEvent),
    AuthStateChanged {
        channel_id: String,
        state: AuthState,
    },
}

/// Interactive button definition for native-card channels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionButton {
    pub label: String,
    pub callback_data: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub danger: bool,
}

/// Outbound message payload sent through [`ImChannel::send`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutboundMessage {
    #[serde(default)]
    pub text: String,
    /// Set by the channel's final-reply formatter, not by notification callers.
    #[serde(skip)]
    pub markdown: bool,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub buttons: Vec<ActionButton>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    /// True when this send is a proactive notification (not a direct reply to a
    /// user turn). Channels with reply-window quotas may reject with
    /// [`ImError::ReplyWindowClosed`].
    #[serde(default)]
    pub proactive: bool,
}

impl OutboundMessage {
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            text: s.into(),
            ..Default::default()
        }
    }

    pub fn attachment(attachment: Attachment, caption: Option<String>) -> Self {
        Self {
            text: caption.unwrap_or_default(),
            attachments: vec![attachment],
            ..Default::default()
        }
    }
}

/// Receipt returned by a channel upon successful outbound delivery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    pub message_id: String,
    pub sent_at: DateTime<Utc>,
}

/// Status snapshot of a channel reported to Desktop UI and CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelStatus {
    pub channel_id: String,
    pub display_name: String,
    pub connected: bool,
    pub state: AuthState,
    pub capabilities: ChannelCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_account_id: Option<String>,
}

/// Streaming QR/interactive login session handle returned by [`ImChannel::start_login`].
pub struct LoginSession {
    pub session_id: String,
    pub events: mpsc::Receiver<AuthState>,
    pub verify_tx: Option<mpsc::Sender<String>>,
    pub cancel: CancellationToken,
}

/// Standard contract for every built-in IM channel in `deepseek-code`.
#[async_trait]
pub trait ImChannel: Send + Sync {
    /// Stable lowercase identifier, e.g. `"wechat"`, `"feishu"`, `"lark"`, `"dingtalk"`, `"telegram"`.
    fn id(&self) -> &'static str;

    /// Human-readable display name.
    fn display_name(&self) -> &'static str;

    /// Static capability matrix used by [`crate::hub::ImHub`] for rendering and degradation.
    fn capabilities(&self) -> ChannelCapabilities;

    /// Optionally render a completed, non-streaming model reply instead of generic text delivery.
    fn format_final_reply(&self, _text: &str, _limit: usize) -> Option<Vec<OutboundMessage>> {
        None
    }

    /// Current connection / auth status.
    async fn status(&self) -> ChannelStatus;

    /// Run the inbound receive loop until `cancel` is triggered.
    async fn start(
        &self,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()>;

    /// Send an outbound message (text, media, and/or interactive buttons).
    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt>;

    /// Edit a previously sent message (optional; default returns `Unsupported`).
    async fn edit(
        &self,
        _target: &ChatTarget,
        _receipt: &DeliveryReceipt,
        _msg: OutboundMessage,
    ) -> ImResult<()> {
        Err(ImError::Unsupported)
    }

    /// Show or clear a typing indicator (optional; default no-op).
    async fn set_typing(&self, _target: &ChatTarget, _active: bool) -> ImResult<()> {
        Ok(())
    }

    /// Start an interactive QR login flow (optional; default returns `Unsupported`).
    async fn start_login(&self) -> ImResult<LoginSession> {
        Err(ImError::Unsupported)
    }

    /// Disconnect / log out the active account (optional; default no-op).
    async fn disconnect(&self) -> ImResult<()> {
        Ok(())
    }
}
