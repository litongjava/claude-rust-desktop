//! QQ channel over the QQ Open Platform bot gateway.
//!
//! - Login: scan a QR code with mobile QQ (`q.qq.com` bind task, which creates
//!   a bot and returns its AppID and an AES-256-GCM encrypted AppSecret), or
//!   pass an existing bot's AppID / AppSecret.
//! - Inbound: the gateway WebSocket (`/gateway`) with the group-and-C2C intent
//!   delivers `C2C_MESSAGE_CREATE` (private chat) and
//!   `GROUP_AT_MESSAGE_CREATE` (an @ of the bot in a group).
//! - Outbound: `/v2/users/{openid}/messages` and
//!   `/v2/groups/{group_openid}/messages`. Replies quote the inbound `msg_id`
//!   (passive replies, a few per message inside a time window); without one
//!   the platform's small active-message quota applies.
//!
//! Chat ids are `user:{openid}` for private chats and `group:{group_openid}`
//! for groups.

use crate::channel::{
    AuthState, ButtonMode, ChannelCapabilities, ChannelStatus, ChatTarget, DeliveryReceipt,
    ImChannel, InboundEvent, InboundMessage, LoginSession, OutboundMessage, StreamMode,
};
use crate::channels::wechat::render_qr_svg;
use crate::state::{AccountRecord, ImStateStore, PendingNotification};
use crate::{ImError, ImResult};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use async_trait::async_trait;
use base64::Engine as _;
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

pub const QQ_API_BASE: &str = "https://api.sgroup.qq.com";
pub const QQ_TOKEN_URL: &str = "https://bots.qq.com/app/getAppAccessToken";
pub const QQ_BIND_BASE: &str = "https://q.qq.com";
/// Group and C2C messages (`1 << 25`).
const INTENT_GROUP_AND_C2C: u64 = 1 << 25;
/// Replies the platform accepts for one inbound private message.
pub const C2C_PASSIVE_REPLIES: u32 = 4;
/// Replies the platform accepts for one inbound group @-message.
pub const GROUP_PASSIVE_REPLIES: u32 = 5;
/// The platform's refusal of a Markdown message (the bot lacks Markdown
/// permission); the same content is then sent as plain text.
const MARKDOWN_REFUSED: i64 = 40_034_090;
const C2C_REPLY_WINDOW: Duration = Duration::from_secs(60 * 60);
const GROUP_REPLY_WINDOW: Duration = Duration::from_secs(5 * 60);
const BIND_POLL_INTERVAL: Duration = Duration::from_secs(2);
const BIND_TIMEOUT: Duration = Duration::from_secs(8 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QqAccount {
    /// The bot's AppID.
    pub account_id: String,
    pub app_secret: String,
    /// The openid of the QQ user who bound the bot by QR code; the default
    /// target of proactive notifications.
    #[serde(default)]
    pub owner_openid: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    User,
    Group,
}

/// Splits `user:{openid}` / `group:{openid}`; a bare id is a private chat.
fn parse_chat_id(chat_id: &str) -> (Scope, &str) {
    if let Some(id) = chat_id.strip_prefix("group:") {
        (Scope::Group, id)
    } else {
        (
            Scope::User,
            chat_id.strip_prefix("user:").unwrap_or(chat_id),
        )
    }
}

struct ReplyWindow {
    msg_id: String,
    received: Instant,
    used: u32,
    scope: Scope,
}

impl ReplyWindow {
    fn open(&self) -> bool {
        let (replies, window) = match self.scope {
            Scope::User => (C2C_PASSIVE_REPLIES, C2C_REPLY_WINDOW),
            Scope::Group => (GROUP_PASSIVE_REPLIES, GROUP_REPLY_WINDOW),
        };
        self.used < replies && self.received.elapsed() < window
    }
}

#[derive(Clone)]
struct Endpoints {
    api_base: String,
    token_url: String,
    bind_base: String,
}

pub struct QqChannel {
    client: reqwest::Client,
    state: Arc<ImStateStore>,
    endpoints: Endpoints,
    tokens: Arc<Mutex<HashMap<String, (String, Instant)>>>,
    /// The latest inbound message per `(account, chat)`, whose `msg_id` the
    /// next replies quote.
    windows: Arc<Mutex<HashMap<(String, String), ReplyWindow>>>,
    auth_state: RwLock<AuthState>,
}

impl QqChannel {
    pub fn new(state: Arc<ImStateStore>) -> ImResult<Self> {
        Self::with_endpoints(state, QQ_API_BASE, QQ_TOKEN_URL, QQ_BIND_BASE)
    }

    /// Point the platform endpoints elsewhere (tests use a local server).
    pub fn with_endpoints(
        state: Arc<ImStateStore>,
        api_base: impl Into<String>,
        token_url: impl Into<String>,
        bind_base: impl Into<String>,
    ) -> ImResult<Self> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| ImError::Transport(format!("reqwest build failed: {e}")))?;
        Ok(Self {
            client,
            state,
            endpoints: Endpoints {
                api_base: api_base.into().trim_end_matches('/').to_string(),
                token_url: token_url.into(),
                bind_base: bind_base.into().trim_end_matches('/').to_string(),
            },
            tokens: Arc::default(),
            windows: Arc::default(),
            auth_state: RwLock::new(AuthState::Disconnected { reason: None }),
        })
    }

    /// Validates an existing bot's AppID / AppSecret and saves the account.
    pub async fn login(
        &self,
        app_id: &str,
        app_secret: &str,
        name: Option<&str>,
    ) -> ImResult<AccountRecord> {
        save_account(
            &self.client,
            &self.endpoints,
            &self.state,
            app_id,
            app_secret,
            None,
            name,
        )
        .await
    }

    async fn load_all_accounts(&self) -> Vec<QqAccount> {
        self.state
            .list_channel_accounts("qq")
            .await
            .into_iter()
            .filter_map(|r| serde_json::from_value::<QqAccount>(r.data).ok())
            .collect()
    }

    async fn load_account(&self, account_id: &str) -> ImResult<QqAccount> {
        let rec = self
            .state
            .get_account("qq", account_id)
            .await
            .ok_or_else(|| {
                ImError::AccountNotFound(format!("qq account '{account_id}' not found"))
            })?;
        serde_json::from_value::<QqAccount>(rec.data)
            .map_err(|e| ImError::Protocol(format!("corrupt qq account: {e}")))
    }

    async fn token(&self, account: &QqAccount) -> ImResult<String> {
        cached_token(&self.client, &self.endpoints, &self.tokens, account).await
    }

    async fn post_message(
        &self,
        account: &QqAccount,
        scope: Scope,
        id: &str,
        body: &Value,
    ) -> Result<Value, QqSendError> {
        let token = self.token(account).await.map_err(QqSendError::Other)?;
        let path = match scope {
            Scope::User => format!("/v2/users/{id}/messages"),
            Scope::Group => format!("/v2/groups/{id}/messages"),
        };
        let response = self
            .client
            .post(format!("{}{path}", self.endpoints.api_base))
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(15))
            .json(body)
            .send()
            .await
            .map_err(|e| QqSendError::Other(ImError::Transport(format!("qq send failed: {e}"))))?;
        let status = response.status();
        let value: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success()
            && value
                .get("code")
                .is_none_or(|code| code.as_i64() == Some(0))
        {
            return Ok(value);
        }
        Err(QqSendError::Refused {
            code: value["code"].as_i64(),
            message: format!(
                "qq send refused (HTTP {status}): {} {}",
                value["code"],
                value["message"].as_str().unwrap_or("")
            ),
        })
    }

    /// Sends as Markdown, or as plain text when the bot may not send Markdown.
    async fn post_text(&self, account: &QqAccount, scope: Scope, id: &str, text: &str, reply: Option<(&str, u32)>) -> Result<Value, QqSendError> {
        let mut body = json!({ "markdown": { "content": text }, "msg_type": 2 });
        if let Some((msg_id, seq)) = reply {
            body["msg_id"] = json!(msg_id);
            body["msg_seq"] = json!(seq);
        }
        match self.post_message(account, scope, id, &body).await {
            Err(QqSendError::Refused { code: Some(MARKDOWN_REFUSED), .. }) => {
                let mut plain = body;
                plain["msg_type"] = json!(0);
                plain["content"] = json!(text);
                plain.as_object_mut().map(|o| o.remove("markdown"));
                self.post_message(account, scope, id, &plain).await
            }
            other => other,
        }
    }
}

enum QqSendError {
    /// The platform answered with a refusal.
    Refused { code: Option<i64>, message: String },
    Other(ImError),
}

impl From<QqSendError> for ImError {
    fn from(err: QqSendError) -> Self {
        match err {
            QqSendError::Refused { message, .. } => ImError::Protocol(message),
            QqSendError::Other(err) => err,
        }
    }
}

async fn cached_token(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    tokens: &Mutex<HashMap<String, (String, Instant)>>,
    account: &QqAccount,
) -> ImResult<String> {
    if let Some((token, expires)) = tokens.lock().await.get(&account.account_id) {
        if Instant::now() < *expires {
            return Ok(token.clone());
        }
    }
    let (token, lifetime) =
        request_token(client, endpoints, &account.account_id, &account.app_secret).await?;
    // Refresh a minute early so a request never carries an expiring token.
    let expires = Instant::now() + lifetime.saturating_sub(Duration::from_secs(60));
    tokens
        .lock()
        .await
        .insert(account.account_id.clone(), (token.clone(), expires));
    Ok(token)
}

async fn request_token(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    app_id: &str,
    app_secret: &str,
) -> ImResult<(String, Duration)> {
    let value: Value = client
        .post(&endpoints.token_url)
        .timeout(Duration::from_secs(15))
        .json(&json!({ "appId": app_id, "clientSecret": app_secret }))
        .send()
        .await
        .map_err(|e| ImError::Transport(format!("qq token request failed: {e}")))?
        .json()
        .await
        .map_err(|e| ImError::Protocol(format!("qq token decode failed: {e}")))?;
    let Some(token) = value["access_token"].as_str().filter(|s| !s.is_empty()) else {
        return Err(ImError::AuthRequired(format!(
            "qq token refused: {}",
            value["message"]
                .as_str()
                .unwrap_or("check the AppID and AppSecret")
        )));
    };
    let seconds = value["expires_in"]
        .as_u64()
        .or_else(|| value["expires_in"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(7200);
    Ok((token.to_string(), Duration::from_secs(seconds)))
}

async fn save_account(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    state: &ImStateStore,
    app_id: &str,
    app_secret: &str,
    owner_openid: Option<String>,
    name: Option<&str>,
) -> ImResult<AccountRecord> {
    let app_id = app_id.trim();
    let app_secret = app_secret.trim();
    if app_id.is_empty() || app_secret.is_empty() {
        return Err(ImError::AuthRequired(
            "qq needs both the AppID and the AppSecret".into(),
        ));
    }
    request_token(client, endpoints, app_id, app_secret).await?;
    let account = QqAccount {
        account_id: app_id.to_string(),
        app_secret: app_secret.to_string(),
        owner_openid,
    };
    let record = AccountRecord {
        channel_id: "qq".into(),
        account_id: app_id.to_string(),
        display_name: Some(
            name.map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(app_id)
                .to_string(),
        ),
        data: serde_json::to_value(&account).map_err(anyhow::Error::from)?,
        updated_at: Utc::now(),
    };
    state.save_account(record.clone()).await?;
    Ok(record)
}

/// Decrypts the bind result's AppSecret: base64 of `nonce(12) || ciphertext || tag(16)`
/// under the base64 32-byte key this client generated for the bind task.
pub fn decrypt_bind_secret(encrypted: &str, key: &str) -> ImResult<String> {
    let engine = base64::engine::general_purpose::STANDARD;
    let key = engine
        .decode(key)
        .map_err(|e| ImError::Protocol(format!("bind key: {e}")))?;
    let data = engine
        .decode(encrypted)
        .map_err(|e| ImError::Protocol(format!("bind secret: {e}")))?;
    if key.len() != 32 || data.len() < 12 + 16 {
        return Err(ImError::Protocol(
            "bind secret has an unexpected length".into(),
        ));
    }
    let cipher =
        Aes256Gcm::new_from_slice(&key).map_err(|e| ImError::Protocol(format!("bind key: {e}")))?;
    let plain = cipher
        .decrypt(Nonce::from_slice(&data[..12]), &data[12..])
        .map_err(|_| ImError::Protocol("bind secret failed to decrypt".into()))?;
    String::from_utf8(plain).map_err(|e| ImError::Protocol(format!("bind secret: {e}")))
}

async fn bind_request(client: &reqwest::Client, url: &str, body: &Value) -> ImResult<Value> {
    let value: Value = client
        .post(url)
        .timeout(Duration::from_secs(10))
        .json(body)
        .send()
        .await
        .map_err(|e| ImError::Transport(format!("qq bind request failed: {e}")))?
        .json()
        .await
        .map_err(|e| ImError::Protocol(format!("qq bind decode failed: {e}")))?;
    if value["retcode"].as_i64() != Some(0) {
        return Err(ImError::Protocol(format!(
            "qq bind refused: {}",
            value["msg"].as_str().unwrap_or("unknown error")
        )));
    }
    Ok(value["data"].clone())
}

/// One QR bind: create the task, show its page as a QR code, poll until the
/// user finishes on mobile QQ. Expired codes are replaced up to three times.
async fn run_bind(
    client: reqwest::Client,
    endpoints: Endpoints,
    state: Arc<ImStateStore>,
    events: mpsc::Sender<AuthState>,
    cancel: CancellationToken,
) -> ImResult<()> {
    let deadline = Instant::now() + BIND_TIMEOUT;
    let engine = base64::engine::general_purpose::STANDARD;
    for _ in 0..4 {
        let key = engine.encode(rand::random::<[u8; 32]>());
        let task = bind_request(
            &client,
            &format!("{}/lite/create_bind_task", endpoints.bind_base),
            &json!({ "key": key }),
        )
        .await?;
        let task_id = task["task_id"]
            .as_str()
            .map(str::to_string)
            .or_else(|| task["task_id"].as_i64().map(|n| n.to_string()))
            .ok_or_else(|| ImError::Protocol("qq bind task has no task_id".into()))?;
        let url = format!(
            "{}/qqbot/openclaw/connect.html?task_id={task_id}&source=deepseek-code&_wv=2",
            endpoints.bind_base
        );
        let _ = events
            .send(AuthState::QrReady {
                qr_svg: render_qr_svg(&url),
                qr_content: url,
            })
            .await;
        loop {
            if Instant::now() > deadline {
                return Err(ImError::Protocol("QR login timed out".into()));
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(ImError::Protocol("QR login cancelled".into())),
                _ = tokio::time::sleep(BIND_POLL_INTERVAL) => {}
            }
            let Ok(result) = bind_request(
                &client,
                &format!("{}/lite/poll_bind_result", endpoints.bind_base),
                &json!({ "task_id": task_id }),
            )
            .await
            else {
                continue;
            };
            match result["status"].as_i64() {
                Some(2) => {
                    let app_id = match &result["bot_appid"] {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let secret = decrypt_bind_secret(
                        result["bot_encrypt_secret"].as_str().unwrap_or_default(),
                        &key,
                    )?;
                    let owner = result["user_openid"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let record =
                        save_account(&client, &endpoints, &state, &app_id, &secret, owner, None)
                            .await?;
                    let _ = events
                        .send(AuthState::Connected {
                            account_id: record.account_id,
                            display_name: record.display_name,
                        })
                        .await;
                    return Ok(());
                }
                Some(3) => break,
                _ => {}
            }
        }
    }
    Err(ImError::Protocol(
        "the QR code expired too many times".into(),
    ))
}

/// The hub message for one gateway dispatch, or `None` for other events.
pub fn parse_dispatch(event_type: &str, data: &Value, account_id: &str) -> Option<InboundMessage> {
    let (chat_id, sender_id, is_group) = match event_type {
        "C2C_MESSAGE_CREATE" => {
            let openid = data.pointer("/author/user_openid")?.as_str()?;
            (format!("user:{openid}"), openid.to_string(), false)
        }
        "GROUP_AT_MESSAGE_CREATE" => {
            let group = data["group_openid"].as_str()?;
            let member = data
                .pointer("/author/member_openid")
                .and_then(Value::as_str)
                .unwrap_or_default();
            (format!("group:{group}"), member.to_string(), true)
        }
        _ => return None,
    };
    let text = data["content"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    if text.is_empty() {
        return None;
    }
    Some(InboundMessage {
        message_id: data["id"].as_str()?.to_string(),
        target: ChatTarget {
            channel_id: "qq".into(),
            account_id: account_id.to_string(),
            chat_id,
            thread_id: None,
        },
        sender_id,
        sender_name: None,
        text,
        attachments: vec![],
        quote_message_id: None,
        quote_text: None,
        timestamp: Utc::now(),
        is_group,
        mentioned_bot: true,
    })
}

struct Gateway {
    client: reqwest::Client,
    endpoints: Endpoints,
    tokens: Arc<Mutex<HashMap<String, (String, Instant)>>>,
    windows: Arc<Mutex<HashMap<(String, String), ReplyWindow>>>,
    account: QqAccount,
    tx: mpsc::Sender<InboundEvent>,
}

impl Gateway {
    async fn run(self, cancel: CancellationToken) {
        let mut backoff = Duration::from_secs(2);
        while !cancel.is_cancelled() {
            match self.connect_once(&cancel).await {
                Ok(()) => backoff = Duration::from_secs(1),
                Err(err) => {
                    tracing::warn!(module = "IM_QQ", account = %self.account.account_id, "Gateway connection failed: {err}");
                    if matches!(err, ImError::AuthRequired(_)) {
                        self.tokens.lock().await.remove(&self.account.account_id);
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
        }
    }

    async fn connect_once(&self, cancel: &CancellationToken) -> ImResult<()> {
        let token =
            cached_token(&self.client, &self.endpoints, &self.tokens, &self.account).await?;
        let gateway: Value = self
            .client
            .get(format!("{}/gateway", self.endpoints.api_base))
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("qq gateway lookup failed: {e}")))?
            .json()
            .await
            .map_err(|e| ImError::Protocol(format!("qq gateway decode failed: {e}")))?;
        let url = gateway["url"].as_str().ok_or_else(|| {
            ImError::AuthRequired(format!("qq gateway lookup refused: {gateway}"))
        })?;
        let (mut ws, _) = tokio::time::timeout(Duration::from_secs(20), connect_async(url))
            .await
            .map_err(|_| ImError::Transport("qq gateway connect timed out".into()))?
            .map_err(|e| ImError::Transport(format!("qq gateway connect failed: {e}")))?;

        let mut heartbeat: Option<tokio::time::Interval> = None;
        let mut last_seq = Value::Null;
        loop {
            let tick = async {
                match heartbeat.as_mut() {
                    Some(interval) => {
                        interval.tick().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            let frame = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = ws.close(None).await;
                    return Ok(());
                }
                _ = tick => {
                    ws.send(Message::Text(json!({ "op": 1, "d": last_seq }).to_string()))
                        .await
                        .map_err(|e| ImError::Transport(format!("qq heartbeat failed: {e}")))?;
                    continue;
                }
                frame = tokio::time::timeout(Duration::from_secs(180), ws.next()) => frame,
            };
            let text = match frame {
                Err(_) => return Err(ImError::Transport("qq gateway went silent".into())),
                Ok(None) => return Ok(()),
                Ok(Some(Err(e))) => {
                    return Err(ImError::Transport(format!("qq gateway read failed: {e}")))
                }
                Ok(Some(Ok(Message::Text(text)))) => text,
                Ok(Some(Ok(Message::Ping(payload)))) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                    continue;
                }
                Ok(Some(Ok(Message::Close(frame)))) => {
                    let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(0);
                    // 4004 is an invalid token; anything else reconnects.
                    if code == 4004 {
                        return Err(ImError::AuthRequired(
                            "qq gateway rejected the token".into(),
                        ));
                    }
                    return Ok(());
                }
                Ok(Some(Ok(_))) => continue,
            };
            let Ok(payload) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if !payload["s"].is_null() {
                last_seq = payload["s"].clone();
            }
            match payload["op"].as_i64() {
                Some(10) => {
                    let millis = payload
                        .pointer("/d/heartbeat_interval")
                        .and_then(Value::as_u64)
                        .unwrap_or(41_250);
                    let period = Duration::from_millis(millis.max(1_000));
                    heartbeat = Some(tokio::time::interval_at(
                        tokio::time::Instant::now() + period,
                        period,
                    ));
                    let identify = json!({
                        "op": 2,
                        "d": {
                            "token": format!("QQBot {token}"),
                            "intents": INTENT_GROUP_AND_C2C,
                            "shard": [0, 1],
                            "properties": {},
                        },
                    });
                    ws.send(Message::Text(identify.to_string()))
                        .await
                        .map_err(|e| ImError::Transport(format!("qq identify failed: {e}")))?;
                }
                Some(0) => {
                    let event_type = payload["t"].as_str().unwrap_or_default();
                    if event_type == "READY" {
                        println!(
                            "[IM QQ] Gateway ready for account_id={}",
                            self.account.account_id
                        );
                        continue;
                    }
                    if let Some(message) =
                        parse_dispatch(event_type, &payload["d"], &self.account.account_id)
                    {
                        let (scope, _) = parse_chat_id(&message.target.chat_id);
                        self.windows.lock().await.insert(
                            (
                                self.account.account_id.clone(),
                                message.target.chat_id.clone(),
                            ),
                            ReplyWindow {
                                msg_id: message.message_id.clone(),
                                received: Instant::now(),
                                used: 0,
                                scope,
                            },
                        );
                        let _ = self.tx.send(InboundEvent::Message(message)).await;
                    }
                }
                Some(7) => return Ok(()),
                Some(9) => {
                    return Err(ImError::Protocol(
                        "qq gateway invalidated the session".into(),
                    ))
                }
                _ => {}
            }
        }
    }
}

#[async_trait]
impl ImChannel for QqChannel {
    fn id(&self) -> &'static str {
        "qq"
    }

    fn display_name(&self) -> &'static str {
        "QQ"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            stream_mode: StreamMode::None,
            buttons: ButtonMode::None,
            supports_typing: false,
            supports_media_send: false,
            supports_quote: false,
            supports_qr_login: true,
            max_text_chars: 4_000,
            max_file_bytes: 0,
            reply_window_quota: Some(C2C_PASSIVE_REPLIES),
        }
    }

    fn format_final_reply(&self, text: &str, limit: usize) -> Option<Vec<OutboundMessage>> {
        Some(crate::channels::feishu::markdown::split_reply(text, limit))
    }

    async fn status(&self) -> ChannelStatus {
        let accounts = self.state.list_channel_accounts("qq").await;
        let state = self.auth_state.read().await.clone();
        ChannelStatus {
            channel_id: "qq".into(),
            display_name: "QQ".into(),
            connected: matches!(state, AuthState::Connected { .. }),
            state,
            capabilities: self.capabilities(),
            active_account_id: accounts.first().map(|a| a.account_id.clone()),
        }
    }

    async fn start(
        &self,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()> {
        let mut active: HashMap<String, (String, CancellationToken)> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let _ = self.state.sync_accounts_from_disk().await;
        loop {
            let accounts = self.load_all_accounts().await;
            active.retain(|id, (_, token)| {
                let keep = accounts.iter().any(|a| &a.account_id == id);
                if !keep {
                    token.cancel();
                }
                keep
            });
            let mut spawned_any = false;
            for account in &accounts {
                let needs = match active.get(&account.account_id) {
                    None => true,
                    Some((secret, token)) => secret != &account.app_secret || token.is_cancelled(),
                };
                if !needs {
                    continue;
                }
                if let Some((_, old)) = active.remove(&account.account_id) {
                    old.cancel();
                }
                self.tokens.lock().await.remove(&account.account_id);
                let child = cancel.child_token();
                active.insert(
                    account.account_id.clone(),
                    (account.app_secret.clone(), child.clone()),
                );
                let gateway = Gateway {
                    client: self.client.clone(),
                    endpoints: self.endpoints.clone(),
                    tokens: self.tokens.clone(),
                    windows: self.windows.clone(),
                    account: account.clone(),
                    tx: tx.clone(),
                };
                tokio::spawn(gateway.run(child));
                spawned_any = true;
            }
            if spawned_any {
                let connected = AuthState::Connected {
                    account_id: accounts[0].account_id.clone(),
                    display_name: None,
                };
                *self.auth_state.write().await = connected.clone();
                let _ = tx
                    .send(InboundEvent::AuthStateChanged {
                        channel_id: "qq".into(),
                        state: connected,
                    })
                    .await;
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tick.tick() => {
                    let _ = self.state.sync_accounts_from_disk().await;
                }
            }
        }
        for (_, (_, token)) in active.drain() {
            token.cancel();
        }
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        let account = self.load_account(&target.account_id).await?;
        let (scope, id) = parse_chat_id(&target.chat_id);
        let mut text = msg.text.trim().to_string();
        if text.is_empty() {
            if msg.attachments.is_empty() {
                return Err(ImError::Protocol("qq: empty message".into()));
            }
            text = msg
                .attachments
                .iter()
                .map(|a| a.filename.clone())
                .collect::<Vec<_>>()
                .join(", ");
        }
        let key = (target.account_id.clone(), target.chat_id.clone());
        let passive = {
            let mut windows = self.windows.lock().await;
            match windows.get_mut(&key) {
                Some(window) if window.open() => {
                    window.used += 1;
                    Some((window.msg_id.clone(), window.used))
                }
                _ => None,
            }
        };
        if passive.is_none() && !msg.proactive {
            // The replies to this message are used up: keep the rest of the
            // answer until the user writes again, when the hub sends it on.
            self.state
                .enqueue_pending_notification(PendingNotification {
                    id: uuid::Uuid::new_v4().to_string(),
                    target: target.clone(),
                    text,
                    file_path: None,
                    created_at: Utc::now(),
                })
                .await?;
            return Ok(DeliveryReceipt { message_id: format!("queued-{}", uuid::Uuid::new_v4()), sent_at: Utc::now() });
        }
        let reply = passive.as_ref().map(|(msg_id, seq)| (msg_id.as_str(), *seq));
        let response = match self.post_text(&account, scope, id, &text, reply).await {
            Ok(response) => response,
            // A proactive message without a reply to quote meets the
            // platform's small active quota; its caller queues a refusal.
            Err(QqSendError::Refused { message, .. }) if passive.is_none() => {
                return Err(ImError::ReplyWindowClosed(message))
            }
            Err(err) => return Err(err.into()),
        };
        Ok(DeliveryReceipt {
            message_id: response["id"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            sent_at: Utc::now(),
        })
    }

    async fn start_login(&self) -> ImResult<LoginSession> {
        let (events_tx, events) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        let (client, endpoints, state, task_cancel) = (
            self.client.clone(),
            self.endpoints.clone(),
            self.state.clone(),
            cancel.clone(),
        );
        tokio::spawn(async move {
            if let Err(err) =
                run_bind(client, endpoints, state, events_tx.clone(), task_cancel).await
            {
                let _ = events_tx
                    .send(AuthState::Error {
                        message: err.to_string(),
                    })
                    .await;
            }
        });
        Ok(LoginSession {
            session_id: uuid::Uuid::new_v4().to_string(),
            events,
            verify_tx: None,
            cancel,
        })
    }

    async fn disconnect(&self) -> ImResult<()> {
        for account in self.state.list_channel_accounts("qq").await {
            let _ = self.state.remove_account("qq", &account.account_id).await;
        }
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }
}

#[cfg(test)]
#[path = "qq_tests.rs"]
mod tests;
