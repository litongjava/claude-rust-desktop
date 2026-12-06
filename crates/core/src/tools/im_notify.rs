//! Built-in `ImNotify` tool: lets DeepSeek Code list connected IM platforms/users
//! and proactively push text or local files to a selected platform & recipient.

use anyhow::{bail, Result};
use chrono::Utc;
use deepseek_code_im::channel::{Attachment, AttachmentKind, ChatTarget, ImChannel, OutboundMessage};
use deepseek_code_im::channels::dingtalk::DingTalkChannel;
use deepseek_code_im::channels::feishu::FeishuChannel;
use deepseek_code_im::channels::qq::{QqAccount, QqChannel};
use deepseek_code_im::channels::slack::SlackChannel;
use deepseek_code_im::channels::telegram::TelegramChannel;
use deepseek_code_im::channels::{is_builtin, normalize_channel_id, BUILTIN_CHANNELS};
use deepseek_code_im::channels::wechat::{WeChatAccount, WeChatChannel};
use deepseek_code_im::state::{ImStateStore, PendingNotification};
use deepseek_code_im::ImError;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const IM_NOTIFY_NAME: &str = "ImNotify";

pub(super) fn definition() -> super::ToolDefinition {
    super::ToolDefinition {
        summary: Some("List connected IM platforms/users and push messages or files to a selected IM recipient.".into()),
        name: IM_NOTIFY_NAME.into(),
        description: "Send proactive notifications or files to connected IM platforms (e.g. WeChat iLink) and selected users. Always call with action='list_targets' first when you don't know which platform/account/user to target.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list_targets", "send"],
                    "description": "Use 'list_targets' to inspect connected IM platforms, accounts, and known recipients; use 'send' to push a message or file."
                },
                "channel": {
                    "type": "string",
                    "description": "Target IM channel ID (e.g. 'wechat'). Optional if only one channel is connected."
                },
                "account_id": {
                    "type": "string",
                    "description": "Target bot account_id (required when multiple accounts are logged in on the same channel)."
                },
                "chat_id": {
                    "type": "string",
                    "description": "Target user/chat ID (e.g. WeChat ilink_user_id). Optional if only one recipient exists for the account."
                },
                "text": {
                    "type": "string",
                    "description": "Message text to push."
                },
                "file_path": {
                    "type": "string",
                    "description": "Optional path to a local file (image, video, or document) to send."
                }
            },
            "required": ["action"]
        }),
    }
}

fn resolve_im_dir() -> Result<PathBuf> {
    let data_dir = crate::runtime::resolve_default_data_dir()?;
    let target = crate::data_layout::DataLayout::from_root(&data_dir)
        .state_root()
        .join("im");
    let legacy_state = data_dir.join("im").join("state.json");
    let target_state = target.join("state.json");
    if legacy_state.exists() && !target_state.exists() {
        let _ = std::fs::create_dir_all(&target);
        let _ = std::fs::rename(&legacy_state, &target_state);
    }
    Ok(target)
}

pub(super) async fn execute(input: Value, cwd: &str) -> Result<Value> {
    deepseek_code_im::i18n::set_language_source(crate::config::ui_language::is_chinese);
    let action = input["action"]
        .as_str()
        .unwrap_or("list_targets")
        .trim()
        .to_ascii_lowercase();

    let im_dir = resolve_im_dir()?;
    let state = Arc::new(ImStateStore::open(im_dir.join("state.json"))?);
    let _ = state.sync_accounts_from_disk().await;

    match action.as_str() {
        "list_targets" => list_targets(&state).await,
        "send" => send_message(&state, &im_dir.join("media"), &input, cwd).await,
        other => bail!("Unknown ImNotify action '{other}'; expected 'list_targets' or 'send'"),
    }
}

async fn list_targets(state: &Arc<ImStateStore>) -> Result<Value> {
    let snapshot = state.read(|s| s.clone()).await;

    let mut accounts = Vec::new();
    let mut recipients = Vec::new();
    let mut seen_targets = BTreeSet::new();

    for acc in snapshot.accounts.values() {
        accounts.push(json!({
            "channel": acc.channel_id,
            "account_id": acc.account_id,
            "display_name": acc.display_name,
        }));

        // Default user target from WeChatAccount.ilink_user_id if present.
        if acc.channel_id == "wechat" {
            if let Ok(wa) = serde_json::from_value::<WeChatAccount>(acc.data.clone()) {
                if let Some(uid) = wa.ilink_user_id.filter(|s| !s.is_empty()) {
                    let key = format!("wechat:{}:{uid}", acc.account_id);
                    if seen_targets.insert(key.clone()) {
                        recipients.push(json!({
                            "channel": "wechat",
                            "account_id": acc.account_id,
                            "chat_id": uid,
                            "display_name": acc.display_name,
                            "has_reply_window": snapshot.context_tokens.contains_key(&key),
                        }));
                    }
                }
            }
        }
    }

    // Also surface any chats seen in bindings or context_tokens.
    for conv_key in snapshot
        .bindings
        .keys()
        .chain(snapshot.context_tokens.keys())
    {
        if !seen_targets.insert(conv_key.clone()) {
            continue;
        }
        let parts: Vec<&str> = conv_key.splitn(4, ':').collect();
        if parts.len() >= 3 {
            recipients.push(json!({
                "channel": parts[0],
                "account_id": parts[1],
                "chat_id": parts[2],
                "thread_id": parts.get(3).copied(),
                "has_reply_window": snapshot.context_tokens.contains_key(conv_key),
            }));
        }
    }

    Ok(json!({
        "connected_accounts": accounts,
        "recipients": recipients,
    }))
}

async fn send_message(
    state: &Arc<ImStateStore>,
    media_dir: &Path,
    input: &Value,
    cwd: &str,
) -> Result<Value> {
    let text = input["text"].as_str().unwrap_or("").trim().to_string();
    let file_path_raw = input["file_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if text.is_empty() && file_path_raw.is_none() {
        bail!("ImNotify(send) requires at least 'text' or 'file_path'");
    }

    let channel_id = normalize_channel_id(
        input["channel"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("wechat"),
    );

    if !is_builtin(&channel_id) {
        bail!(
            "Unsupported channel '{channel_id}'. Built-in channels: {}.",
            BUILTIN_CHANNELS.join(", ")
        );
    }

    let accounts = state.list_channel_accounts(&channel_id).await;
    if accounts.is_empty() {
        bail!("No {channel_id} account is configured. Run `dcl im login {channel_id}` first.");
    }

    let requested_account = input["account_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let account_record = match requested_account {
        Some(id) => accounts
            .into_iter()
            .find(|a| a.account_id == id || a.display_name.as_deref() == Some(id))
            .ok_or_else(|| anyhow::anyhow!("{channel_id} account '{id}' not found"))?,
        None if accounts.len() == 1 => accounts.into_iter().next().unwrap(),
        None => {
            let choices: Vec<_> = accounts
                .iter()
                .map(|a| json!({ "account_id": a.account_id, "user": a.display_name }))
                .collect();
            return Ok(json!({
                "status": "ambiguous_target",
                "message": format!("Multiple {channel_id} accounts are configured. Please specify 'account_id' (and optionally 'chat_id')."),
                "accounts": choices,
            }));
        }
    };

    let default_chat_id = match channel_id.as_str() {
        "wechat" => serde_json::from_value::<WeChatAccount>(account_record.data.clone())
            .ok()
            .and_then(|wa| wa.ilink_user_id),
        // The QQ user who bound the bot by QR code.
        "qq" => serde_json::from_value::<QqAccount>(account_record.data.clone())
            .ok()
            .and_then(|account| account.owner_openid)
            .map(|openid| format!("user:{openid}")),
        _ => None,
    };

    let chat_id = input["chat_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(default_chat_id)
        .ok_or_else(|| anyhow::anyhow!("chat_id is required for {channel_id}"))?;

    let target = ChatTarget {
        channel_id: channel_id.clone(),
        account_id: account_record.account_id.clone(),
        chat_id: chat_id.clone(),
        thread_id: None,
    };

    let mut msg = OutboundMessage {
        text: text.clone(),
        proactive: true,
        ..Default::default()
    };

    let mut resolved_file: Option<PathBuf> = None;
    if let Some(raw_p) = file_path_raw {
        let p = Path::new(raw_p);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(cwd).join(p)
        };
        if !full.is_file() {
            bail!("Attachment file not found: {}", full.display());
        }
        let filename = full
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        msg.attachments.push(Attachment {
            kind: AttachmentKind::from_path(&full),
            path: full.clone(),
            filename,
            mime_type: None,
            transcript: None,
        });
        resolved_file = Some(full);
    }

    let sender: Box<dyn ImChannel> = match channel_id.as_str() {
        "wechat" => Box::new(WeChatChannel::new(state.clone(), media_dir.to_path_buf())?),
        "feishu" => Box::new(FeishuChannel::feishu(state.clone())?),
        "lark" => Box::new(FeishuChannel::lark(state.clone())?),
        "dingtalk" => Box::new(DingTalkChannel::new(state.clone())?),
        "telegram" => Box::new(TelegramChannel::new(state.clone())?),
        "slack" => Box::new(SlackChannel::new(state.clone())?),
        "qq" => Box::new(QqChannel::new(state.clone())?),
        _ => unreachable!(),
    };
    match sender.send(&target, msg).await {
        Ok(receipt) => Ok(json!({
            "status": "sent",
            "channel": channel_id,
            "account_id": target.account_id,
            "chat_id": target.chat_id,
            "message_id": receipt.message_id,
            "sent_at": receipt.sent_at.to_rfc3339(),
        })),
        Err(ImError::ReplyWindowClosed(reason)) => {
            state
                .enqueue_pending_notification(PendingNotification {
                    id: uuid::Uuid::new_v4().to_string(),
                    target: target.clone(),
                    text,
                    file_path: resolved_file,
                    created_at: Utc::now(),
                })
                .await?;
            Ok(json!({
                "status": "queued",
                "channel": channel_id,
                "account_id": target.account_id,
                "chat_id": target.chat_id,
                "reason": reason,
                "message": "Reply window is currently closed; message has been queued and will be delivered automatically on the user's next message.",
            }))
        }
        Err(e) => bail!("Failed to send IM message: {e}"),
    }
}
