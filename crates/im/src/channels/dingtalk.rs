//! Built-in DingTalk (`api.dingtalk.com`) [`ImChannel`] implementation.
//!
//! Supports both DingTalk Open API app credentials (`app_key` + `app_secret` + `robot_code`)
//! and custom robot webhook URLs.

use crate::channel::{
    AuthState, ButtonMode, ChannelCapabilities, ChannelStatus, ChatTarget, DeliveryReceipt,
    ImChannel, InboundEvent, InboundMessage, OutboundMessage, StreamMode,
};
use crate::state::ImStateStore;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DingTalkAccount {
    pub app_key: String,
    pub app_secret: String,
    #[serde(default)]
    pub robot_code: Option<String>,
    #[serde(default)]
    pub webhook_url: Option<String>,
}

struct CachedToken {
    token: String,
    expires_at: Instant,
}

pub struct DingTalkChannel {
    client: reqwest::Client,
    state: Arc<ImStateStore>,
    tokens: Mutex<HashMap<String, CachedToken>>,
    auth_state: RwLock<AuthState>,
}

impl DingTalkChannel {
    pub fn new(state: Arc<ImStateStore>) -> ImResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| ImError::Transport(format!("reqwest build failed: {e}")))?;
        Ok(Self {
            client,
            state,
            tokens: Mutex::new(HashMap::new()),
            auth_state: RwLock::new(AuthState::Disconnected { reason: None }),
        })
    }

    async fn load_account(&self, account_id: &str) -> ImResult<DingTalkAccount> {
        let rec = self
            .state
            .get_account("dingtalk", account_id)
            .await
            .ok_or_else(|| {
                ImError::AccountNotFound(format!("dingtalk account '{account_id}' not found"))
            })?;
        serde_json::from_value::<DingTalkAccount>(rec.data)
            .map_err(|e| ImError::Protocol(format!("corrupt dingtalk account: {e}")))
    }

    async fn access_token(&self, account: &DingTalkAccount) -> ImResult<String> {
        if let Some(cached) = self.tokens.lock().await.get(&account.app_key) {
            if Instant::now() < cached.expires_at {
                return Ok(cached.token.clone());
            }
        }
        let resp: Value = self
            .client
            .post("https://api.dingtalk.com/v1.0/oauth2/accessToken")
            .json(&json!({
                "appKey": account.app_key,
                "appSecret": account.app_secret,
            }))
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("dingtalk token request failed: {e}")))?
            .json()
            .await
            .map_err(|e| ImError::Protocol(format!("dingtalk token decode failed: {e}")))?;

        let token = resp["accessToken"]
            .as_str()
            .ok_or_else(|| ImError::AuthRequired(format!("dingtalk token rejected: {resp}")))?
            .to_string();
        let expire_secs = resp["expireIn"]
            .as_u64()
            .unwrap_or(7200)
            .saturating_sub(120);
        self.tokens.lock().await.insert(
            account.app_key.clone(),
            CachedToken {
                token: token.clone(),
                expires_at: Instant::now() + Duration::from_secs(expire_secs),
            },
        );
        Ok(token)
    }

    /// Parse a DingTalk robot webhook callback into a normalized [`InboundMessage`].
    pub fn parse_webhook_event(&self, account_id: &str, payload: &Value) -> Option<InboundMessage> {
        let text = payload
            .pointer("/text/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            return None;
        }
        let chat_id = payload
            .get("conversationId")
            .or_else(|| payload.get("senderStaffId"))
            .and_then(|v| v.as_str())?
            .to_string();
        let sender_id = payload
            .get("senderStaffId")
            .or_else(|| payload.get("senderId"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let is_group = payload.get("conversationType").and_then(|v| v.as_str()) == Some("2");
        Some(InboundMessage {
            message_id: payload
                .get("msgId")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            target: ChatTarget {
                channel_id: "dingtalk".into(),
                account_id: account_id.to_string(),
                chat_id,
                thread_id: None,
            },
            sender_id,
            sender_name: payload
                .get("senderNick")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            text,
            attachments: vec![],
            quote_message_id: None,
            quote_text: None,
            timestamp: Utc::now(),
            is_group,
            mentioned_bot: true,
        })
    }
}

#[async_trait]
impl ImChannel for DingTalkChannel {
    fn id(&self) -> &'static str {
        "dingtalk"
    }

    fn display_name(&self) -> &'static str {
        "钉钉 (DingTalk)"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            stream_mode: StreamMode::None,
            buttons: ButtonMode::None,
            supports_typing: false,
            supports_media_send: false,
            supports_quote: false,
            supports_qr_login: false,
            max_text_chars: 15_000,
            max_file_bytes: 20 * 1024 * 1024,
            reply_window_quota: None,
        }
    }

    async fn status(&self) -> ChannelStatus {
        let accounts = self.state.list_channel_accounts("dingtalk").await;
        let state = self.auth_state.read().await.clone();
        ChannelStatus {
            channel_id: "dingtalk".into(),
            display_name: self.display_name().into(),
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
        let accounts = self.state.list_channel_accounts("dingtalk").await;
        let Some(first) = accounts.first() else {
            return Err(ImError::AccountNotFound(
                "no dingtalk account configured".into(),
            ));
        };
        let acc = self.load_account(&first.account_id).await?;
        if !acc.app_key.is_empty() && !acc.app_secret.is_empty() {
            let _ = self.access_token(&acc).await?;
        }
        let connected = AuthState::Connected {
            account_id: acc.app_key.clone(),
            display_name: Some("DingTalk".into()),
        };
        *self.auth_state.write().await = connected.clone();
        let _ = tx
            .send(InboundEvent::AuthStateChanged {
                channel_id: "dingtalk".into(),
                state: connected,
            })
            .await;

        cancel.cancelled().await;
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        let account = self.load_account(&target.account_id).await?;

        if let Some(webhook) = account.webhook_url.as_deref().filter(|s| !s.is_empty()) {
            let resp = self
                .client
                .post(webhook)
                .json(&json!({
                    "msgtype": "markdown",
                    "markdown": { "title": "DeepSeek Code", "text": msg.text },
                }))
                .send()
                .await
                .map_err(|e| ImError::Transport(format!("dingtalk webhook send failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(ImError::Transport(format!(
                    "dingtalk webhook returned HTTP {}",
                    resp.status().as_u16()
                )));
            }
            return Ok(DeliveryReceipt {
                message_id: uuid::Uuid::new_v4().to_string(),
                sent_at: Utc::now(),
            });
        }

        let token = self.access_token(&account).await?;
        let robot_code = account.robot_code.as_deref().unwrap_or(&account.app_key);
        let resp: Value = self
            .client
            .post("https://api.dingtalk.com/v1.0/robot/oToMessages/batchSend")
            .header("x-acs-dingtalk-access-token", &token)
            .json(&json!({
                "robotCode": robot_code,
                "userIds": [target.chat_id],
                "msgKey": "sampleMarkdown",
                "msgParam": json!({ "title": "DeepSeek Code", "text": msg.text }).to_string(),
            }))
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("dingtalk send failed: {e}")))?
            .json()
            .await
            .map_err(|e| ImError::Protocol(format!("dingtalk send decode failed: {e}")))?;

        Ok(DeliveryReceipt {
            message_id: resp
                .get("processQueryKey")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            sent_at: Utc::now(),
        })
    }

    async fn disconnect(&self) -> ImResult<()> {
        for acc in self.state.list_channel_accounts("dingtalk").await {
            let _ = self.state.remove_account("dingtalk", &acc.account_id).await;
        }
        self.tokens.lock().await.clear();
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }
}
