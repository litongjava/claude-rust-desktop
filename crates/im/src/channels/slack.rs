//! Slack channel over Socket Mode.
//!
//! - Login: a Bot User OAuth Token (`xoxb-`) checked with `auth.test` and an
//!   App-Level Token (`xapp-`, scope `connections:write`) checked with
//!   `apps.connections.open`. No public callback URL is needed.
//! - Inbound: the Socket Mode WebSocket delivers `events_api` envelopes
//!   (direct messages and `app_mention`) and `interactive` envelopes (button
//!   clicks); every envelope is acknowledged with its `envelope_id`.
//! - Outbound: `chat.postMessage` / `chat.update` with `markdown_text`, so the
//!   model's Markdown renders natively; approval buttons use Block Kit.

use crate::channel::{
    AuthState, ButtonMode, CardActionEvent, ChannelCapabilities, ChannelStatus, ChatTarget,
    DeliveryReceipt, ImChannel, InboundEvent, InboundMessage, OutboundMessage, StreamMode,
};
use crate::state::{AccountRecord, ImStateStore};
use crate::{ImError, ImResult};
use async_trait::async_trait;
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, RwLock};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

pub const SLACK_API_BASE: &str = "https://slack.com/api";
/// `markdown_text` accepts at most 12,000 characters.
const MAX_MARKDOWN_CHARS: usize = 12_000;
/// A Block Kit `markdown` block holds at most 12,000 characters too, but a
/// section of an approval prompt stays readable well below that.
const MAX_BLOCK_CHARS: usize = 11_000;

/// App manifest for "Create New App → From a manifest". Socket Mode keeps
/// everything on an outbound WebSocket, so no request URL is configured.
pub const SLACK_APP_MANIFEST: &str = r##"display_information:
  name: DeepSeek Code
  description: Chat with a local DeepSeek Code agent from Slack.
  background_color: "#4D6BFE"
features:
  app_home:
    home_tab_enabled: false
    messages_tab_enabled: true
    messages_tab_read_only_enabled: false
  bot_user:
    display_name: DeepSeek Code
    always_online: true
oauth_config:
  scopes:
    bot:
      - app_mentions:read
      - chat:write
      - im:history
      - im:read
settings:
  event_subscriptions:
    bot_events:
      - app_mention
      - message.im
  interactivity:
    is_enabled: true
  org_deploy_enabled: false
  socket_mode_enabled: true
  token_rotation_enabled: false
"##;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackAccount {
    /// The bot user id returned by `auth.test` (`U…`).
    pub account_id: String,
    /// Bot User OAuth Token (`xoxb-…`).
    pub bot_token: String,
    /// App-Level Token with `connections:write` (`xapp-…`).
    pub app_token: String,
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub team_name: Option<String>,
    #[serde(default)]
    pub bot_name: Option<String>,
}

pub struct SlackChannel {
    client: reqwest::Client,
    state: Arc<ImStateStore>,
    api_base: String,
    auth_state: RwLock<AuthState>,
}

impl SlackChannel {
    pub fn new(state: Arc<ImStateStore>) -> ImResult<Self> {
        Self::with_api_base(state, SLACK_API_BASE)
    }

    /// Point the Web API at another base URL (tests use a local server).
    pub fn with_api_base(state: Arc<ImStateStore>, api_base: impl Into<String>) -> ImResult<Self> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| ImError::Transport(format!("reqwest build failed: {e}")))?;
        Ok(Self {
            client,
            state,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            auth_state: RwLock::new(AuthState::Disconnected { reason: None }),
        })
    }

    /// Validates both tokens and saves the account; returns its record.
    pub async fn login(
        &self,
        bot_token: &str,
        app_token: &str,
        name: Option<&str>,
    ) -> ImResult<AccountRecord> {
        let bot_token = bot_token.trim();
        let app_token = app_token.trim();
        if !bot_token.starts_with("xoxb-") {
            return Err(ImError::AuthRequired(
                "the Bot User OAuth Token must start with xoxb-".into(),
            ));
        }
        if !app_token.starts_with("xapp-") {
            return Err(ImError::AuthRequired(
                "the App-Level Token must start with xapp-".into(),
            ));
        }
        let auth = api_call(
            &self.client,
            &self.api_base,
            "auth.test",
            bot_token,
            &json!({}),
        )
        .await?;
        let account_id = auth["user_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ImError::Protocol("auth.test returned no user_id".into()))?
            .to_string();
        open_socket_url(&self.client, &self.api_base, app_token).await?;
        let account = SlackAccount {
            account_id: account_id.clone(),
            bot_token: bot_token.to_string(),
            app_token: app_token.to_string(),
            team_id: auth["team_id"].as_str().map(str::to_string),
            team_name: auth["team"].as_str().map(str::to_string),
            bot_name: auth["user"].as_str().map(str::to_string),
        };
        let default_name = match (&account.bot_name, &account.team_name) {
            (Some(bot), Some(team)) => format!("{bot} @ {team}"),
            (Some(bot), None) => bot.clone(),
            _ => account_id.clone(),
        };
        let record = AccountRecord {
            channel_id: "slack".into(),
            account_id,
            display_name: Some(
                name.map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or(default_name),
            ),
            data: serde_json::to_value(&account).map_err(anyhow::Error::from)?,
            updated_at: Utc::now(),
        };
        self.state.save_account(record.clone()).await?;
        Ok(record)
    }

    async fn load_all_accounts(&self) -> Vec<SlackAccount> {
        self.state
            .list_channel_accounts("slack")
            .await
            .into_iter()
            .filter_map(|r| serde_json::from_value::<SlackAccount>(r.data).ok())
            .collect()
    }

    async fn load_account(&self, account_id: &str) -> ImResult<SlackAccount> {
        let rec = self
            .state
            .get_account("slack", account_id)
            .await
            .ok_or_else(|| {
                ImError::AccountNotFound(format!("slack account '{account_id}' not found"))
            })?;
        serde_json::from_value::<SlackAccount>(rec.data)
            .map_err(|e| ImError::Protocol(format!("corrupt slack account: {e}")))
    }

    async fn socket_loop(
        client: reqwest::Client,
        api_base: String,
        account: SlackAccount,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) {
        let mut backoff = Duration::from_secs(2);
        while !cancel.is_cancelled() {
            match Self::run_socket(&client, &api_base, &account, &tx, &cancel).await {
                Ok(()) => backoff = Duration::from_secs(1),
                Err(err) => {
                    tracing::warn!(module = "IM_Slack", account = %account.account_id, "Socket Mode connection failed: {err}");
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
        }
    }

    /// One Socket Mode connection, until Slack asks to reconnect or it drops.
    async fn run_socket(
        client: &reqwest::Client,
        api_base: &str,
        account: &SlackAccount,
        tx: &mpsc::Sender<InboundEvent>,
        cancel: &CancellationToken,
    ) -> ImResult<()> {
        let url = open_socket_url(client, api_base, &account.app_token).await?;
        let (mut ws, _) =
            tokio::time::timeout(Duration::from_secs(20), connect_async(url.as_str()))
                .await
                .map_err(|_| ImError::Transport("Socket Mode connect timed out".into()))?
                .map_err(|e| ImError::Transport(format!("Socket Mode connect failed: {e}")))?;
        loop {
            let frame = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = ws.close(None).await;
                    return Ok(());
                }
                frame = tokio::time::timeout(Duration::from_secs(120), ws.next()) => frame,
            };
            let message = match frame {
                Err(_) => return Err(ImError::Transport("Socket Mode went silent".into())),
                Ok(None) => return Ok(()),
                Ok(Some(Err(e))) => {
                    return Err(ImError::Transport(format!("Socket Mode read failed: {e}")))
                }
                Ok(Some(Ok(message))) => message,
            };
            let text = match message {
                Message::Text(text) => text,
                Message::Ping(payload) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                    continue;
                }
                Message::Close(_) => return Ok(()),
                _ => continue,
            };
            let Ok(envelope) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if let Some(id) = envelope["envelope_id"].as_str() {
                ws.send(Message::Text(json!({ "envelope_id": id }).to_string()))
                    .await
                    .map_err(|e| ImError::Transport(format!("Socket Mode ack failed: {e}")))?;
            }
            match envelope["type"].as_str() {
                Some("hello") => {
                    println!(
                        "[IM Slack] Socket Mode connected for account_id={}",
                        account.account_id
                    );
                }
                Some("disconnect") => return Ok(()),
                _ => {
                    if let Some(event) = parse_envelope(&envelope, &account.account_id) {
                        let _ = tx.send(event).await;
                    }
                }
            }
        }
    }
}

async fn api_call(
    client: &reqwest::Client,
    api_base: &str,
    method: &str,
    token: &str,
    body: &Value,
) -> ImResult<Value> {
    let response: Value = client
        .post(format!("{api_base}/{method}"))
        .bearer_auth(token)
        .timeout(Duration::from_secs(15))
        .json(body)
        .send()
        .await
        .map_err(|e| ImError::Transport(format!("slack {method} failed: {e}")))?
        .json()
        .await
        .map_err(|e| ImError::Protocol(format!("slack {method} decode failed: {e}")))?;
    if response["ok"].as_bool() == Some(true) {
        return Ok(response);
    }
    let code = response["error"].as_str().unwrap_or("unknown").to_string();
    Err(match code.as_str() {
        "invalid_auth"
        | "not_authed"
        | "account_inactive"
        | "token_revoked"
        | "not_allowed_token_type" => ImError::AuthRequired(format!("slack {method}: {code}")),
        _ => ImError::Protocol(format!("slack {method}: {code}")),
    })
}

async fn open_socket_url(
    client: &reqwest::Client,
    api_base: &str,
    app_token: &str,
) -> ImResult<String> {
    let opened = api_call(
        client,
        api_base,
        "apps.connections.open",
        app_token,
        &json!({}),
    )
    .await?;
    opened["url"]
        .as_str()
        .filter(|url| url.starts_with("wss://") || url.starts_with("ws://"))
        .map(str::to_string)
        .ok_or_else(|| ImError::Protocol("apps.connections.open returned no WebSocket URL".into()))
}

/// Removes `<@BOT>` mentions of this bot from message text.
fn strip_mention(text: &str, bot_user_id: &str) -> String {
    plain_text(&text.replace(&format!("<@{bot_user_id}>"), ""))
        .trim()
        .to_string()
}

/// Slack's message markup as the user typed it: `<https://a.b|label>` and
/// `<https://a.b>` become the link, `<#C1|general>` becomes `#general`,
/// other mentions keep their id, and `&amp;` `&lt;` `&gt;` are unescaped.
pub fn plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(len) = rest[start..].find('>') else {
            rest = &rest[start..];
            break;
        };
        let inner = &rest[start + 1..start + len];
        let (target, label) = inner.split_once('|').unwrap_or((inner, ""));
        match target.chars().next() {
            Some('#') => {
                out.push('#');
                out.push_str(if label.is_empty() { &target[1..] } else { label });
            }
            Some('@') | Some('!') => {
                out.push('@');
                out.push_str(if label.is_empty() { &target[1..] } else { label });
            }
            _ => out.push_str(target.strip_prefix("mailto:").unwrap_or(target)),
        }
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Turns one Socket Mode envelope into a hub event. Direct messages and
/// mentions become messages; plain channel traffic, edits, bot posts and our
/// own messages are dropped. A channel mention starts or continues a thread,
/// and each thread is its own session.
pub fn parse_envelope(envelope: &Value, account_id: &str) -> Option<InboundEvent> {
    match envelope["type"].as_str()? {
        "events_api" => {
            let payload = &envelope["payload"];
            let event = &payload["event"];
            let kind = event["type"].as_str()?;
            let direct = kind == "message" && event["channel_type"].as_str() == Some("im");
            let mention = kind == "app_mention";
            if !direct && !mention {
                return None;
            }
            if event.get("subtype").is_some_and(|s| !s.is_null())
                || event.get("bot_id").is_some_and(|s| !s.is_null())
            {
                return None;
            }
            let user = event["user"].as_str()?;
            if user == account_id {
                return None;
            }
            let channel = event["channel"].as_str()?;
            let ts = event["ts"].as_str()?;
            let text = strip_mention(event["text"].as_str().unwrap_or(""), account_id);
            if text.is_empty() {
                return None;
            }
            let thread_id = if mention {
                Some(event["thread_ts"].as_str().unwrap_or(ts).to_string())
            } else {
                event["thread_ts"].as_str().map(str::to_string)
            };
            Some(InboundEvent::Message(InboundMessage {
                message_id: payload["event_id"].as_str().unwrap_or(ts).to_string(),
                target: ChatTarget {
                    channel_id: "slack".into(),
                    account_id: account_id.to_string(),
                    chat_id: channel.to_string(),
                    thread_id,
                },
                sender_id: user.to_string(),
                sender_name: None,
                text,
                attachments: vec![],
                quote_message_id: None,
                quote_text: None,
                timestamp: Utc::now(),
                is_group: mention,
                mentioned_bot: true,
            }))
        }
        "interactive" => {
            let payload = &envelope["payload"];
            if payload["type"].as_str() != Some("block_actions") {
                return None;
            }
            let action = payload["actions"].as_array()?.first()?;
            let channel = payload
                .pointer("/channel/id")
                .or_else(|| payload.pointer("/container/channel_id"))
                .and_then(Value::as_str)?;
            let message_ts = payload
                .pointer("/message/ts")
                .or_else(|| payload.pointer("/container/message_ts"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let thread_id = payload
                .pointer("/message/thread_ts")
                .or_else(|| payload.pointer("/container/thread_ts"))
                .and_then(Value::as_str)
                .map(str::to_string);
            Some(InboundEvent::CardAction(CardActionEvent {
                action_id: action["action_id"].as_str().unwrap_or_default().to_string(),
                target: ChatTarget {
                    channel_id: "slack".into(),
                    account_id: account_id.to_string(),
                    chat_id: channel.to_string(),
                    thread_id,
                },
                sender_id: payload
                    .pointer("/user/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                callback_data: action["value"].as_str()?.to_string(),
                message_id: message_ts,
            }))
        }
        _ => None,
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The `chat.postMessage` / `chat.update` body for a message.
fn message_body(target: &ChatTarget, msg: &OutboundMessage) -> Value {
    let text = if msg.text.trim().is_empty() {
        " ".to_string()
    } else {
        msg.text.clone()
    };
    let mut body = if msg.buttons.is_empty() {
        json!({ "markdown_text": truncate(&text, MAX_MARKDOWN_CHARS) })
    } else {
        let buttons: Vec<Value> = msg
            .buttons
            .iter()
            .enumerate()
            .map(|(index, button)| {
                let mut element = json!({
                    "type": "button",
                    "action_id": format!("dcl_{index}"),
                    "text": { "type": "plain_text", "text": truncate(&button.label, 75) },
                    "value": button.callback_data,
                });
                if button.danger {
                    element["style"] = json!("danger");
                } else if button.primary {
                    element["style"] = json!("primary");
                }
                element
            })
            .collect();
        json!({
            "text": truncate(&text, 3_000),
            "blocks": [
                { "type": "markdown", "text": truncate(&text, MAX_BLOCK_CHARS) },
                { "type": "actions", "elements": buttons },
            ],
        })
    };
    body["channel"] = json!(target.chat_id);
    body["unfurl_links"] = json!(false);
    body["unfurl_media"] = json!(false);
    body
}

#[async_trait]
impl ImChannel for SlackChannel {
    fn id(&self) -> &'static str {
        "slack"
    }

    fn display_name(&self) -> &'static str {
        "Slack"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            stream_mode: StreamMode::EditInPlace,
            buttons: ButtonMode::NativeCallback,
            supports_typing: false,
            supports_media_send: false,
            supports_quote: false,
            supports_qr_login: false,
            max_text_chars: MAX_MARKDOWN_CHARS,
            max_file_bytes: 0,
            reply_window_quota: None,
        }
    }

    async fn status(&self) -> ChannelStatus {
        let accounts = self.state.list_channel_accounts("slack").await;
        let state = self.auth_state.read().await.clone();
        ChannelStatus {
            channel_id: "slack".into(),
            display_name: "Slack".into(),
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
                let fingerprint = format!("{}\n{}", account.bot_token, account.app_token);
                let needs = match active.get(&account.account_id) {
                    None => true,
                    Some((known, token)) => known != &fingerprint || token.is_cancelled(),
                };
                if !needs {
                    continue;
                }
                if let Some((_, old)) = active.remove(&account.account_id) {
                    old.cancel();
                }
                let child = cancel.child_token();
                active.insert(account.account_id.clone(), (fingerprint, child.clone()));
                tokio::spawn(Self::socket_loop(
                    self.client.clone(),
                    self.api_base.clone(),
                    account.clone(),
                    tx.clone(),
                    child,
                ));
                spawned_any = true;
            }
            if spawned_any {
                let connected = AuthState::Connected {
                    account_id: accounts[0].account_id.clone(),
                    display_name: accounts[0].bot_name.clone(),
                };
                *self.auth_state.write().await = connected.clone();
                let _ = tx
                    .send(InboundEvent::AuthStateChanged {
                        channel_id: "slack".into(),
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
        let mut body = message_body(target, &msg);
        if let Some(thread) = &target.thread_id {
            body["thread_ts"] = json!(thread);
        }
        let response = api_call(
            &self.client,
            &self.api_base,
            "chat.postMessage",
            &account.bot_token,
            &body,
        )
        .await?;
        Ok(DeliveryReceipt {
            message_id: response["ts"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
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
        let mut body = message_body(target, &msg);
        body["ts"] = json!(receipt.message_id);
        api_call(
            &self.client,
            &self.api_base,
            "chat.update",
            &account.bot_token,
            &body,
        )
        .await?;
        Ok(())
    }

    async fn disconnect(&self) -> ImResult<()> {
        for account in self.state.list_channel_accounts("slack").await {
            let _ = self
                .state
                .remove_account("slack", &account.account_id)
                .await;
        }
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }
}

#[cfg(test)]
#[path = "slack_tests.rs"]
mod tests;
