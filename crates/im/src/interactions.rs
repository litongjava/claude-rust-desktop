//! Channel-agnostic pending interaction (tool approval & user question) manager.
//!
//! Supports both:
//! - Text-only channels (WeChat iLink): renders numbered prompts and parses
//!   bilingual allow/deny keywords or 1-based option indices.
//! - Native-button channels (Feishu / Lark / Telegram): resolves by callback ID.
//!
//! Security invariants:
//! - Every pending interaction is bound to `(conversation_key, session_id, request_id)`.
//! - One-shot resolution: resolving or cancelling removes the entry immediately.
//! - TTL expiration prevents stale replies from approving old tool calls.

use crate::i18n::t;
use crate::agent_port::{PermissionDecision, QuestionAnswer, QuestionOption};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use std::collections::HashMap;
use tokio::sync::Mutex;

/// Default expiry window for an unanswered IM approval / question.
pub const INTERACTION_TTL_SECS: i64 = 10 * 60;

#[derive(Debug, Clone)]
pub enum PendingKind {
    Approval {
        tool_use_id: String,
        tool_name: String,
        input: Value,
    },
    Question {
        tool_use_id: String,
        question: String,
        options: Vec<QuestionOption>,
        multi_select: bool,
    },
}

#[derive(Debug, Clone)]
pub struct PendingInteraction {
    pub request_id: String,
    pub session_id: String,
    pub conversation_key: String,
    pub kind: PendingKind,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Outcome of attempting to match an inbound text message against a pending interaction.
#[derive(Debug, Clone)]
pub enum InteractionResolution {
    Approval {
        session_id: String,
        request_id: String,
        decision: PermissionDecision,
    },
    Question {
        session_id: String,
        request_id: String,
        answer: QuestionAnswer,
    },
    /// User replied with unrecognized text while a pending interaction is active.
    Reprompt(String),
}

/// Format an approval request as plain text for channels without native buttons.
pub fn format_approval_prompt(tool_name: &str, input: &Value) -> String {
    let summary = summarize_tool_input(tool_name, input);
    crate::tf!(
        "⚠️ Permission request: {tool_name}\n{summary}\n\nReply:\n1. Allow once (1 / y / allow)\n2. Deny (2 / n / deny)\n3. Allow everything this session (3 / all / always)",
        "⚠️ 权限申请：{tool_name}\n{summary}\n\n请回复：\n1. 允许一次（回复 1 / y / 允许）\n2. 拒绝（回复 2 / n / 拒绝）\n3. 本会话允许所有权限（回复 3 / all / 始终允许）"
    )
}

/// Format a user question as plain text for channels without native buttons.
pub fn format_question_prompt(
    question: &str,
    options: &[QuestionOption],
    multi_select: bool,
) -> String {
    let mut out = format!("❓ {question}\n");
    for (idx, opt) in options.iter().enumerate() {
        if opt.description.is_empty() {
            out.push_str(&format!("\n{}. {}", idx + 1, opt.label));
        } else {
            out.push_str(&format!("\n{}. {} — {}", idx + 1, opt.label, opt.description));
        }
    }
    if multi_select {
        out.push_str(t(
            "\n\nReply with numbers (separate several with commas or spaces, e.g. 1,3), or type your own answer.",
            "\n\n回复数字（多选用逗号或空格分隔，如 1,3），或直接回复自定义内容。",
        ));
    } else if !options.is_empty() {
        out.push_str(t(
            "\n\nReply with an option number, or type your own answer.",
            "\n\n回复选项编号，或直接回复自定义内容。",
        ));
    }
    out
}

fn summarize_tool_input(tool_name: &str, input: &Value) -> String {
    if let Some(cmd) = input.get("command").and_then(|v| v.as_str()) {
        return crate::tf!("Command: `{}`", "命令：`{}`", truncate(cmd, 240));
    }
    if let Some(path) = input
        .get("file_path")
        .or_else(|| input.get("path"))
        .and_then(|v| v.as_str())
    {
        return crate::tf!("Path: `{}`", "路径：`{}`", truncate(path, 240));
    }
    let raw = serde_json::to_string(input).unwrap_or_default();
    if raw.is_empty() || raw == "{}" || raw == "null" {
        crate::tf!("Tool: {tool_name}", "工具：{tool_name}")
    } else {
        crate::tf!("Input: {}", "参数：{}", truncate(&raw, 240))
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

/// Bilingual parser for text-based approval replies.
pub fn parse_approval_reply(text: &str) -> Option<PermissionDecision> {
    let norm = text.trim().to_ascii_lowercase();
    match norm.as_str() {
        "1" | "y" | "yes" | "ok" | "allow" | "approve" | "允许" | "同意" | "好" | "行" | "批准"
        | "确认" | "放行" => Some(PermissionDecision::AllowOnce),
        "2" | "n" | "no" | "deny" | "reject" | "拒绝" | "不允许" | "不同意" | "否" | "不" => {
            Some(PermissionDecision::Deny)
        }
        "3" | "all" | "always" | "allow_session" | "始终允许" | "全部允许" | "本会话允许"
        | "允许所有" => Some(PermissionDecision::AllowSession),
        "cancel" | "取消" | "停止" => Some(PermissionDecision::Cancel),
        _ => None,
    }
}

/// Parser for numbered / multi-select / free-text question replies.
pub fn parse_question_reply(
    text: &str,
    options: &[QuestionOption],
    multi_select: bool,
) -> Option<QuestionAnswer> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if options.is_empty() {
        return Some(QuestionAnswer {
            selected: vec![trimmed.to_string()],
            custom_text: Some(trimmed.to_string()),
        });
    }

    // Try 1-based numeric indices (comma / whitespace / Chinese comma separated).
    let tokens: Vec<&str> = trimmed
        .split(|c: char| c.is_whitespace() || c == ',' || c == '，' || c == '、')
        .filter(|t| !t.is_empty())
        .collect();

    if !tokens.is_empty() && tokens.iter().all(|t| t.chars().all(|c| c.is_ascii_digit())) {
        let mut selected = Vec::new();
        for tok in &tokens {
            if let Ok(idx) = tok.parse::<usize>() {
                if idx >= 1 && idx <= options.len() {
                    let label = options[idx - 1].label.clone();
                    if !selected.contains(&label) {
                        selected.push(label);
                    }
                } else {
                    return None;
                }
            }
        }
        if !multi_select && selected.len() > 1 {
            return None;
        }
        if !selected.is_empty() {
            return Some(QuestionAnswer {
                selected,
                custom_text: None,
            });
        }
    }

    // Exact label match (case-insensitive)
    for opt in options {
        if opt.label.eq_ignore_ascii_case(trimmed) {
            return Some(QuestionAnswer {
                selected: vec![opt.label.clone()],
                custom_text: None,
            });
        }
    }

    // Fall back to custom free-text answer
    Some(QuestionAnswer {
        selected: vec![trimmed.to_string()],
        custom_text: Some(trimmed.to_string()),
    })
}

/// Thread-safe registry of active pending interactions keyed by `conversation_key`.
#[derive(Default)]
pub struct InteractionManager {
    pending: Mutex<HashMap<String, PendingInteraction>>,
}

impl InteractionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(&self, interaction: PendingInteraction) {
        let mut map = self.pending.lock().await;
        map.insert(interaction.conversation_key.clone(), interaction);
    }

    pub async fn register_approval(
        &self,
        conversation_key: String,
        session_id: String,
        request_id: String,
        tool_use_id: String,
        tool_name: String,
        input: Value,
    ) {
        let now = Utc::now();
        self.register(PendingInteraction {
            request_id,
            session_id,
            conversation_key,
            kind: PendingKind::Approval {
                tool_use_id,
                tool_name,
                input,
            },
            created_at: now,
            expires_at: now + Duration::seconds(INTERACTION_TTL_SECS),
        })
        .await;
    }

    pub async fn register_question(
        &self,
        conversation_key: String,
        session_id: String,
        request_id: String,
        tool_use_id: String,
        question: String,
        options: Vec<QuestionOption>,
        multi_select: bool,
    ) {
        let now = Utc::now();
        self.register(PendingInteraction {
            request_id,
            session_id,
            conversation_key,
            kind: PendingKind::Question {
                tool_use_id,
                question,
                options,
                multi_select,
            },
            created_at: now,
            expires_at: now + Duration::seconds(INTERACTION_TTL_SECS),
        })
        .await;
    }

    /// Clear any pending interaction for a conversation (e.g., on `/cancel` or turn end).
    pub async fn clear(&self, conversation_key: &str) -> Option<PendingInteraction> {
        self.pending.lock().await.remove(conversation_key)
    }

    /// Try to settle a pending interaction from a user's inbound text.
    /// Returns `None` if there is no active (unexpired) interaction.
    pub async fn try_resolve_text(
        &self,
        conversation_key: &str,
        text: &str,
    ) -> Option<InteractionResolution> {
        let mut map = self.pending.lock().await;
        let now = Utc::now();
        let entry = map.get(conversation_key)?;
        if entry.expires_at < now {
            map.remove(conversation_key);
            return None;
        }

        match &entry.kind {
            PendingKind::Approval { tool_name, .. } => {
                if let Some(decision) = parse_approval_reply(text) {
                    let removed = map.remove(conversation_key)?;
                    Some(InteractionResolution::Approval {
                        session_id: removed.session_id,
                        request_id: removed.request_id,
                        decision,
                    })
                } else {
                    Some(InteractionResolution::Reprompt(crate::tf!(
                        "A tool call is waiting for approval ({tool_name}); reply 1 (allow once), 2 (deny) or 3 (allow everything this session).",
                        "当前有待审批的工具调用（{tool_name}），请回复 1（允许一次）、2（拒绝）或 3（本会话允许所有权限）。"
                    )))
                }
            }
            PendingKind::Question {
                options,
                multi_select,
                ..
            } => {
                if let Some(answer) = parse_question_reply(text, options, *multi_select) {
                    let removed = map.remove(conversation_key)?;
                    Some(InteractionResolution::Question {
                        session_id: removed.session_id,
                        request_id: removed.request_id,
                        answer,
                    })
                } else {
                    Some(InteractionResolution::Reprompt(
                        t(
                            "That option number is out of range; reply with a valid number or type your own answer.",
                            "选项编号超出范围，请回复有效编号或直接输入自定义回答。",
                        )
                        .to_string(),
                    ))
                }
            }
        }
    }

    /// Resolve a pending interaction by native button callback (`request_id` + decision).
    pub async fn resolve_approval_callback(
        &self,
        conversation_key: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Option<InteractionResolution> {
        let mut map = self.pending.lock().await;
        let now = Utc::now();
        let entry = map.get(conversation_key)?;
        if entry.expires_at < now || entry.request_id != request_id {
            return None;
        }
        let removed = map.remove(conversation_key)?;
        Some(InteractionResolution::Approval {
            session_id: removed.session_id,
            request_id: removed.request_id,
            decision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_parser_handles_bilingual_inputs() {
        assert_eq!(parse_approval_reply("1"), Some(PermissionDecision::AllowOnce));
        assert_eq!(parse_approval_reply("允许"), Some(PermissionDecision::AllowOnce));
        assert_eq!(parse_approval_reply("Yes"), Some(PermissionDecision::AllowOnce));
        assert_eq!(parse_approval_reply("2"), Some(PermissionDecision::Deny));
        assert_eq!(parse_approval_reply("拒绝"), Some(PermissionDecision::Deny));
        assert_eq!(parse_approval_reply("3"), Some(PermissionDecision::AllowSession));
        assert_eq!(parse_approval_reply("始终允许"), Some(PermissionDecision::AllowSession));
        assert_eq!(parse_approval_reply("all"), Some(PermissionDecision::AllowSession));
        assert_eq!(parse_approval_reply("cancel"), Some(PermissionDecision::Cancel));
        assert_eq!(parse_approval_reply("hello"), None);
    }

    #[test]
    fn question_parser_handles_single_and_multi_select() {
        let opts = vec![
            QuestionOption { label: "Alpha".into(), description: "".into() },
            QuestionOption { label: "Beta".into(), description: "".into() },
            QuestionOption { label: "Gamma".into(), description: "".into() },
        ];
        let ans = parse_question_reply("2", &opts, false).unwrap();
        assert_eq!(ans.selected, vec!["Beta"]);
        assert!(parse_question_reply("1,3", &opts, false).is_none());
        let multi = parse_question_reply("1, 3", &opts, true).unwrap();
        assert_eq!(multi.selected, vec!["Alpha", "Gamma"]);
        let custom = parse_question_reply("Delta", &opts, false).unwrap();
        assert_eq!(custom.custom_text.as_deref(), Some("Delta"));
    }
}
