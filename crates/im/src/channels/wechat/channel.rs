//! `WeChatChannel`: built-in [`ImChannel`] implementation for Tencent WeChat iLink.

use crate::channel::{
    Attachment, AttachmentKind, AuthState, ButtonMode, ChannelCapabilities, ChannelStatus,
    ChatTarget, DeliveryReceipt, ImChannel, InboundEvent, InboundMessage, LoginSession,
    OutboundMessage, StreamMode,
};
use crate::channels::wechat::constants::{
    BACKOFF_DELAY, CONFIG_TIMEOUT, DEFAULT_LONG_POLL_TIMEOUT_MS, LONG_POLL_CLIENT_SLACK,
    MAX_CONSECUTIVE_FAILURES, MAX_MEDIA_BYTES, MAX_TEXT_CHARS, NOTIFY_STOP_TIMEOUT,
    QUOTA_PER_TOKEN, RETRY_DELAY, SEND_TIMEOUT, SESSION_PAUSE_DURATION,
};
use crate::channels::wechat::http::{check_api_status, check_send_status, ILinkHttpClient};
use crate::channels::wechat::login::spawn_qr_login;
use crate::channels::wechat::media::{download_inbound_media, upload_and_build_item};
use crate::channels::wechat::quota::{quota_warning_text, QuotaLedger};
use crate::channels::wechat::types::{
    ApiStatusResponse, GetConfigResponse, GetUpdatesResponse, MessageItem, TextItem, WeChatAccount,
    WeixinMessage,
};
use crate::state::ImStateStore;
use crate::{ImError, ImResult};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

pub struct WeChatChannel {
    http: ILinkHttpClient,
    state: Arc<ImStateStore>,
    quota: QuotaLedger,
    media_dir: PathBuf,
    auth_state: RwLock<AuthState>,
    /// Keyed by `(account_id, chat_id)` so typing tickets never leak across accounts.
    typing_tickets: Mutex<HashMap<(String, String), String>>,
    /// Per-account 1-hour cooldown when `getupdates` returns `-14`.
    paused_until: Mutex<HashMap<String, Instant>>,
}

impl WeChatChannel {
    pub fn new(state: Arc<ImStateStore>, media_dir: PathBuf) -> ImResult<Self> {
        let http = ILinkHttpClient::new()?;
        let quota = QuotaLedger::new(state.clone());
        Ok(Self {
            http,
            state,
            quota,
            media_dir,
            auth_state: RwLock::new(AuthState::Disconnected { reason: None }),
            typing_tickets: Mutex::new(HashMap::new()),
            paused_until: Mutex::new(HashMap::new()),
        })
    }

    async fn load_all_accounts(&self) -> ImResult<Vec<WeChatAccount>> {
        let records = self.state.list_channel_accounts("wechat").await;
        let mut accounts = Vec::with_capacity(records.len());
        for rec in records {
            match serde_json::from_value::<WeChatAccount>(rec.data) {
                Ok(a) => accounts.push(a),
                Err(e) => {
                    tracing::warn!(module = "IM_WeChat", account = %rec.account_id, "Skipping corrupt wechat account: {e}");
                }
            }
        }
        if accounts.is_empty() {
            return Err(ImError::AccountNotFound(
                "wechat account not logged in".into(),
            ));
        }
        Ok(accounts)
    }

    /// Strict account lookup by `account_id`: NEVER falls back to another user's token.
    async fn load_account(&self, account_id: &str) -> ImResult<WeChatAccount> {
        let rec = self
            .state
            .get_account("wechat", account_id)
            .await
            .ok_or_else(|| {
                ImError::AccountNotFound(format!("wechat account '{account_id}' not found"))
            })?;
        serde_json::from_value::<WeChatAccount>(rec.data)
            .map_err(|e| ImError::Protocol(format!("corrupt wechat account '{account_id}': {e}")))
    }

    /// Disconnect a single WeChat account without affecting other logged-in accounts.
    pub async fn disconnect_account(&self, account_id: &str) -> ImResult<bool> {
        let removed = self
            .state
            .remove_account("wechat", account_id)
            .await?
            .is_some();
        self.paused_until.lock().await.remove(account_id);
        self.typing_tickets
            .lock()
            .await
            .retain(|(acc, _), _| acc != account_id);
        if self.state.list_channel_accounts("wechat").await.is_empty() {
            *self.auth_state.write().await = AuthState::Disconnected {
                reason: Some("disconnected by user".into()),
            };
        }
        Ok(removed)
    }

    async fn poll_account_loop(
        &self,
        account: WeChatAccount,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()> {
        if let Some(until) = self
            .paused_until
            .lock()
            .await
            .get(&account.account_id)
            .copied()
        {
            if Instant::now() < until {
                return Err(ImError::SessionExpired {
                    code: Some(-14),
                    message: format!(
                        "WeChat account {} is in 1-hour stale-token cooldown",
                        account.account_id
                    ),
                });
            }
        }

        let mut cursor = self
            .state
            .get_cursor("wechat", &account.account_id)
            .await
            .unwrap_or_default();
        let mut poll_timeout_ms = DEFAULT_LONG_POLL_TIMEOUT_MS;
        let mut consecutive_failures = 0u32;

        loop {
            if cancel.is_cancelled() {
                break;
            }

            let req_body = json!({
                "get_updates_buf": cursor,
                "base_info": ILinkHttpClient::base_info(),
            });
            let client_timeout = Duration::from_millis(poll_timeout_ms) + LONG_POLL_CLIENT_SLACK;

            let poll_fut = self.http.post_json::<_, GetUpdatesResponse>(
                &account.base_url,
                "ilink/bot/getupdates",
                Some(&account.bot_token),
                &req_body,
                client_timeout,
            );

            let resp = tokio::select! {
                _ = cancel.cancelled() => break,
                res = poll_fut => res,
            };

            match resp {
                Ok(batch) => {
                    if let Err(err) = check_api_status(
                        "getupdates",
                        batch.ret,
                        batch.errcode,
                        batch.errmsg.as_deref(),
                    ) {
                        if matches!(err, ImError::SessionExpired { .. }) {
                            self.paused_until.lock().await.insert(
                                account.account_id.clone(),
                                Instant::now() + SESSION_PAUSE_DURATION,
                            );
                            let expired = AuthState::TokenExpired {
                                account_id: account.account_id.clone(),
                                message: err.to_string(),
                            };
                            let _ = tx
                                .send(InboundEvent::AuthStateChanged {
                                    channel_id: "wechat".into(),
                                    state: expired,
                                })
                                .await;
                            return Err(err);
                        }
                        consecutive_failures += 1;
                        let delay = if consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                            BACKOFF_DELAY
                        } else {
                            RETRY_DELAY
                        };
                        tracing::warn!(module = "IM_WeChat", account = %account.account_id, "getupdates error: {err}; retrying in {delay:?}");
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(delay) => continue,
                        }
                    }

                    consecutive_failures = 0;
                    if let Some(suggested) = batch.longpolling_timeout_ms.filter(|&ms| ms >= 5_000)
                    {
                        poll_timeout_ms = suggested;
                    }

                    // Persist cursor BEFORE dispatching messages (crash-safe, per account).
                    if let Some(next_buf) = batch.get_updates_buf.filter(|s| !s.is_empty()) {
                        cursor = next_buf.clone();
                        let _ = self
                            .state
                            .set_cursor("wechat", &account.account_id, next_buf)
                            .await;
                    }

                    let mut msgs = batch.msgs;
                    msgs.sort_by_key(|m| (m.seq.unwrap_or(0), m.create_time_ms.unwrap_or(0)));

                    for raw in msgs {
                        match self.convert_inbound(&account, raw).await {
                            Ok(Some(msg)) => {
                                if tx.send(InboundEvent::Message(msg)).await.is_err() {
                                    break;
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tracing::warn!(module = "IM_WeChat", account = %account.account_id, "Failed to convert inbound message: {e}");
                            }
                        }
                    }
                }
                Err(ImError::Transport(ref msg)) if msg.contains("timed out") => {
                    continue;
                }
                Err(err) => {
                    consecutive_failures += 1;
                    let delay = if consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                        BACKOFF_DELAY
                    } else {
                        RETRY_DELAY
                    };
                    tracing::warn!(module = "IM_WeChat", account = %account.account_id, "getupdates transport error: {err}; retrying in {delay:?}");
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }

        // Best-effort notifystop on graceful shutdown for this account.
        let stop_body = json!({ "base_info": ILinkHttpClient::base_info() });
        let _ = self
            .http
            .post_json::<_, ApiStatusResponse>(
                &account.base_url,
                "ilink/bot/msg/notifystop",
                Some(&account.bot_token),
                &stop_body,
                NOTIFY_STOP_TIMEOUT,
            )
            .await;
        Ok(())
    }

    async fn send_raw_items(
        &self,
        account: &WeChatAccount,
        to_user_id: &str,
        context_token: Option<&str>,
        items: Vec<MessageItem>,
    ) -> ImResult<DeliveryReceipt> {
        let client_id = uuid::Uuid::new_v4().to_string();
        let mut msg_obj = json!({
            "from_user_id": "",
            "to_user_id": to_user_id,
            "client_id": client_id,
            "message_type": 2,
            "message_state": 2,
            "item_list": items,
        });
        if let Some(tok) = context_token.filter(|s| !s.is_empty()) {
            msg_obj["context_token"] = json!(tok);
        }

        let body = json!({
            "msg": msg_obj,
            "base_info": ILinkHttpClient::base_info(),
        });

        let resp: ApiStatusResponse = self
            .http
            .post_json(
                &account.base_url,
                "ilink/bot/sendmessage",
                Some(&account.bot_token),
                &body,
                SEND_TIMEOUT,
            )
            .await?;

        check_send_status(resp.ret, resp.errcode, resp.errmsg.as_deref())?;
        Ok(DeliveryReceipt {
            message_id: resp.message_id.unwrap_or(client_id),
            sent_at: Utc::now(),
        })
    }

    async fn convert_inbound(
        &self,
        account: &WeChatAccount,
        raw: WeixinMessage,
    ) -> ImResult<Option<InboundMessage>> {
        // Always drop bot echoes (`message_type == 2`).
        if raw.message_type == 2 {
            return Ok(None);
        }

        let is_group = raw.group_id.as_deref().is_some_and(|g| !g.is_empty());
        let chat_id = if is_group {
            raw.group_id
                .clone()
                .unwrap_or_else(|| raw.from_user_id.clone())
        } else {
            raw.from_user_id.clone()
        };
        if chat_id.is_empty() {
            return Ok(None);
        }

        let target = ChatTarget {
            channel_id: "wechat".into(),
            account_id: account.account_id.clone(),
            chat_id: chat_id.clone(),
            thread_id: None,
        };
        let conv_key = target.conversation_key();

        // Persist context_token and reset quota window if token changed.
        if let Some(ref tok) = raw.context_token {
            if !tok.is_empty() {
                let _ = self.state.set_context_token(&conv_key, tok.clone()).await;
                let _ = self.quota.observe_token(&conv_key, tok).await;
            }
        }

        let mut text_parts = Vec::new();
        let mut attachments = Vec::new();
        let mut quote_message_id = None;
        let mut quote_text = None;
        let download_dir = self.media_dir.join("wechat").join("inbound");

        for item in &raw.item_list {
            if let Some(ref r) = item.ref_msg {
                if quote_message_id.is_none() {
                    quote_message_id = r
                        .message_item
                        .as_ref()
                        .and_then(|mi| mi.msg_id.clone())
                        .or_else(|| r.svr_id.clone());
                }
                if quote_text.is_none() {
                    quote_text = r
                        .message_item
                        .as_ref()
                        .and_then(|mi| mi.text_item.as_ref())
                        .map(|t| t.text.clone())
                        .or_else(|| r.title.clone());
                }
            }

            match item.item_type {
                1 => {
                    if let Some(t) = item.text_item.as_ref().map(|t| t.text.trim()) {
                        if !t.is_empty() {
                            text_parts.push(t.to_string());
                        }
                    }
                }
                2 => {
                    if let Some(img) = &item.image_item {
                        if let Some(media) = &img.media {
                            match download_inbound_media(
                                &self.http,
                                media,
                                img.aeskey.as_deref(),
                                &download_dir,
                                "image.jpg",
                            )
                            .await
                            {
                                Ok(path) => attachments.push(Attachment {
                                    kind: AttachmentKind::Image,
                                    filename: path
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("image.jpg")
                                        .to_string(),
                                    path,
                                    mime_type: Some("image/jpeg".into()),
                                    transcript: None,
                                }),
                                Err(e) => {
                                    tracing::warn!(
                                        module = "IM_WeChat",
                                        "Failed to download inbound image: {e}"
                                    );
                                }
                            }
                        }
                    }
                }
                3 => {
                    if let Some(voice) = &item.voice_item {
                        let transcript = voice
                            .text
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        if let Some(ref tr) = transcript {
                            text_parts.push(tr.clone());
                        }
                        if let Some(media) = &voice.media {
                            if let Ok(path) = download_inbound_media(
                                &self.http,
                                media,
                                None,
                                &download_dir,
                                "voice.silk",
                            )
                            .await
                            {
                                attachments.push(Attachment {
                                    kind: AttachmentKind::Audio,
                                    filename: "voice.silk".into(),
                                    path,
                                    mime_type: Some("audio/silk".into()),
                                    transcript,
                                });
                            }
                        }
                    }
                }
                4 => {
                    if let Some(file) = &item.file_item {
                        if let Some(media) = &file.media {
                            let suggested = file.file_name.as_deref().unwrap_or("file.bin");
                            if let Ok(path) = download_inbound_media(
                                &self.http,
                                media,
                                None,
                                &download_dir,
                                suggested,
                            )
                            .await
                            {
                                attachments.push(Attachment {
                                    kind: AttachmentKind::from_path(&path),
                                    filename: suggested.to_string(),
                                    path,
                                    mime_type: None,
                                    transcript: None,
                                });
                            }
                        }
                    }
                }
                5 => {
                    if let Some(video) = &item.video_item {
                        if let Some(media) = &video.media {
                            if let Ok(path) = download_inbound_media(
                                &self.http,
                                media,
                                None,
                                &download_dir,
                                "video.mp4",
                            )
                            .await
                            {
                                attachments.push(Attachment {
                                    kind: AttachmentKind::Video,
                                    filename: "video.mp4".into(),
                                    path,
                                    mime_type: Some("video/mp4".into()),
                                    transcript: None,
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let text = text_parts.join("\n");
        if text.is_empty() && attachments.is_empty() {
            return Ok(None);
        }

        let message_id = raw
            .message_id
            .or(raw.msg_id)
            .or(raw.svr_id)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let timestamp = raw
            .create_time_ms
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or_else(Utc::now);

        Ok(Some(InboundMessage {
            message_id,
            target,
            sender_id: raw.from_user_id,
            sender_name: None,
            text,
            attachments,
            quote_message_id,
            quote_text,
            timestamp,
            is_group,
            mentioned_bot: !is_group,
        }))
    }
}

#[async_trait]
impl ImChannel for WeChatChannel {
    fn id(&self) -> &'static str {
        "wechat"
    }

    fn display_name(&self) -> &'static str {
        "微信 (WeChat iLink)"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            stream_mode: StreamMode::None,
            buttons: ButtonMode::None,
            supports_typing: true,
            supports_media_send: true,
            supports_quote: true,
            supports_qr_login: true,
            max_text_chars: MAX_TEXT_CHARS,
            max_file_bytes: MAX_MEDIA_BYTES,
            reply_window_quota: Some(QUOTA_PER_TOKEN),
        }
    }

    async fn status(&self) -> ChannelStatus {
        let state = self.auth_state.read().await.clone();
        let active_account_id = self
            .state
            .list_channel_accounts("wechat")
            .await
            .into_iter()
            .next()
            .map(|a| a.account_id);
        let connected = matches!(state, AuthState::Connected { .. });
        ChannelStatus {
            channel_id: self.id().to_string(),
            display_name: self.display_name().to_string(),
            connected,
            state,
            capabilities: self.capabilities(),
            active_account_id,
        }
    }

    async fn start(
        &self,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()> {
        // Hot-reloading multi-account supervisor:
        // Periodically syncs newly scanned accounts from disk (e.g. when a 2nd user runs
        // `dcl im login wechat` while `dcl im run` is already running) and spawns an
        // independent `poll_account_loop` per account.
        let mut active: HashMap<String, (String, CancellationToken)> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(2));

        // Ensure we have the latest accounts on startup.
        let _ = self.state.sync_accounts_from_disk().await;

        loop {
            let accounts = self.load_all_accounts().await.unwrap_or_default();
            let current_ids: std::collections::HashSet<String> =
                accounts.iter().map(|a| a.account_id.clone()).collect();

            // Stop poll loops for accounts that were disconnected.
            let removed: Vec<String> = active
                .keys()
                .filter(|id| !current_ids.contains(*id))
                .cloned()
                .collect();
            for id in removed {
                if let Some((_, child_cancel)) = active.remove(&id) {
                    child_cancel.cancel();
                }
            }

            // Spawn poll loops for newly logged-in accounts (or accounts whose token refreshed).
            let mut spawned_any = false;
            for account in &accounts {
                let needs_spawn = match active.get(&account.account_id) {
                    None => true,
                    Some((tok, child)) => tok != &account.bot_token || child.is_cancelled(),
                };
                if needs_spawn {
                    if let Some((_, old_cancel)) = active.remove(&account.account_id) {
                        old_cancel.cancel();
                    }
                    let child_cancel = cancel.child_token();
                    active.insert(
                        account.account_id.clone(),
                        (account.bot_token.clone(), child_cancel.clone()),
                    );
                    let acc_clone = account.clone();
                    let tx_c = tx.clone();
                    let http = self.http.clone();
                    let state = self.state.clone();
                    let media_dir = self.media_dir.clone();
                    let acc_id = acc_clone.account_id.clone();
                    let user_label = acc_clone
                        .ilink_user_id
                        .clone()
                        .unwrap_or_else(|| "-".to_string());
                    println!(
                        "[IM WeChat] Polling active for account_id={acc_id} user={user_label}"
                    );
                    tokio::spawn(async move {
                        let worker = WeChatChannel {
                            http,
                            state: state.clone(),
                            quota: QuotaLedger::new(state),
                            media_dir,
                            auth_state: RwLock::new(AuthState::Connecting),
                            typing_tickets: Mutex::new(HashMap::new()),
                            paused_until: Mutex::new(HashMap::new()),
                        };
                        if let Err(e) = worker
                            .poll_account_loop(acc_clone, tx_c, child_cancel)
                            .await
                        {
                            tracing::warn!(module = "IM_WeChat", account = %acc_id, "Account poll loop stopped: {e}");
                        }
                    });
                    spawned_any = true;
                }
            }

            if spawned_any && !accounts.is_empty() {
                let primary = &accounts[0];
                let connected_state = AuthState::Connected {
                    account_id: primary.account_id.clone(),
                    display_name: if accounts.len() > 1 {
                        Some(format!("{} accounts", accounts.len()))
                    } else {
                        primary.ilink_user_id.clone()
                    },
                };
                *self.auth_state.write().await = connected_state.clone();
                let _ = tx
                    .send(InboundEvent::AuthStateChanged {
                        channel_id: "wechat".into(),
                        state: connected_state,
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

        for (_, (_, child_cancel)) in active.drain() {
            child_cancel.cancel();
        }
        *self.auth_state.write().await = AuthState::Disconnected { reason: None };
        Ok(())
    }

    async fn send(&self, target: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
        // Strict per-account lookup: only send via target.account_id's own token.
        let account = self.load_account(&target.account_id).await?;
        let conv_key = target.conversation_key();

        if msg.proactive && self.quota.is_exhausted(&conv_key).await {
            return Err(ImError::ReplyWindowClosed(
                "local 10-message context_token quota exhausted".into(),
            ));
        }

        let context_token = self.state.get_context_token(&conv_key).await;
        let mut last_receipt = None;

        // Send text item first if present.
        if !msg.text.trim().is_empty() {
            let item = MessageItem {
                item_type: 1,
                text_item: Some(TextItem { text: msg.text }),
                ..Default::default()
            };
            let receipt = self
                .send_raw_items(
                    &account,
                    &target.chat_id,
                    context_token.as_deref(),
                    vec![item],
                )
                .await?;
            if self.quota.record_send(&conv_key).await.unwrap_or(false) {
                let warn_item = MessageItem {
                    item_type: 1,
                    text_item: Some(TextItem {
                        text: quota_warning_text().to_string(),
                    }),
                    ..Default::default()
                };
                let _ = self
                    .send_raw_items(
                        &account,
                        &target.chat_id,
                        context_token.as_deref(),
                        vec![warn_item],
                    )
                    .await;
                let _ = self.quota.record_send(&conv_key).await;
            }
            last_receipt = Some(receipt);
        }

        // Upload & send each attachment as its own item.
        for att in &msg.attachments {
            let item =
                upload_and_build_item(&self.http, &account, &target.chat_id, &att.path, att.kind)
                    .await?;
            let receipt = self
                .send_raw_items(
                    &account,
                    &target.chat_id,
                    context_token.as_deref(),
                    vec![item],
                )
                .await?;
            let _ = self.quota.record_send(&conv_key).await;
            last_receipt = Some(receipt);
        }

        last_receipt.ok_or_else(|| ImError::Protocol("cannot send empty WeChat message".into()))
    }

    async fn set_typing(&self, target: &ChatTarget, active: bool) -> ImResult<()> {
        let Ok(account) = self.load_account(&target.account_id).await else {
            return Ok(());
        };

        let ticket_key = (target.account_id.clone(), target.chat_id.clone());
        let ticket = {
            let cached = self.typing_tickets.lock().await.get(&ticket_key).cloned();
            if let Some(t) = cached {
                t
            } else {
                // `getconfig` REQUIRES `{ ilink_user_id }` or silently returns `ret: -2`.
                let req = json!({
                    "ilink_user_id": target.chat_id,
                    "base_info": ILinkHttpClient::base_info(),
                });
                let resp: GetConfigResponse = match self
                    .http
                    .post_json(
                        &account.base_url,
                        "ilink/bot/getconfig",
                        Some(&account.bot_token),
                        &req,
                        CONFIG_TIMEOUT,
                    )
                    .await
                {
                    Ok(r) => r,
                    Err(_) => return Ok(()),
                };
                let Some(t) = resp.typing_ticket.filter(|s| !s.is_empty()) else {
                    return Ok(());
                };
                self.typing_tickets
                    .lock()
                    .await
                    .insert(ticket_key, t.clone());
                t
            }
        };

        let status = if active { 1 } else { 2 };
        let req = json!({
            "ilink_user_id": target.chat_id,
            "typing_ticket": ticket,
            "status": status,
            "base_info": ILinkHttpClient::base_info(),
        });
        let _ = self
            .http
            .post_json::<_, ApiStatusResponse>(
                &account.base_url,
                "ilink/bot/sendtyping",
                Some(&account.bot_token),
                &req,
                CONFIG_TIMEOUT,
            )
            .await;
        Ok(())
    }

    async fn start_login(&self) -> ImResult<LoginSession> {
        Ok(spawn_qr_login(self.http.clone(), self.state.clone()))
    }

    async fn disconnect(&self) -> ImResult<()> {
        let accounts = self.state.list_channel_accounts("wechat").await;
        for a in accounts {
            let _ = self.state.remove_account("wechat", &a.account_id).await;
        }
        *self.auth_state.write().await = AuthState::Disconnected {
            reason: Some("disconnected by user".into()),
        };
        Ok(())
    }
}
