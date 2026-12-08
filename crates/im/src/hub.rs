//! `ImHub`: shared, channel-agnostic IM runtime for `deepseek-code`.
//!
//! Responsibilities:
//! - Registry and lifecycle management of all built-in [`ImChannel`] instances.
//! - Inbound event pipeline: deduplication, sender allowlist & group-mention guard,
//!   pending notification flush, pending approval/question settlement, slash-command
//!   routing, and agent turn execution.
//! - Capability-driven degradation: streaming edit vs final reply, native buttons vs
//!   numbered text prompts, and reply overflow (> `max_reply_chars`) split by paragraph.

use crate::i18n::t;
use crate::agent_port::{
    AgentPort, AgentTurnEvent, ImRestartRequest, PermissionDecision, PromptInput, PromptMode,
    PromptOrigin, RestartSupport,
};
use crate::channel::{
    ActionButton, Attachment, AttachmentKind, ButtonMode, CardActionEvent, ChannelStatus,
    ChatTarget, ImChannel, InboundEvent, InboundMessage, LoginSession, OutboundMessage, StreamMode,
};
use crate::interactions::{
    format_approval_prompt, format_question_prompt, InteractionManager, InteractionResolution,
};
use crate::router::{RouteOutcome, SessionRouter};
use crate::state::{ImStateStore, PendingNotification};
use crate::{ImError, ImResult};
use chrono::Utc;
use futures::StreamExt;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

const TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const STREAM_EDIT_MIN_INTERVAL: Duration = Duration::from_millis(600);

pub struct ImHub {
    agent: Arc<dyn AgentPort>,
    state: Arc<ImStateStore>,
    interactions: Arc<InteractionManager>,
    router: Arc<SessionRouter>,
    channels: RwLock<HashMap<String, Arc<dyn ImChannel>>>,
    running: RwLock<HashMap<String, CancellationToken>>,
    /// Sessions where the user granted option 3 ("allow all permissions in this session").
    /// Strictly keyed by `session_id` so multi-user isolation is preserved.
    session_allow_all: RwLock<HashSet<String>>,
    /// Per-session execution mutex so concurrent IM messages on the same session
    /// queue cleanly instead of colliding on the session's OS execution lease.
    session_locks: RwLock<HashMap<String, Arc<Mutex<()>>>>,
    inbound_tx: mpsc::Sender<InboundEvent>,
    #[allow(dead_code)]
    media_dir: PathBuf,
}

impl ImHub {
    /// Construct a new `ImHub` and spawn its background inbound event dispatcher.
    pub fn new(
        agent: Arc<dyn AgentPort>,
        state: Arc<ImStateStore>,
        media_dir: PathBuf,
    ) -> Arc<Self> {
        let interactions = Arc::new(InteractionManager::new());
        let router = Arc::new(SessionRouter::new(agent.clone(), state.clone()));
        let (inbound_tx, mut inbound_rx) = mpsc::channel::<InboundEvent>(256);

        let hub = Arc::new(Self {
            agent,
            state,
            interactions,
            router,
            channels: RwLock::new(HashMap::new()),
            running: RwLock::new(HashMap::new()),
            session_allow_all: RwLock::new(HashSet::new()),
            session_locks: RwLock::new(HashMap::new()),
            inbound_tx,
            media_dir,
        });

        let hub_bg = hub.clone();
        tokio::spawn(async move {
            while let Some(event) = inbound_rx.recv().await {
                let h = hub_bg.clone();
                tokio::spawn(async move {
                    h.handle_event(event).await;
                });
            }
        });

        hub
    }

    pub fn state(&self) -> &Arc<ImStateStore> {
        &self.state
    }

    /// Inject an externally received event (e.g. from an HTTP webhook endpoint for
    /// Feishu, Lark, or DingTalk) into the unified `ImHub` processing pipeline.
    pub async fn inject_event(&self, event: InboundEvent) -> ImResult<()> {
        self.inbound_tx
            .send(event)
            .await
            .map_err(|_| ImError::Protocol("IM hub inbound channel closed".into()))
    }

    pub async fn register_channel(&self, channel: Arc<dyn ImChannel>) {
        self.channels
            .write()
            .await
            .insert(channel.id().to_string(), channel);
    }

    pub async fn get_channel(&self, channel_id: &str) -> ImResult<Arc<dyn ImChannel>> {
        self.channels
            .read()
            .await
            .get(channel_id)
            .cloned()
            .ok_or_else(|| ImError::ChannelNotFound(channel_id.to_string()))
    }

    pub async fn list_statuses(&self) -> Vec<ChannelStatus> {
        let channels: Vec<_> = self.channels.read().await.values().cloned().collect();
        let mut statuses = Vec::with_capacity(channels.len());
        for ch in channels {
            statuses.push(ch.status().await);
        }
        statuses.sort_by(|a, b| a.channel_id.cmp(&b.channel_id));
        statuses
    }

    /// Start a registered channel's inbound monitor loop (idempotent: stops any prior run).
    pub async fn start_channel(&self, channel_id: &str) -> ImResult<()> {
        let ch = self.get_channel(channel_id).await?;
        self.stop_channel(channel_id).await;

        let cancel = CancellationToken::new();
        self.running
            .write()
            .await
            .insert(channel_id.to_string(), cancel.clone());

        let tx = self.inbound_tx.clone();
        let cid = channel_id.to_string();
        tokio::spawn(async move {
            if let Err(err) = ch.start(tx, cancel).await {
                tracing::error!(module = "IM_Hub", channel = %cid, "Channel monitor exited with error: {err}");
            }
        });
        Ok(())
    }

    /// Stop a running channel monitor loop.
    pub async fn stop_channel(&self, channel_id: &str) {
        if let Some(cancel) = self.running.write().await.remove(channel_id) {
            cancel.cancel();
        }
    }

    /// Start an interactive QR login flow on the given channel.
    pub async fn start_login(&self, channel_id: &str) -> ImResult<LoginSession> {
        let ch = self.get_channel(channel_id).await?;
        ch.start_login().await
    }

    /// Disconnect a channel and stop its monitor.
    pub async fn disconnect_channel(&self, channel_id: &str) -> ImResult<()> {
        self.stop_channel(channel_id).await;
        let ch = self.get_channel(channel_id).await?;
        ch.disconnect().await
    }

    /// Proactively notify a target chat. If the channel rejects with
    /// [`ImError::ReplyWindowClosed`], queue the notification for delivery when
    /// the user next writes.
    pub async fn notify(
        &self,
        target: &ChatTarget,
        text: String,
        file_path: Option<PathBuf>,
    ) -> ImResult<bool> {
        let ch = self.get_channel(&target.channel_id).await?;
        let mut msg = OutboundMessage {
            text: text.clone(),
            proactive: true,
            ..Default::default()
        };
        if let Some(ref p) = file_path {
            if p.exists() {
                let filename = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                msg.attachments.push(Attachment {
                    kind: AttachmentKind::from_path(p),
                    path: p.clone(),
                    filename,
                    mime_type: None,
                    transcript: None,
                });
            }
        }

        match ch.send(target, msg).await {
            Ok(_) => Ok(true),
            Err(ImError::ReplyWindowClosed(_)) => {
                self.state
                    .enqueue_pending_notification(PendingNotification {
                        id: uuid::Uuid::new_v4().to_string(),
                        target: target.clone(),
                        text,
                        file_path,
                        created_at: Utc::now(),
                    })
                    .await?;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    async fn handle_event(self: Arc<Self>, event: InboundEvent) {
        match event {
            InboundEvent::Message(msg) => {
                if let Err(err) = self.handle_message(msg).await {
                    tracing::error!(module = "IM_Hub", "Failed to handle inbound message: {err}");
                }
            }
            InboundEvent::CardAction(action) => {
                if let Err(err) = self.handle_card_action(action).await {
                    tracing::error!(module = "IM_Hub", "Failed to handle card action: {err}");
                }
            }
            InboundEvent::AuthStateChanged { channel_id, state } => {
                tracing::info!(module = "IM_Hub", channel = %channel_id, ?state, "Channel auth state changed");
            }
        }
    }

    async fn handle_card_action(&self, action: CardActionEvent) -> ImResult<()> {
        let conv_key = action.target.conversation_key();
        // Callback format: "approve|<request_id>|allow|deny|cancel"
        let parts: Vec<&str> = action.callback_data.split('|').collect();
        if parts.len() == 3 && parts[0] == "approve" {
            let decision = match parts[2] {
                "allow" => PermissionDecision::AllowOnce,
                "allow_session" => PermissionDecision::AllowSession,
                "deny" => PermissionDecision::Deny,
                _ => PermissionDecision::Cancel,
            };
            if let Some(InteractionResolution::Approval {
                session_id,
                request_id,
                decision,
            }) = self
                .interactions
                .resolve_approval_callback(&conv_key, parts[1], decision)
                .await
            {
                if decision == PermissionDecision::AllowSession {
                    self.session_allow_all.write().await.insert(session_id.clone());
                }
                self.agent
                    .respond_permission(&session_id, &request_id, decision)
                    .await?;
                let ch = self.get_channel(&action.target.channel_id).await?;
                let ack = approval_ack(decision);
                let _ = ch.send(&action.target, OutboundMessage::text(ack)).await;
            }
        }
        Ok(())
    }

    async fn handle_message(&self, msg: InboundMessage) -> ImResult<()> {
        let channel_id = &msg.target.channel_id;
        let ch = self.get_channel(channel_id).await?;

        // 1. Deduplicate replayed messages
        if self.state.mark_seen(channel_id, &msg.message_id).await? {
            tracing::debug!(module = "IM_Hub", channel = %channel_id, msg_id = %msg.message_id, "Dropping duplicate message");
            return Ok(());
        }

        // 2. Sender allowlist & group-mention policy
        let (allowed, require_mention, max_reply_chars) = self
            .state
            .read(|s| {
                let list = s.settings.allowed_senders.get(channel_id);
                let ok = match list {
                    Some(ids) if !ids.is_empty() => ids.iter().any(|id| id == &msg.sender_id),
                    _ => true,
                };
                (ok, s.settings.group_require_mention, s.settings.max_reply_chars)
            })
            .await;

        if !allowed {
            tracing::warn!(module = "IM_Hub", channel = %channel_id, sender = %msg.sender_id, "Blocked unauthorized sender");
            return Ok(());
        }
        if msg.is_group && require_mention && !msg.mentioned_bot {
            return Ok(());
        }

        // 3. Flush any pending proactive notifications now that reply window is open
        self.flush_pending_notifications(&ch, &msg.target).await;

        let conv_key = msg.target.conversation_key();

        // 4. If a pending approval/question exists and user sent text, settle it first
        if msg.attachments.is_empty() && !msg.text.trim().is_empty() {
            if let Some(resolution) = self
                .interactions
                .try_resolve_text(&conv_key, &msg.text)
                .await
            {
                match resolution {
                    InteractionResolution::Approval {
                        session_id,
                        request_id,
                        decision,
                    } => {
                        if decision == PermissionDecision::AllowSession {
                            self.session_allow_all.write().await.insert(session_id.clone());
                        }
                        self.agent
                            .respond_permission(&session_id, &request_id, decision)
                            .await?;
                        let ack = approval_ack(decision);
                        let _ = ch.send(&msg.target, OutboundMessage::text(ack)).await;
                        return Ok(());
                    }
                    InteractionResolution::Question {
                        session_id,
                        request_id,
                        answer,
                    } => {
                        self.agent
                            .respond_question(&session_id, &request_id, answer)
                            .await?;
                        let _ = ch
                            .send(&msg.target, OutboundMessage::text(t("✅ Got your answer, continuing…", "✅ 已收到你的回答，继续执行中…")))
                            .await;
                        return Ok(());
                    }
                    InteractionResolution::Reprompt(prompt) => {
                        let _ = ch.send(&msg.target, OutboundMessage::text(prompt)).await;
                        return Ok(());
                    }
                }
            }
        }

        // 5. Route slash commands vs agent prompt
        match self
            .router
            .route(&msg.target, &msg.text, !msg.attachments.is_empty())
            .await?
        {
            RouteOutcome::Reply(reply) => {
                self.send_and_cache(&ch, &msg.target, OutboundMessage::text(reply))
                    .await?;
                Ok(())
            }
            RouteOutcome::Prompt {
                session_id,
                workspace_path,
                mode,
                notice,
            } => {
                if let Some(n) = notice {
                    let _ = self
                        .send_and_cache(&ch, &msg.target, OutboundMessage::text(n))
                        .await;
                }

                // Resolve quote text if channel only gave us quote_message_id
                let quote_text = match (&msg.quote_text, &msg.quote_message_id) {
                    (Some(t), _) if !t.is_empty() => Some(t.clone()),
                    (_, Some(qid)) => self
                        .state
                        .lookup_sent(&conv_key, qid)
                        .await
                        .map(|r| r.text),
                    _ => None,
                };

                let prompt_origin = PromptOrigin {
                    channel_id: msg.target.channel_id.clone(),
                    account_id: msg.target.account_id.clone(),
                    is_group: msg.is_group,
                    sender_id: msg.sender_id.clone(),
                    sender_name: msg.sender_name.clone(),
                };

                self.execute_turn(
                    ch,
                    msg.target,
                    session_id,
                    PromptInput {
                        text: msg.text,
                        attachments: msg.attachments,
                        mode,
                        workspace_path,
                        quote_text,
                        origin: Some(prompt_origin),
                    },
                    max_reply_chars,
                )
                .await
            }
        }
    }

    async fn session_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        if let Some(lock) = self.session_locks.read().await.get(session_id) {
            return lock.clone();
        }
        let mut locks = self.session_locks.write().await;
        locks
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn execute_turn(
        &self,
        ch: Arc<dyn ImChannel>,
        target: ChatTarget,
        session_id: String,
        input: PromptInput,
        max_reply_chars: usize,
    ) -> ImResult<()> {
        let lock = self.session_lock(&session_id).await;
        let _session_guard = lock.lock_owned().await;

        let caps = ch.capabilities();
        let conv_key = target.conversation_key();

        // Spawn periodic typing refresh if supported
        let typing_cancel = CancellationToken::new();
        if caps.supports_typing {
            let ch_t = ch.clone();
            let target_t = target.clone();
            let cancel_t = typing_cancel.clone();
            tokio::spawn(async move {
                let _ = ch_t.set_typing(&target_t, true).await;
                let mut tick = tokio::time::interval(TYPING_REFRESH_INTERVAL);
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = cancel_t.cancelled() => {
                            let _ = ch_t.set_typing(&target_t, false).await;
                            break;
                        }
                        _ = tick.tick() => {
                            let _ = ch_t.set_typing(&target_t, true).await;
                        }
                    }
                }
            });
        }

        let workspace_for_restart = input.workspace_path.clone();
        let mut stream = match self.agent.prompt(&session_id, input).await {
            Ok(s) => s,
            Err(err) => {
                typing_cancel.cancel();
                let _ = ch
                    .send(&target, OutboundMessage::text(crate::tf!("❌ Failed: {err}", "❌ 执行失败：{err}")))
                    .await;
                return Err(err);
            }
        };

        let mut accumulated = String::new();
        let mut completed = false;
        let mut restart_requested: Option<(bool, Option<String>)> = None;
        let mut live_receipt = None;
        let mut last_edit = Instant::now() - STREAM_EDIT_MIN_INTERVAL;
        // Mid-turn intermediate progress budget (bounded on quota-limited channels like WeChat).
        let max_intermediate = if caps.reply_window_quota.is_some() { 3usize } else { 12usize };
        let mut intermediate_sent = 0usize;
        let mut flushed_any_intermediate = false;

        while let Some(ev) = stream.next().await {
            match ev {
                AgentTurnEvent::TextDelta(delta) => {
                    accumulated.push_str(&delta);
                    if caps.stream_mode != StreamMode::None
                        && last_edit.elapsed() >= STREAM_EDIT_MIN_INTERVAL
                        && !accumulated.trim().is_empty()
                    {
                        let preview = truncate_chars(&accumulated, caps.max_text_chars.min(max_reply_chars));
                        match &live_receipt {
                            None => {
                                if let Ok(r) = ch.send(&target, OutboundMessage::text(preview)).await {
                                    live_receipt = Some(r);
                                }
                            }
                            Some(r) => {
                                let _ = ch.edit(&target, r, OutboundMessage::text(preview)).await;
                            }
                        }
                        last_edit = Instant::now();
                    }
                }
                AgentTurnEvent::ThinkingDelta(_) => {
                    // Explicitly filtered out from IM replies (mirrors dsh-wechat POSTMORTEM).
                }
                AgentTurnEvent::ToolStarted { .. } => {
                    // On non-streaming channels (e.g. WeChat), flush any real intermediate
                    // assistant explanation written before a tool call, but do NOT send
                    // synthetic tool-status notifications.
                    if caps.stream_mode == StreamMode::None && intermediate_sent < max_intermediate {
                        let pending_text = accumulated.trim().to_string();
                        if !pending_text.is_empty() {
                            let to_send = truncate_chars(&pending_text, caps.max_text_chars.min(max_reply_chars));
                            if self.send_and_cache(&ch, &target, OutboundMessage::text(to_send)).await.is_ok() {
                                accumulated.clear();
                                intermediate_sent += 1;
                                flushed_any_intermediate = true;
                            }
                        }
                    }
                }
                AgentTurnEvent::ApprovalRequested {
                    request_id,
                    tool_use_id,
                    tool_name,
                    input,
                } => {
                    // If user previously selected option 3 for THIS session, auto-approve immediately.
                    if self.session_allow_all.read().await.contains(&session_id) {
                        let _ = self
                            .agent
                            .respond_permission(&session_id, &request_id, PermissionDecision::AllowOnce)
                            .await;
                        continue;
                    }
                    self.interactions
                        .register_approval(
                            conv_key.clone(),
                            session_id.clone(),
                            request_id.clone(),
                            tool_use_id,
                            tool_name.clone(),
                            input.clone(),
                        )
                        .await;
                    let mut out = OutboundMessage::text(format_approval_prompt(&tool_name, &input));
                    if caps.buttons == ButtonMode::NativeCallback {
                        out.buttons = vec![
                            ActionButton {
                                label: t("Allow once", "允许一次").into(),
                                callback_data: format!("approve|{request_id}|allow"),
                                primary: true,
                                danger: false,
                            },
                            ActionButton {
                                label: t("Allow all this session", "本会话全部允许").into(),
                                callback_data: format!("approve|{request_id}|allow_session"),
                                primary: false,
                                danger: false,
                            },
                            ActionButton {
                                label: t("Deny", "拒绝").into(),
                                callback_data: format!("approve|{request_id}|deny"),
                                primary: false,
                                danger: true,
                            },
                        ];
                    }
                    let _ = ch.send(&target, out).await;
                }
                AgentTurnEvent::QuestionRequested {
                    request_id,
                    tool_use_id,
                    question,
                    options,
                    multi_select,
                } => {
                    self.interactions
                        .register_question(
                            conv_key.clone(),
                            session_id.clone(),
                            request_id,
                            tool_use_id,
                            question.clone(),
                            options.clone(),
                            multi_select,
                        )
                        .await;
                    let text = format_question_prompt(&question, &options, multi_select);
                    let _ = ch.send(&target, OutboundMessage::text(text)).await;
                }
                AgentTurnEvent::TurnCompleted { full_text, .. } => {
                    completed = true;
                    if !flushed_any_intermediate && !full_text.trim().is_empty() {
                        accumulated = full_text;
                    }
                    break;
                }
                AgentTurnEvent::RestartRequested {
                    auto_continue,
                    reason,
                } => {
                    restart_requested = Some((auto_continue, reason));
                }
                AgentTurnEvent::TurnFailed { error } => {
                    accumulated = crate::tf!("❌ Error: {error}", "❌ 执行出错：{error}");
                    break;
                }
                AgentTurnEvent::TurnStarted { .. }
                | AgentTurnEvent::ToolFinished { .. } => {}
            }
        }

        typing_cancel.cancel();
        // Drop the turn stream explicitly so any ExecutionLease held by the stream
        // is released before `_session_guard` wakes the next queued turn.
        drop(stream);
        let _ = self.interactions.clear(&conv_key).await;

        let final_text = accumulated.trim().to_string();
        if !final_text.is_empty() {
            let effective_limit = caps.max_text_chars.min(max_reply_chars);
            let mut handled_custom = false;
            if completed && caps.stream_mode == StreamMode::None {
                if let Some(messages) = ch.format_final_reply(&final_text, effective_limit) {
                    for msg in messages {
                        self.send_and_cache(&ch, &target, msg).await?;
                    }
                    handled_custom = true;
                }
            }
            if !handled_custom {
                if final_text.chars().count() > effective_limit {
                    let chunks = split_by_paragraphs(&final_text, effective_limit);
                    if let Some(receipt) = live_receipt {
                        let mut iter = chunks.into_iter();
                        if let Some(first) = iter.next() {
                            let _ = ch.edit(&target, &receipt, OutboundMessage::text(first.clone())).await;
                            let _ = self
                                .state
                                .record_sent(&conv_key, receipt.message_id, first)
                                .await;
                            for chunk in iter {
                                self.send_and_cache(&ch, &target, OutboundMessage::text(chunk))
                                    .await?;
                            }
                        }
                    } else {
                        for chunk in chunks {
                            self.send_and_cache(&ch, &target, OutboundMessage::text(chunk))
                                .await?;
                        }
                    }
                } else if let Some(receipt) = live_receipt {
                    let _ = ch.edit(&target, &receipt, OutboundMessage::text(final_text.clone())).await;
                    let _ = self
                        .state
                        .record_sent(&conv_key, receipt.message_id, final_text)
                        .await;
                } else {
                    self.send_and_cache(&ch, &target, OutboundMessage::text(final_text))
                        .await?;
                }
            }
        }

        if let Some((auto_continue, reason)) = restart_requested {
            let req = ImRestartRequest {
                target: target.clone(),
                session_id: Some(session_id.clone()),
                workspace_path: workspace_for_restart,
                auto_continue,
                reason,
            };
            match self.agent.request_restart(req).await? {
                RestartSupport::Scheduled => {
                    let notice = if auto_continue {
                        t(
                            "🔄 Restarting `dcl im run`… will automatically continue this session once back online.",
                            "🔄 正在重启 `dcl im run`，重启完成后将自动继续当前会话…",
                        )
                    } else {
                        t("🔄 Restarting `dcl im run`…", "🔄 正在重启 `dcl im run`…")
                    };
                    let _ = self
                        .send_and_cache(&ch, &target, OutboundMessage::text(notice))
                        .await;
                }
                RestartSupport::Unsupported(msg) => {
                    let _ = self
                        .send_and_cache(&ch, &target, OutboundMessage::text(msg))
                        .await;
                }
            }
        }

        Ok(())
    }

    /// Execute the post-restart notification or automatic `/continue` turn after a
    /// `dcl im run` process relaunches from a saved [`ImRestartRequest`].
    pub async fn handle_post_restart(&self, req: ImRestartRequest) -> ImResult<()> {
        let ch = self.get_channel(&req.target.channel_id).await?;
        let max_reply_chars = self.state.read(|s| s.settings.max_reply_chars).await;
        if req.auto_continue {
            if let Some(session_id) = req.session_id {
                let notice = t(
                    "✅ `dcl im run` restarted; continuing this session…",
                    "✅ `dcl im run` 已重启完成，正在自动继续当前会话…",
                );
                let _ = self
                    .send_and_cache(&ch, &req.target, OutboundMessage::text(notice))
                    .await;
                let prompt_text = match req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(reason) => format!(
                        "Restart complete ({reason}). Please continue the previous task."
                    ),
                    None => "Restart complete. Please continue the previous task.".to_string(),
                };
                return self
                    .execute_turn(
                        ch,
                        req.target,
                        session_id,
                        PromptInput {
                            text: prompt_text,
                            attachments: Vec::new(),
                            mode: PromptMode::Queue,
                            workspace_path: req.workspace_path,
                            quote_text: None,
                            origin: None,
                        },
                        max_reply_chars,
                    )
                    .await;
            }
        }
        let notice = t(
            "✅ `dcl im run` restarted and ready; waiting for your input.",
            "✅ `dcl im run` 已重启完成，等待你的输入。",
        );
        if self
            .send_and_cache(&ch, &req.target, OutboundMessage::text(notice))
            .await
            .is_err()
        {
            let _ = self
                .state
                .enqueue_pending_notification(PendingNotification {
                    id: uuid::Uuid::new_v4().to_string(),
                    target: req.target,
                    text: notice.to_string(),
                    file_path: None,
                    created_at: Utc::now(),
                })
                .await;
        }
        Ok(())
    }

    async fn send_and_cache(
        &self,
        ch: &Arc<dyn ImChannel>,
        target: &ChatTarget,
        msg: OutboundMessage,
    ) -> ImResult<()> {
        let text_copy = msg.text.clone();
        let receipt = ch.send(target, msg).await?;
        if !text_copy.is_empty() {
            let _ = self
                .state
                .record_sent(&target.conversation_key(), receipt.message_id, text_copy)
                .await;
        }
        Ok(())
    }

    async fn flush_pending_notifications(&self, ch: &Arc<dyn ImChannel>, target: &ChatTarget) {
        let Ok(due) = self.state.drain_pending_for(target).await else {
            return;
        };
        for notif in due {
            let mut msg = OutboundMessage::text(notif.text.clone());
            if let Some(ref p) = notif.file_path {
                if p.exists() {
                    let filename = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string();
                    msg.attachments.push(Attachment {
                        kind: AttachmentKind::from_path(p),
                        path: p.clone(),
                        filename,
                        mime_type: None,
                        transcript: None,
                    });
                }
            }
            if let Err(ImError::ReplyWindowClosed(_)) = ch.send(target, msg).await {
                let _ = self.state.enqueue_pending_notification(notif).await;
                break;
            }
        }
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Split `s` into chunks each at most `max_chars` Unicode scalar values long,
/// preferring paragraph boundaries (`\n\n`), then single line boundaries (`\n`),
/// and finally falling back to hard character boundaries for oversized lines.
fn split_by_paragraphs(s: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 || s.chars().count() <= max_chars {
        return vec![s.to_string()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    let flush = |chunks: &mut Vec<String>, current: &mut String, current_len: &mut usize| {
        if !current.is_empty() {
            chunks.push(std::mem::take(current));
            *current_len = 0;
        }
    };

    for raw_para in s.split("\n\n") {
        let para = raw_para.trim_matches('\n');
        if para.is_empty() {
            continue;
        }
        let para_len = para.chars().count();

        if para_len <= max_chars {
            if current_len == 0 {
                current.push_str(para);
                current_len = para_len;
            } else if current_len + 2 + para_len <= max_chars {
                current.push_str("\n\n");
                current.push_str(para);
                current_len += 2 + para_len;
            } else {
                flush(&mut chunks, &mut current, &mut current_len);
                current.push_str(para);
                current_len = para_len;
            }
            continue;
        }

        // Single paragraph exceeds `max_chars`: flush current and split by line.
        flush(&mut chunks, &mut current, &mut current_len);
        for line in para.split('\n') {
            let line_len = line.chars().count();
            if line_len <= max_chars {
                if current_len == 0 {
                    current.push_str(line);
                    current_len = line_len;
                } else if current_len + 1 + line_len <= max_chars {
                    current.push('\n');
                    current.push_str(line);
                    current_len += 1 + line_len;
                } else {
                    flush(&mut chunks, &mut current, &mut current_len);
                    current.push_str(line);
                    current_len = line_len;
                }
            } else {
                flush(&mut chunks, &mut current, &mut current_len);
                for piece in chunk_text(line, max_chars) {
                    chunks.push(piece);
                }
            }
        }
        flush(&mut chunks, &mut current, &mut current_len);
    }

    flush(&mut chunks, &mut current, &mut current_len);
    if chunks.is_empty() {
        chunks.push(s.to_string());
    }
    chunks
}

fn chunk_text(s: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 {
        return vec![s.to_string()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut count = 0;
    for ch in s.chars() {
        current.push(ch);
        count += 1;
        if count >= max_chars {
            chunks.push(std::mem::take(&mut current));
            count = 0;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn approval_ack(decision: PermissionDecision) -> &'static str {
    match decision {
        PermissionDecision::AllowOnce => t("✅ Tool call allowed.", "✅ 已允许该工具调用。"),
        PermissionDecision::AllowSession => t(
            "✅ Allowed; later tool calls in this session run without asking.",
            "✅ 已允许，本会话后续工具调用将自动放行。",
        ),
        PermissionDecision::Deny => t("❌ Tool call denied.", "❌ 已拒绝该工具调用。"),
        PermissionDecision::Cancel => t("🛑 Cancelled.", "🛑 已取消。"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_by_paragraphs_packs_paragraphs_within_limit() {
        let text = "第一段内容\n\n第二段内容\n\n第三段内容";
        let chunks = split_by_paragraphs(text, 12);
        assert_eq!(chunks, vec!["第一段内容\n\n第二段内容", "第三段内容"]);
    }

    #[test]
    fn split_by_paragraphs_splits_oversized_paragraph_by_lines() {
        let text = "line1\nline2\nline3\n\nshort";
        let chunks = split_by_paragraphs(text, 11);
        assert_eq!(chunks, vec!["line1\nline2", "line3", "short"]);
    }

    #[test]
    fn split_by_paragraphs_splits_oversized_line_by_chars() {
        let text = "一二三四五六七八九十";
        let chunks = split_by_paragraphs(text, 4);
        assert_eq!(chunks, vec!["一二三四", "五六七八", "九十"]);
    }

    #[test]
    fn split_by_paragraphs_returns_original_when_within_limit() {
        let text = "hello\n\nworld";
        assert_eq!(split_by_paragraphs(text, 100), vec![text]);
    }

    #[tokio::test]
    async fn concurrent_messages_on_same_session_queue_without_overlap() {
        use crate::agent_port::{
            ModelCatalog, ModelSelection, QuestionAnswer, SessionSummary, WorkspaceInfo,
        };
        use crate::channel::{
            AuthState, ChannelCapabilities, DeliveryReceipt,
        };
        use async_trait::async_trait;
        use futures::stream::BoxStream;
        use std::path::Path;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct SerialCheckAgent {
            in_flight: Arc<AtomicUsize>,
            max_concurrent: AtomicUsize,
            prompts_seen: Mutex<Vec<String>>,
        }

        #[async_trait]
        impl AgentPort for SerialCheckAgent {
            async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> { Ok(vec![]) }
            async fn list_sessions(&self, _: Option<&Path>) -> ImResult<Vec<SessionSummary>> { Ok(vec![]) }
            async fn create_session(&self, title: Option<&str>, ws: Option<&Path>) -> ImResult<SessionSummary> {
                Ok(SessionSummary {
                    session_id: "sess-serial".into(),
                    title: title.unwrap_or("IM Session").into(),
                    workspace_path: ws.map(|p| p.to_path_buf()),
                    updated_at: Utc::now(),
                    archived: false,
                })
            }
            async fn session_exists(&self, id: &str) -> ImResult<bool> { Ok(id == "sess-serial") }
            async fn list_models(&self, _: Option<&str>) -> ImResult<ModelCatalog> { Ok(ModelCatalog::default()) }
            async fn select_model(&self, _: &str, sel: ModelSelection) -> ImResult<ModelSelection> { Ok(sel) }
            async fn prompt(&self, _: &str, input: PromptInput) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
                let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_concurrent.fetch_max(now, Ordering::SeqCst);
                if now > 1 {
                    self.in_flight.fetch_sub(1, Ordering::SeqCst);
                    return Err(ImError::Other(anyhow::anyhow!(
                        "Session is already executing in another owner"
                    )));
                }
                self.prompts_seen.lock().await.push(input.text.clone());
                let text = input.text;
                let in_flight = self.in_flight.clone();
                let stream = futures::stream::once(async move {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let reply = format!("ok:{text}");
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    AgentTurnEvent::TurnCompleted { full_text: reply, stop_reason: None }
                });
                Ok(Box::pin(stream))
            }
            async fn cancel(&self, _: &str) -> ImResult<()> { Ok(()) }
            async fn compact(&self, _: &str) -> ImResult<String> { Ok("ok".into()) }
            async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> { Ok(()) }
            async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> { Ok(()) }
        }

        struct FakeChannel {
            sent: Mutex<Vec<OutboundMessage>>,
        }

        #[async_trait]
        impl ImChannel for FakeChannel {
            fn id(&self) -> &'static str { "wechat" }
            fn display_name(&self) -> &'static str { "WeChat" }
            fn capabilities(&self) -> ChannelCapabilities {
                ChannelCapabilities {
                    supports_media_send: true,
                    max_text_chars: 100,
                    ..Default::default()
                }
            }
            async fn status(&self) -> ChannelStatus {
                ChannelStatus {
                    channel_id: "wechat".into(),
                    display_name: "WeChat".into(),
                    connected: true,
                    state: AuthState::Connected { account_id: "acc".into(), display_name: None },
                    capabilities: self.capabilities(),
                    active_account_id: Some("acc".into()),
                }
            }
            async fn start(&self, _: mpsc::Sender<InboundEvent>, _: CancellationToken) -> ImResult<()> { Ok(()) }
            async fn start_login(&self) -> ImResult<LoginSession> { Err(ImError::Protocol("unused".into())) }
            async fn disconnect(&self) -> ImResult<()> { Ok(()) }
            async fn send(&self, _: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
                let mut sent = self.sent.lock().await;
                let id = format!("m-{}", sent.len() + 1);
                sent.push(msg);
                Ok(DeliveryReceipt { message_id: id, sent_at: Utc::now() })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(SerialCheckAgent {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_concurrent: AtomicUsize::new(0),
            prompts_seen: Mutex::new(Vec::new()),
        });
        let hub = ImHub::new(agent.clone(), state, dir.path().join("media"));
        let ch = Arc::new(FakeChannel { sent: Mutex::new(Vec::new()) });
        hub.register_channel(ch.clone()).await;

        let target = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "acc".into(),
            chat_id: "user1".into(),
            thread_id: None,
        };
        let make_msg = |id: &str, text: &str| InboundEvent::Message(InboundMessage {
            message_id: id.into(),
            target: target.clone(),
            sender_id: "user1".into(),
            sender_name: None,
            is_group: false,
            mentioned_bot: false,
            text: text.into(),
            attachments: vec![],
            quote_message_id: None,
            quote_text: None,
            timestamp: Utc::now(),
        });

        hub.inject_event(make_msg("id-1", "first")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        hub.inject_event(make_msg("id-2", "second")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(220)).await;

        assert_eq!(agent.max_concurrent.load(Ordering::SeqCst), 1);
        assert_eq!(*agent.prompts_seen.lock().await, vec!["first", "second"]);
        let texts: Vec<String> = ch.sent.lock().await.iter().map(|m| m.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("ok:first")), "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("ok:second")), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("another owner")), "{texts:?}");
    }
}
