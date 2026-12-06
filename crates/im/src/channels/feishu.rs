//! Built-in Feishu (`open.feishu.cn`) & Lark (`open.larksuite.com`) [`ImChannel`].
//!
//! Both share the identical Open Platform REST API; only the base domain and
//! `channel_id` (`"feishu"` vs `"lark"`) differ.

use crate::channel::{
    AuthState, ButtonMode, ChannelCapabilities, ChannelStatus, ChatTarget, DeliveryReceipt,
    ImChannel, InboundEvent, InboundMessage, OutboundMessage, StreamMode,
};
use crate::state::{AccountRecord, ImStateStore};
use crate::{ImError, ImResult};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod login_tests;
mod long_connection;
pub(crate) mod markdown;
#[cfg(test)]
mod reply_tests;

pub const FEISHU_API_BASE: &str = "https://open.feishu.cn/open-apis";
pub const LARK_API_BASE: &str = "https://open.larksuite.com/open-apis";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuAccount {
    pub app_id: String,
    pub app_secret: String,
    #[serde(default)]
    pub verification_token: Option<String>,
}

struct CachedToken {
    token: String,
    expires_at: Instant,
}

pub struct FeishuChannel {
    channel_id: &'static str,
    display_name: &'static str,
    api_base: String,
    client: reqwest::Client,
    state: Arc<ImStateStore>,
    tokens: Mutex<HashMap<String, CachedToken>>,
    auth_state: RwLock<AuthState>,
    long_connection: bool,
}

impl FeishuChannel {
    pub fn feishu(state: Arc<ImStateStore>) -> ImResult<Self> {
        Self::new("feishu", "飞书 (Feishu)", FEISHU_API_BASE, state)
    }

    pub fn lark(state: Arc<ImStateStore>) -> ImResult<Self> {
        Self::new("lark", "Lark", LARK_API_BASE, state)
    }

    fn new(
        channel_id: &'static str,
        display_name: &'static str,
        api_base: &str,
        state: Arc<ImStateStore>,
    ) -> ImResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| ImError::Transport(format!("reqwest build failed: {e}")))?;
        Ok(Self {
            channel_id,
            display_name,
            api_base: api_base.to_owned(),
            client,
            state,
            tokens: Mutex::new(HashMap::new()),
            auth_state: RwLock::new(AuthState::Disconnected { reason: None }),
            long_connection: false,
        })
    }

    /// Receive events over an outbound WebSocket instead of the Desktop webhook.
    pub fn with_long_connection(mut self) -> Self {
        self.long_connection = true;
        self
    }

    async fn load_account(&self, account_id: &str) -> ImResult<FeishuAccount> {
        let rec = self
            .state
            .get_account(self.channel_id, account_id)
            .await
            .ok_or_else(|| {
                ImError::AccountNotFound(format!(
                    "{} account '{account_id}' not found",
                    self.channel_id
                ))
            })?;
        serde_json::from_value::<FeishuAccount>(rec.data)
            .map_err(|e| ImError::Protocol(format!("corrupt {} account: {e}", self.channel_id)))
    }

    async fn tenant_access_token(&self, account: &FeishuAccount) -> ImResult<String> {
        if let Some(cached) = self.tokens.lock().await.get(&account.app_id) {
            if Instant::now() < cached.expires_at {
                return Ok(cached.token.clone());
            }
        }
        let cached = self.request_token(account).await?;
        let token = cached.token.clone();
        self.tokens
            .lock()
            .await
            .insert(account.app_id.clone(), cached);
        Ok(token)
    }

    /// Verify the supplied secret with the platform before replacing any saved account.
    pub async fn login(&self, account: FeishuAccount, name: Option<&str>) -> ImResult<()> {
        // A token cached for an earlier secret of the same app cannot validate this login.
        let token = self.request_token(&account).await?;
        let id = &account.app_id;
        let name = name.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(id);
        self.state
            .save_account(AccountRecord {
                channel_id: self.channel_id.into(),
                account_id: id.clone(),
                display_name: Some(name.into()),
                data: serde_json::to_value(&account).map_err(anyhow::Error::from)?,
                updated_at: Utc::now(),
            })
            .await?;
        self.tokens.lock().await.insert(id.clone(), token);
        Ok(())
    }

    async fn request_token(&self, account: &FeishuAccount) -> ImResult<CachedToken> {
        let url = format!("{}/auth/v3/tenant_access_token/internal", self.api_base);
        let response = self
            .client
            .post(&url)
            .json(&json!({
                "app_id": account.app_id,
                "app_secret": account.app_secret,
            }))
            .send()
            .await
            .map_err(|e| {
                ImError::Transport(format!("{} token request failed: {e}", self.channel_id))
            })?;
        let status = response.status();
        let resp: Value = response.json().await.map_err(|e| {
            ImError::Protocol(format!("{} token decode failed: {e}", self.channel_id))
        })?;

        let code = resp["code"].as_i64().ok_or_else(|| {
            ImError::Protocol(format!(
                "{} token response missing code (HTTP {status})",
                self.channel_id
            ))
        })?;
        if code != 0 {
            return Err(ImError::AuthRequired(format!(
                "{} token rejected (code={code}): {}",
                self.channel_id,
                resp["msg"]
                    .as_str()
                    .unwrap_or("unknown")
                    .replace(&account.app_secret, "[redacted]")
            )));
        }
        if !status.is_success() {
            return Err(ImError::Transport(format!(
                "{} token request: HTTP {status}",
                self.channel_id
            )));
        }
        let token = resp["tenant_access_token"]
            .as_str()
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| ImError::Protocol("missing tenant_access_token".into()))?
            .to_string();
        let expire_secs = resp["expire"].as_u64().unwrap_or(7200).saturating_sub(120);
        Ok(CachedToken {
            token,
            expires_at: Instant::now() + Duration::from_secs(expire_secs),
        })
    }

    /// Parse a Feishu/Lark `im.message.receive_v1` webhook event payload into a normalized [`InboundMessage`].
    pub fn parse_webhook_event(&self, account_id: &str, payload: &Value) -> Option<InboundMessage> {
        let event = payload.get("event").unwrap_or(payload);
        let message = event.get("message")?;
        let chat_id = message.get("chat_id")?.as_str()?.to_string();
        let message_id = message
            .get("message_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let raw_content = message
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let parsed: Value = serde_json::from_str(raw_content).unwrap_or_default();
        let text = parsed
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            return None;
        }
        let sender_id = event
            .pointer("/sender/sender_id/open_id")
            .or_else(|| event.pointer("/sender/sender_id/user_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let is_group = message.get("chat_type").and_then(|v| v.as_str()) == Some("group");
        let mentioned_bot = !is_group
            || message
                .get("mentions")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty());
        Some(InboundMessage {
            message_id: if message_id.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                message_id
            },
            target: ChatTarget {
                channel_id: self.channel_id.to_string(),
                account_id: account_id.to_string(),
                chat_id,
                thread_id: message
                    .get("root_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            },
            sender_id,
            sender_name: None,
            text,
            attachments: vec![],
            quote_message_id: message
                .get("parent_id")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            quote_text: None,
            timestamp: Utc::now(),
            is_group,
            mentioned_bot,
        })
    }
}

#[async_trait]
impl ImChannel for FeishuChannel {
    fn id(&self) -> &'static str {
        self.channel_id
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            // The CLI sends completed replies and doesn't subscribe to card actions.
            stream_mode: if self.long_connection {
                StreamMode::None
            } else {
                StreamMode::CardPatch
            },
            buttons: if self.long_connection {
                ButtonMode::None
            } else {
                ButtonMode::NativeCallback
            },
            supports_typing: false,
            supports_media_send: !self.long_connection,
            supports_quote: true,
            supports_qr_login: false,
            max_text_chars: 30_000,
            max_file_bytes: 30 * 1024 * 1024,
            reply_window_quota: None,
        }
    }

    fn format_final_reply(&self, text: &str, limit: usize) -> Option<Vec<OutboundMessage>> {
        self.long_connection
            .then(|| markdown::split_reply(text, limit))
    }

    async fn status(&self) -> ChannelStatus {
        let accounts = self.state.list_channel_accounts(self.channel_id).await;
        let state = self.auth_state.read().await.clone();
        ChannelStatus {
            channel_id: self.channel_id.to_string(),
            display_name: self.display_name.to_string(),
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
        let accounts = self.state.list_channel_accounts(self.channel_id).await;
        let Some(first) = accounts.first() else {
            return Err(ImError::AccountNotFound(format!(
                "no {} account configured",
                self.channel_id
            )));
        };
        if self.long_connection {
            return self.start_long_connections(accounts, tx, cancel).await;
        }
        let acc = self.load_account(&first.account_id).await?;
        // Validate credentials by fetching tenant_access_token on startup.
        let _ = self.tenant_access_token(&acc).await?;

        let connected = AuthState::Connected {
            account_id: acc.app_id.clone(),
            display_name: Some(format!("{} ({} app)", self.display_name, accounts.len())),
        };
        *self.auth_state.write().await = connected.clone();
        let _ = tx
            .send(InboundEvent::AuthStateChanged {
                channel_id: self.channel_id.to_string(),
                state: connected,
            })
            .await;

        cancel.cancelled().await;
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        let account = self.load_account(&target.account_id).await?;
        let token = self.tenant_access_token(&account).await?;

        let (msg_type, content) = if !msg.buttons.is_empty() {
            let actions: Vec<Value> = msg
                .buttons
                .iter()
                .map(|b| {
                    json!({
                        "tag": "button",
                        "text": { "tag": "plain_text", "content": b.label },
                        "type": if b.danger { "danger" } else if b.primary { "primary" } else { "default" },
                        "value": { "callback_data": b.callback_data },
                    })
                })
                .collect();
            let card = json!({
                "config": { "wide_screen_mode": true },
                "elements": [
                    { "tag": "markdown", "content": msg.text },
                    { "tag": "action", "actions": actions },
                ],
            });
            ("interactive", card.to_string())
        } else if msg.markdown {
            let card = json!({"schema": "2.0", "body": {"elements": [
                {"tag": "markdown", "content": msg.text}
            ]}});
            ("interactive", card.to_string())
        } else {
            ("text", json!({ "text": msg.text }).to_string())
        };

        let url = format!("{}/im/v1/messages?receive_id_type=chat_id", self.api_base);
        let resp: Value = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({
                "receive_id": target.chat_id,
                "msg_type": msg_type,
                "content": content,
            }))
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("{} send failed: {e}", self.channel_id)))?
            .json()
            .await
            .map_err(|e| {
                ImError::Protocol(format!("{} send decode failed: {e}", self.channel_id))
            })?;

        if resp["code"].as_i64().unwrap_or(-1) != 0 {
            return Err(ImError::Protocol(format!(
                "{} send refused: {}",
                self.channel_id,
                resp["msg"].as_str().unwrap_or("unknown")
            )));
        }

        let message_id = resp
            .pointer("/data/message_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Ok(DeliveryReceipt {
            message_id: if message_id.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                message_id
            },
            sent_at: Utc::now(),
        })
    }

    async fn edit(
        &self,
        target: &ChatTarget,
        receipt: &DeliveryReceipt,
        msg: OutboundMessage,
    ) -> ImResult<()> {
        let account = self.load_account(&target.account_id).await?;
        let token = self.tenant_access_token(&account).await?;
        let card = json!({
            "config": { "wide_screen_mode": true },
            "elements": [{ "tag": "markdown", "content": msg.text }],
        });
        let url = format!("{}/im/v1/messages/{}", self.api_base, receipt.message_id);
        let _ = self
            .client
            .patch(&url)
            .bearer_auth(&token)
            .json(&json!({ "content": card.to_string() }))
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("{} patch failed: {e}", self.channel_id)))?;
        Ok(())
    }

    async fn disconnect(&self) -> ImResult<()> {
        for acc in self.state.list_channel_accounts(self.channel_id).await {
            let _ = self
                .state
                .remove_account(self.channel_id, &acc.account_id)
                .await;
        }
        self.tokens.lock().await.clear();
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }
}
