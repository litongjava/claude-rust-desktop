//! Channel-agnostic slash-command router and session/workspace binding resolver.
//!
//! Supported commands:
//! - `/help`              Show available commands
//! - `/new [title]`       Create and bind a new session in the current workspace
//! - `/list`              List sessions in the current workspace (frozen numbered list)
//! - `/switch <n|id>`     Switch the bound session by list number or ID prefix
//! - `/model [n|name]`    List or switch the model for the bound session
//! - `/effort [level]`    Show or set the reasoning effort for the bound session
//! - `/workspace [path]`  Show or switch the workspace for this chat (`realpath` validated)
//! - `/current`           Show current bound session & workspace
//! - `/cancel` / `/stop`  Cancel the active turn
//! - `/compact`           Compact context of the bound session

use crate::i18n::t;
use crate::agent_port::{
    AgentPort, ImRestartRequest, ModelSelection, PromptMode, RestartSupport, SessionSummary,
};
use crate::channel::ChatTarget;
use crate::state::{ImStateStore, SessionBinding};
use crate::{ImError, ImResult};
use chrono::Utc;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub enum RouteOutcome {
    /// Immediate text reply to send back to the user (e.g. command output).
    Reply(String),
    /// Forward prompt to the agent on `session_id` (with optional notice sent first).
    Prompt {
        session_id: String,
        workspace_path: Option<PathBuf>,
        mode: PromptMode,
        notice: Option<String>,
    },
}

#[derive(Default)]
struct NumberedCache {
    sessions: HashMap<String, Vec<SessionSummary>>,
    models: HashMap<String, Vec<(String, String)>>, // (provider_id, model_id)
}

pub struct SessionRouter {
    agent: Arc<dyn AgentPort>,
    state: Arc<ImStateStore>,
    cache: Mutex<NumberedCache>,
}

impl SessionRouter {
    pub fn new(agent: Arc<dyn AgentPort>, state: Arc<ImStateStore>) -> Self {
        Self {
            agent,
            state,
            cache: Mutex::new(NumberedCache::default()),
        }
    }

    /// Route an inbound user message (either a slash command or a normal prompt).
    pub async fn route(
        &self,
        target: &ChatTarget,
        raw_text: &str,
        has_attachments: bool,
    ) -> ImResult<RouteOutcome> {
        let conv_key = target.conversation_key();
        let owner_scope = ImStateStore::account_key(&target.channel_id, &target.account_id);
        let trimmed = raw_text.trim();

        // Only parse slash commands when there are no attachments and text starts with '/'.
        if !has_attachments && trimmed.starts_with('/') {
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
            let arg = parts.next().unwrap_or("").trim();

            match cmd.as_str() {
                "/help" | "/start" => return Ok(RouteOutcome::Reply(help_text())),
                "/current" | "/status" => {
                    return Ok(RouteOutcome::Reply(self.cmd_current(&conv_key).await));
                }
                "/new" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_new(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/list" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_list(&conv_key, &owner_scope).await?,
                    ));
                }
                "/switch" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_switch(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/resume" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_resume(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/model" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_model(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/effort" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_effort(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/workspace" | "/ws" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_workspace(&conv_key, &owner_scope, arg).await?,
                    ));
                }
                "/cancel" | "/stop" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_cancel(&conv_key).await?,
                    ));
                }
                "/compact" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_compact(&conv_key).await?,
                    ));
                }
                "/restart" => {
                    return Ok(RouteOutcome::Reply(
                        self.cmd_restart(target, &conv_key, arg).await?,
                    ));
                }
                _ => {
                    // Unknown slash command falls through as normal prompt so agent slash commands still work.
                }
            }
        }

        let (binding, notice) = self.ensure_binding(&conv_key, &owner_scope).await?;
        Ok(RouteOutcome::Prompt {
            session_id: binding.session_id,
            workspace_path: binding.workspace_path,
            mode: PromptMode::Queue,
            notice,
        })
    }

    async fn default_workspace_for(&self, owner_scope: &str) -> Option<PathBuf> {
        self.state
            .read(|s| {
                s.settings
                    .account_policies
                    .get(owner_scope)
                    .and_then(|p| p.default_workspace.clone())
                    .or_else(|| s.settings.default_workspace.clone())
            })
            .await
    }

    async fn ensure_binding(
        &self,
        conversation_key: &str,
        owner_scope: &str,
    ) -> ImResult<(SessionBinding, Option<String>)> {
        if let Some(existing) = self.state.get_binding(conversation_key).await {
            if self.agent.session_exists(&existing.session_id).await.unwrap_or(false) {
                let _ = self
                    .state
                    .record_session_owner(&existing.session_id, owner_scope)
                    .await;
                return Ok((existing, None));
            }
            // Previous session was deleted/missing; create a fresh one in the same workspace.
            let created = self
                .agent
                .create_session(None, existing.workspace_path.as_deref())
                .await?;
            self.state
                .record_session_owner(&created.session_id, owner_scope)
                .await?;
            let binding = SessionBinding {
                conversation_key: conversation_key.to_string(),
                session_id: created.session_id.clone(),
                workspace_path: created.workspace_path.or(existing.workspace_path),
                updated_at: Utc::now(),
            };
            self.state.set_binding(binding.clone()).await?;
            return Ok((
                binding,
                Some(crate::tf!(
                    "The previous session no longer exists; created and switched to session {}.",
                    "原会话已不存在，已自动新建并切换到会话 {}。",
                    short_id(&created.session_id)
                )),
            ));
        }

        let default_ws = self.default_workspace_for(owner_scope).await;
        let created = self
            .agent
            .create_session(None, default_ws.as_deref())
            .await?;
        self.state
            .record_session_owner(&created.session_id, owner_scope)
            .await?;
        let binding = SessionBinding {
            conversation_key: conversation_key.to_string(),
            session_id: created.session_id,
            workspace_path: created.workspace_path.or(default_ws),
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding.clone()).await?;
        Ok((binding, None))
    }

    async fn cmd_current(&self, conv_key: &str) -> String {
        match self.state.get_binding(conv_key).await {
            Some(b) => {
                let ws = b
                    .workspace_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| t("(default)", "(默认)").to_string());
                crate::tf!(
                    "Current session: {}\nWorkspace: {}",
                    "当前绑定会话：{}\n工作区：{}",
                    b.session_id,
                    ws
                )
            }
            None => t(
                "No session yet; send any message or /new to create one.",
                "当前尚未绑定会话，发送任意消息或 /new 将自动创建。",
            )
            .to_string(),
        }
    }

    async fn cmd_new(&self, conv_key: &str, owner_scope: &str, title: &str) -> ImResult<String> {
        let ws = match self.state.get_binding(conv_key).await {
            Some(b) => b.workspace_path,
            None => self.default_workspace_for(owner_scope).await,
        };
        let title_opt = if title.is_empty() { None } else { Some(title) };
        let created = self.agent.create_session(title_opt, ws.as_deref()).await?;
        self.state
            .record_session_owner(&created.session_id, owner_scope)
            .await?;
        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: created.session_id.clone(),
            workspace_path: created.workspace_path.or(ws),
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        Ok(crate::tf!(
            "✅ Created and switched to session: {} ({})",
            "✅ 已新建并切换到会话：{}（{}）",
            created.title,
            &created.session_id
        ))
    }

    async fn cmd_list(&self, conv_key: &str, owner_scope: &str) -> ImResult<String> {
        let binding = self.state.get_binding(conv_key).await;
        let ws = binding.as_ref().and_then(|b| b.workspace_path.as_deref());
        let strict = self
            .state
            .read(|s| s.settings.strict_account_isolation)
            .await;

        let mut sessions = self.agent.list_sessions(ws).await?;
        sessions.retain(|s| !s.archived);
        if strict {
            let owned_ids: std::collections::HashSet<String> = self
                .state
                .read(|s| {
                    s.session_owners
                        .iter()
                        .filter(|(_, owner)| owner.as_str() == owner_scope)
                        .map(|(sid, _)| sid.clone())
                        .collect()
                })
                .await;
            sessions.retain(|s| owned_ids.contains(&s.session_id));
        }
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        sessions.truncate(15);

        if sessions.is_empty() {
            return Ok(t("No sessions yet; use /new to create one.", "暂无会话，使用 /new 创建新会话。").to_string());
        }

        let current_id = binding.as_ref().map(|b| b.session_id.as_str());
        let mut out = String::from(t(
            "Sessions (reply `/switch NUMBER` to switch):\n",
            "会话列表（回复 `/switch 编号` 切换）：\n",
        ));
        for (i, s) in sessions.iter().enumerate() {
            let mark = if Some(s.session_id.as_str()) == current_id {
                " *"
            } else {
                ""
            };
            out.push_str(&format!(
                "\n{}. {} [{}]{}",
                i + 1,
                s.title,
                short_id(&s.session_id),
                mark
            ));
        }

        self.cache
            .lock()
            .await
            .sessions
            .insert(conv_key.to_string(), sessions);
        Ok(out)
    }

    async fn cmd_switch(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        if arg.is_empty() {
            return Ok(t("Usage: /switch <number or session ID prefix>", "用法：/switch <编号 或 会话ID前缀>").to_string());
        }

        let strict = self
            .state
            .read(|s| s.settings.strict_account_isolation)
            .await;
        let cached = self
            .cache
            .lock()
            .await
            .sessions
            .get(conv_key)
            .cloned()
            .unwrap_or_default();

        let target: Option<SessionSummary> = if let Ok(idx) = arg.parse::<usize>() {
            if idx >= 1 && idx <= cached.len() {
                Some(cached[idx - 1].clone())
            } else {
                None
            }
        } else {
            let mut pool = if cached.is_empty() {
                self.agent.list_sessions(None).await?
            } else {
                cached
            };
            if strict {
                let owned_ids: std::collections::HashSet<String> = self
                    .state
                    .read(|s| {
                        s.session_owners
                            .iter()
                            .filter(|(_, owner)| owner.as_str() == owner_scope)
                            .map(|(sid, _)| sid.clone())
                            .collect()
                    })
                    .await;
                pool.retain(|s| owned_ids.contains(&s.session_id));
            }
            let matches: Vec<_> = pool
                .into_iter()
                .filter(|s| s.session_id.starts_with(arg) || s.title.contains(arg))
                .collect();
            if matches.len() > 1 {
                return Ok(crate::tf!(
                    "{} sessions match; enter a more specific number or ID prefix.",
                    "匹配到 {} 个会话，请输入更具体的编号或 ID 前缀。",
                    matches.len()
                ));
            }
            matches.into_iter().next()
        };

        let Some(chosen) = target else {
            return Ok(crate::tf!("Session `{arg}` not found; send /list to see the list.", "未找到会话 `{arg}`，请先发送 /list 查看列表。"));
        };

        if strict && !self.state.is_session_owned_by(&chosen.session_id, owner_scope).await {
            return Ok(t("⛔ You cannot switch to another account's session.", "⛔ 无权切换到其他账号的会话。").to_string());
        }

        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: chosen.session_id.clone(),
            workspace_path: chosen.workspace_path,
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        Ok(crate::tf!(
            "✅ Switched to session: {} ({})",
            "✅ 已切换到会话：{}（{}）",
            chosen.title,
            short_id(&chosen.session_id)
        ))
    }

    async fn cmd_resume(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        let trimmed = arg.trim();
        let binding = self.state.get_binding(conv_key).await;
        let strict = self
            .state
            .read(|s| s.settings.strict_account_isolation)
            .await;
        let owners = self
            .state
            .read(|s| s.session_owners.clone())
            .await;
        let can_access = |sid: &str| -> bool {
            if !strict {
                return true;
            }
            match owners.get(sid) {
                None => true,
                Some(owner) => owner == owner_scope,
            }
        };

        // No argument (or `all` / `--all`): list resumable sessions like `dcl /resume`.
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") || trimmed == "--all" {
            let show_all = trimmed.eq_ignore_ascii_case("all") || trimmed == "--all";
            let ws = if show_all {
                None
            } else {
                binding.as_ref().and_then(|b| b.workspace_path.as_deref())
            };
            let mut sessions = self.agent.list_sessions(ws).await?;
            sessions.retain(|s| !s.archived && can_access(&s.session_id));
            if sessions.is_empty() && ws.is_some() {
                sessions = self.agent.list_sessions(None).await?;
                sessions.retain(|s| !s.archived && can_access(&s.session_id));
            }
            sessions.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.session_id.cmp(&b.session_id))
            });
            sessions.truncate(15);

            if sessions.is_empty() {
                return Ok(t(
                    "No resumable sessions found; use /new to create one.",
                    "暂无可恢复的会话，使用 /new 创建新会话。",
                )
                .to_string());
            }

            let current_id = binding.as_ref().map(|b| b.session_id.as_str());
            let mut out = String::from(t(
                "Resumable sessions (reply `/resume NUMBER` or `/resume ID`, `/resume all` for all workspaces):\n",
                "可恢复会话（回复 `/resume 编号` 或 `/resume 会话ID` 恢复，`/resume all` 查看全部工作区）：\n",
            ));
            for (i, s) in sessions.iter().enumerate() {
                let mark = if Some(s.session_id.as_str()) == current_id {
                    " *"
                } else {
                    ""
                };
                let ws_suffix = s
                    .workspace_path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .map(|n| format!(" · {n}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "\n{}. {} [{}]{}{}",
                    i + 1,
                    s.title,
                    short_id(&s.session_id),
                    ws_suffix,
                    mark
                ));
            }

            self.cache
                .lock()
                .await
                .sessions
                .insert(conv_key.to_string(), sessions);
            return Ok(out);
        }

        let cached = self
            .cache
            .lock()
            .await
            .sessions
            .get(conv_key)
            .cloned()
            .unwrap_or_default();

        let target: Option<SessionSummary> = if let Ok(idx) = trimmed.parse::<usize>() {
            if idx >= 1 && idx <= cached.len() {
                Some(cached[idx - 1].clone())
            } else {
                None
            }
        } else {
            let mut pool = self.agent.list_sessions(None).await?;
            pool.retain(|s| !s.archived);
            // Exact ID match first (even before prefix/title matching).
            if let Some(exact) = pool.iter().find(|s| s.session_id == trimmed).cloned() {
                Some(exact)
            } else {
                let visible: Vec<_> = pool
                    .into_iter()
                    .filter(|s| can_access(&s.session_id))
                    .collect();
                let prefix_matches: Vec<_> = visible
                    .iter()
                    .filter(|s| s.session_id.starts_with(trimmed))
                    .cloned()
                    .collect();
                if prefix_matches.len() == 1 {
                    prefix_matches.into_iter().next()
                } else if prefix_matches.len() > 1 {
                    return Ok(crate::tf!(
                        "{} sessions match `{}`; enter a more specific number or session ID.",
                        "匹配到 {} 个以 `{}` 开头的会话，请输入更具体的编号或会话 ID。",
                        prefix_matches.len(),
                        trimmed
                    ));
                } else {
                    let title_matches: Vec<_> = visible
                        .into_iter()
                        .filter(|s| s.title.contains(trimmed))
                        .collect();
                    if title_matches.len() > 1 {
                        return Ok(crate::tf!(
                            "{} sessions match `{}`; enter a more specific number or session ID.",
                            "匹配到 {} 个包含 `{}` 的会话，请输入更具体的编号或会话 ID。",
                            title_matches.len(),
                            trimmed
                        ));
                    }
                    title_matches.into_iter().next()
                }
            }
        };

        let Some(chosen) = target else {
            return Ok(crate::tf!(
                "Session `{trimmed}` not found; send /resume to see resumable sessions.",
                "未找到会话 `{trimmed}`，请先发送 /resume 查看可恢复会话列表。"
            ));
        };

        if !can_access(&chosen.session_id) {
            return Ok(t(
                "⛔ You cannot resume another account's session.",
                "⛔ 无权恢复其他账号的会话。",
            )
            .to_string());
        }

        let ws_display = chosen
            .workspace_path
            .as_ref()
            .map(|p| p.display().to_string());
        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: chosen.session_id.clone(),
            workspace_path: chosen.workspace_path,
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        let mut reply = crate::tf!(
            "✅ Resumed session: {} ({}) — waiting for input.",
            "✅ 已恢复会话：{}（{}），等待输入。",
            chosen.title,
            chosen.session_id
        );
        if let Some(ws) = ws_display {
            reply.push_str(&format!("\nWorkspace: {ws}"));
        }
        Ok(reply)
    }

    async fn cmd_model(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        let (binding, _) = self.ensure_binding(conv_key, owner_scope).await?;
        let catalog = self.agent.list_models(Some(&binding.session_id)).await?;

        let current_effort = catalog
            .current
            .as_ref()
            .and_then(|m| m.reasoning_effort.as_deref())
            .filter(|e| !e.trim().is_empty());

        if arg.is_empty() {
            let current_provider = catalog
                .current
                .as_ref()
                .and_then(|m| m.provider_id.as_deref());
            let current_model_id = catalog.current.as_ref().map(|m| m.model_id.as_str());
            let current = current_model_id.unwrap_or(t("(default)", "(默认)"));
            let current_effort_label = current_effort.unwrap_or("default");
            let mut out = crate::tf!(
                "Current model: {current} ({current_effort_label})\nAvailable models (reply `/model NUMBER` to switch):\n",
                "当前模型：{current}（{current_effort_label}）\n可用模型（回复 `/model 编号` 切换）：\n"
            );
            let mut index = Vec::new();
            for (i, m) in catalog.models.iter().take(20).enumerate() {
                let is_current = current_model_id == Some(m.model_id.as_str())
                    && current_provider
                        .map(|pid| pid == m.provider_id.as_str())
                        .unwrap_or(true);
                let effort = if is_current {
                    current_effort
                        .or_else(|| m.effort.as_deref().filter(|e| !e.trim().is_empty()))
                        .unwrap_or("default")
                } else {
                    m.effort
                        .as_deref()
                        .filter(|e| !e.trim().is_empty())
                        .unwrap_or("default")
                };
                let mark = if is_current { " *" } else { "" };
                out.push_str(&format!("\n{}. {} ({}){}", i + 1, m.display_name, effort, mark));
                index.push((m.provider_id.clone(), m.model_id.clone()));
            }
            self.cache
                .lock()
                .await
                .models
                .insert(conv_key.to_string(), index);
            return Ok(out);
        }

        let preserved_effort = current_effort.map(str::to_string);
        let selection = if let Ok(idx) = arg.parse::<usize>() {
            let cached = self
                .cache
                .lock()
                .await
                .models
                .get(conv_key)
                .cloned()
                .unwrap_or_default();
            if idx >= 1 && idx <= cached.len() {
                let (provider_id, model_id) = &cached[idx - 1];
                ModelSelection {
                    provider_id: Some(provider_id.clone()),
                    model_id: model_id.clone(),
                    reasoning_effort: preserved_effort,
                }
            } else {
                return Ok(crate::tf!("Model number `{idx}` is invalid; send /model to see the list.", "模型编号 `{idx}` 无效，请先发送 /model 查看列表。"));
            }
        } else {
            ModelSelection {
                provider_id: None,
                model_id: arg.to_string(),
                reasoning_effort: preserved_effort,
            }
        };

        let applied = self
            .agent
            .select_model(&binding.session_id, selection)
            .await?;
        Ok(crate::tf!("✅ Switched model to: {}", "✅ 已切换模型为：{}", applied.model_id))
    }

    async fn cmd_effort(&self, conv_key: &str, owner_scope: &str, arg: &str) -> ImResult<String> {
        const EFFORTS: [&str; 7] = ["default", "off", "low", "medium", "high", "xhigh", "max"];
        let (binding, _) = self.ensure_binding(conv_key, owner_scope).await?;
        let catalog = self.agent.list_models(Some(&binding.session_id)).await?;

        if arg.is_empty() {
            let current = catalog
                .current
                .as_ref()
                .and_then(|m| m.reasoning_effort.as_deref())
                .filter(|e| !e.trim().is_empty())
                .unwrap_or("default");
            return Ok(crate::tf!(
                "Current effort: {current}\nAvailable efforts: {}\nUsage: /effort <level>",
                "当前推理强度：{current}\n可选强度：{}\n用法：/effort <强度>",
                EFFORTS.join(", ")
            ));
        }

        let level = arg.trim().to_ascii_lowercase();
        if !EFFORTS.contains(&level.as_str()) {
            return Ok(crate::tf!(
                "Invalid effort `{arg}`.\nAvailable efforts: {}\nUsage: /effort <level>",
                "无效的推理强度 `{arg}`。\n可选强度：{}\n用法：/effort <强度>",
                EFFORTS.join(", ")
            ));
        }

        let current = catalog.current.unwrap_or_else(|| ModelSelection {
            provider_id: catalog.models.first().map(|m| m.provider_id.clone()),
            model_id: catalog
                .models
                .first()
                .map(|m| m.model_id.clone())
                .unwrap_or_else(|| "default".to_string()),
            reasoning_effort: None,
        });
        let new_effort = (level != "default").then(|| level.clone());
        let selection = ModelSelection {
            provider_id: current.provider_id,
            model_id: current.model_id,
            reasoning_effort: new_effort,
        };
        let applied = self
            .agent
            .select_model(&binding.session_id, selection)
            .await?;
        let applied_label = applied
            .reasoning_effort
            .as_deref()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or("default");
        Ok(crate::tf!(
            "✅ Set effort for {} to: {}",
            "✅ 已将 {} 的推理强度设置为：{}",
            applied.model_id,
            applied_label
        ))
    }

    async fn cmd_workspace(
        &self,
        conv_key: &str,
        owner_scope: &str,
        arg: &str,
    ) -> ImResult<String> {
        if arg.is_empty() {
            let current = self
                .state
                .get_binding(conv_key)
                .await
                .and_then(|b| b.workspace_path)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| t("(not set)", "(未设置)").to_string());
            return Ok(crate::tf!(
                "Current workspace: {current}\nUsage: /workspace <absolute path>",
                "当前工作区：{current}\n用法：/workspace <绝对路径>"
            ));
        }

        let canonical = validate_workspace_path(Path::new(arg))?;
        let allowed_roots: Vec<PathBuf> = self
            .state
            .read(|s| {
                s.settings
                    .account_policies
                    .get(owner_scope)
                    .map(|p| p.allowed_workspace_roots.clone())
                    .unwrap_or_default()
            })
            .await;
        if !allowed_roots.is_empty() {
            let permitted = allowed_roots.iter().any(|root| {
                std::fs::canonicalize(root)
                    .map(|r| canonical.starts_with(r))
                    .unwrap_or(false)
            });
            if !permitted {
                return Err(ImError::InvalidWorkspace(format!(
                    "path {} is outside this account's allowed workspace roots",
                    canonical.display()
                )));
            }
        }

        let created = self.agent.create_session(None, Some(&canonical)).await?;
        self.state
            .record_session_owner(&created.session_id, owner_scope)
            .await?;
        let binding = SessionBinding {
            conversation_key: conv_key.to_string(),
            session_id: created.session_id.clone(),
            workspace_path: Some(canonical.clone()),
            updated_at: Utc::now(),
        };
        self.state.set_binding(binding).await?;
        Ok(crate::tf!(
            "✅ Switched workspace to `{}` and created session {}",
            "✅ 已切换工作区至 `{}` 并新建会话 {}",
            canonical.display(),
            short_id(&created.session_id)
        ))
    }

    async fn cmd_cancel(&self, conv_key: &str) -> ImResult<String> {
        let Some(binding) = self.state.get_binding(conv_key).await else {
            return Ok(t("No session is bound.", "当前没有绑定会话。").to_string());
        };
        self.agent.cancel(&binding.session_id).await?;
        Ok(t("🛑 Stop requested.", "🛑 已发送中断信号。").to_string())
    }

    async fn cmd_compact(&self, conv_key: &str) -> ImResult<String> {
        let Some(binding) = self.state.get_binding(conv_key).await else {
            return Ok(t("No session is bound.", "当前没有绑定会话。").to_string());
        };
        let summary = self.agent.compact(&binding.session_id).await?;
        Ok(crate::tf!("🗜️ Context compacted: {summary}", "🗜️ 上下文压缩完成：{summary}"))
    }

    async fn cmd_restart(
        &self,
        target: &ChatTarget,
        conv_key: &str,
        arg: &str,
    ) -> ImResult<String> {
        let trimmed = arg.trim();
        let auto_continue = match trimmed {
            "" => false,
            "--continue" | "continue" => true,
            _ => {
                return Ok(t(
                    "Usage: /restart [--continue]",
                    "用法：/restart [--continue]",
                )
                .to_string());
            }
        };
        let binding = self.state.get_binding(conv_key).await;
        let req = ImRestartRequest {
            target: target.clone(),
            session_id: binding.as_ref().map(|b| b.session_id.clone()),
            workspace_path: binding.and_then(|b| b.workspace_path),
            auto_continue,
            reason: None,
        };
        match self.agent.request_restart(req).await? {
            RestartSupport::Scheduled => Ok(if auto_continue {
                t(
                    "🔄 Restarting `dcl im run`… will automatically continue this session once back online.",
                    "🔄 正在重启 `dcl im run`，重启完成后将自动继续当前会话…",
                )
                .to_string()
            } else {
                t(
                    "🔄 Restarting `dcl im run`…",
                    "🔄 正在重启 `dcl im run`…",
                )
                .to_string()
            }),
            RestartSupport::Unsupported(msg) => Ok(msg),
        }
    }
}

/// Validate a workspace path: must be absolute, exist, be a directory, and not root.
pub fn validate_workspace_path(path: &Path) -> ImResult<PathBuf> {
    if !path.is_absolute() {
        return Err(ImError::InvalidWorkspace(
            "workspace path must be absolute".into(),
        ));
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| ImError::InvalidWorkspace(format!("cannot resolve {}: {e}", path.display())))?;
    if !canonical.is_dir() {
        return Err(ImError::InvalidWorkspace(format!(
            "{} is not a directory",
            canonical.display()
        )));
    }
    if canonical.parent().is_none() {
        return Err(ImError::InvalidWorkspace(
            "filesystem root cannot be used as workspace".into(),
        ));
    }
    Ok(canonical)
}

fn short_id(id: &str) -> &str {
    let end = id.char_indices().nth(6).map(|(i, _)| i).unwrap_or(id.len());
    &id[..end]
}

fn help_text() -> String {
    help_text_in(crate::i18n::is_chinese())
}

fn help_text_in(chinese: bool) -> String {
    if !chinese {
        return [
            "DeepSeek Code IM commands:",
            "/new [title]       New session",
            "/list              List sessions",
            "/switch <number>   Switch session",
            "/resume [id]       List or resume a saved session",
            "/model [number]    Show or switch model",
            "/effort [level]    Show or set reasoning effort",
            "/workspace <path>  Switch workspace",
            "/current           Show current session",
            "/compact           Compact context",
            "/restart [--continue] Restart `dcl im run` (optional auto-continue)",
            "/cancel            Stop the current reply",
            "/help              Show this help",
        ]
        .join("\n");
    }
    [
        "DeepSeek Code IM 指令：",
        "/new [标题]      新建会话",
        "/list            查看会话列表",
        "/switch <编号>   切换会话",
        "/resume [ID]     查看或恢复历史会话",
        "/model [编号]    查看或切换模型",
        "/effort [强度]   查看或设置推理强度",
        "/workspace <路径> 切换工作区",
        "/current         查看当前会话",
        "/compact         压缩上下文",
        "/restart [--continue] 重启 `dcl im run`（可自动继续当前会话）",
        "/cancel          停止当前生成",
        "/help            显示帮助",
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_the_same_commands_in_both_languages() {
        let (en, zh) = (help_text_in(false), help_text_in(true));
        assert!(en.starts_with("DeepSeek Code IM commands:") && zh.starts_with("DeepSeek Code IM 指令："));
        let commands = |text: &str| text.lines().skip(1).map(|l| l.split_whitespace().next().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(commands(&en), commands(&zh));
        assert!(!en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{en}");
    }
    use crate::agent_port::{
        AgentTurnEvent, ModelCatalog, ModelInfo, PermissionDecision, PromptInput, QuestionAnswer,
        WorkspaceInfo,
    };
    use async_trait::async_trait;
    use futures::stream::BoxStream;

    #[derive(Default)]
    struct MockAgent {
        sessions: Mutex<Vec<SessionSummary>>,
        models: Mutex<Vec<ModelInfo>>,
        selected: Mutex<HashMap<String, ModelSelection>>,
    }

    #[async_trait]
    impl AgentPort for MockAgent {
        async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> {
            Ok(vec![])
        }
        async fn list_sessions(&self, _ws: Option<&Path>) -> ImResult<Vec<SessionSummary>> {
            Ok(self.sessions.lock().await.clone())
        }
        async fn create_session(
            &self,
            title: Option<&str>,
            workspace: Option<&Path>,
        ) -> ImResult<SessionSummary> {
            let mut list = self.sessions.lock().await;
            let s = SessionSummary {
                session_id: format!("sess-{:04}", list.len() + 1),
                title: title.unwrap_or("untitled").to_string(),
                workspace_path: workspace.map(|p| p.to_path_buf()),
                updated_at: Utc::now(),
                archived: false,
            };
            list.push(s.clone());
            Ok(s)
        }
        async fn session_exists(&self, id: &str) -> ImResult<bool> {
            Ok(self.sessions.lock().await.iter().any(|s| s.session_id == id))
        }
        async fn list_models(&self, session_id: Option<&str>) -> ImResult<ModelCatalog> {
            let models = self.models.lock().await.clone();
            let current = match session_id {
                Some(sid) => self.selected.lock().await.get(sid).cloned().or_else(|| {
                    models.first().map(|m| ModelSelection {
                        provider_id: Some(m.provider_id.clone()),
                        model_id: m.model_id.clone(),
                        reasoning_effort: m.effort.clone(),
                    })
                }),
                None => None,
            };
            Ok(ModelCatalog { current, models })
        }
        async fn select_model(&self, sid: &str, sel: ModelSelection) -> ImResult<ModelSelection> {
            self.selected.lock().await.insert(sid.to_string(), sel.clone());
            Ok(sel)
        }
        async fn prompt(&self, _: &str, _: PromptInput) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
            Ok(Box::pin(futures::stream::empty()))
        }
        async fn cancel(&self, _: &str) -> ImResult<()> {
            Ok(())
        }
        async fn compact(&self, _: &str) -> ImResult<String> {
            Ok("ok".into())
        }
        async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> {
            Ok(())
        }
        async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn two_wechat_accounts_are_strictly_isolated_in_list_and_switch() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        let router = SessionRouter::new(agent.clone(), state.clone());

        let alice = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-alice".into(),
            chat_id: "user-a".into(),
            thread_id: None,
        };
        let bob = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-bob".into(),
            chat_id: "user-b".into(),
            thread_id: None,
        };

        // Alice creates her own session
        let _ = router.route(&alice, "/new AliceSecret", false).await.unwrap();
        // Bob creates his own session
        let _ = router.route(&bob, "/new BobWork", false).await.unwrap();

        // Bob lists sessions: MUST NOT see AliceSecret
        let RouteOutcome::Reply(bob_list) = router.route(&bob, "/list", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(bob_list.contains("BobWork"));
        assert!(!bob_list.contains("AliceSecret"));

        // Bob tries to switch directly to Alice's session ID `sess-0001`: MUST BE DENIED
        let RouteOutcome::Reply(bob_switch) = router.route(&bob, "/switch sess-0001", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(bob_switch.contains("未找到会话") || bob_switch.contains("无权"));

        // Bob's binding remains his own session (`sess-0002`), never Alice's (`sess-0001`)
        assert_eq!(
            state.get_binding(&bob.conversation_key()).await.unwrap().session_id,
            "sess-0002"
        );
    }

    #[tokio::test]
    async fn new_command_displays_full_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        let router = SessionRouter::new(agent, state);

        let user = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot".into(),
            chat_id: "u1".into(),
            thread_id: None,
        };

        let RouteOutcome::Reply(reply) = router.route(&user, "/new IM Session", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(reply.contains("sess-0001"), "expected full session id in reply: {reply}");
    }

    #[tokio::test]
    async fn model_lists_effort_and_effort_command_updates_and_persists_across_switches() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        agent.models.lock().await.extend([
            ModelInfo {
                provider_id: "p1".into(),
                model_id: "deepseek-flash".into(),
                display_name: "DeepSeek:deepseek-flash".into(),
                supports_reasoning: true,
                effort: None,
            },
            ModelInfo {
                provider_id: "p2".into(),
                model_id: "gpt-6.2-astra".into(),
                display_name: "java-llm-proxy:gpt-6.2-astra".into(),
                supports_reasoning: true,
                effort: Some("high".into()),
            },
        ]);
        let router = SessionRouter::new(agent.clone(), state);
        let user = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot".into(),
            chat_id: "u1".into(),
            thread_id: None,
        };

        // `/model` shows effort inside parentheses instead of model_id
        let RouteOutcome::Reply(list) = router.route(&user, "/model", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(list.contains("1. DeepSeek:deepseek-flash (default) *"), "{list}");
        assert!(list.contains("2. java-llm-proxy:gpt-6.2-astra (high)"), "{list}");
        assert!(!list.contains("(deepseek-flash)"), "{list}");
        assert!(!list.contains("(gpt-6.2-astra)"), "{list}");

        // `/effort` with no args displays current effort and options
        let RouteOutcome::Reply(info) = router.route(&user, "/effort", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(info.contains("default"), "{info}");
        assert!(info.contains("max"), "{info}");

        // `/effort invalid` rejects unknown level
        let RouteOutcome::Reply(err) = router.route(&user, "/effort ultra", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(err.contains("ultra"), "{err}");

        // `/effort max` updates active model effort without changing other models' display
        let RouteOutcome::Reply(set_reply) = router.route(&user, "/effort MAX", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(set_reply.contains("max"), "{set_reply}");
        let RouteOutcome::Reply(list_after) = router.route(&user, "/model", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(list_after.contains("1. DeepSeek:deepseek-flash (max) *"), "{list_after}");
        assert!(list_after.contains("2. java-llm-proxy:gpt-6.2-astra (high)"), "{list_after}");

        // Switching model via `/model 2` preserves session effort (`max`)
        let RouteOutcome::Reply(sw) = router.route(&user, "/model 2", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(sw.contains("gpt-6.2-astra"), "{sw}");
        let sel = agent.selected.lock().await.get("sess-0001").cloned().unwrap();
        assert_eq!(sel.model_id, "gpt-6.2-astra");
        assert_eq!(sel.reasoning_effort.as_deref(), Some("max"));

        // `/effort default` resets reasoning_effort to None
        let RouteOutcome::Reply(reset) = router.route(&user, "/effort default", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(reset.contains("default"), "{reset}");
        let sel = agent.selected.lock().await.get("sess-0001").cloned().unwrap();
        assert_eq!(sel.reasoning_effort, None);
    }

    #[tokio::test]
    async fn resume_lists_and_restores_local_sessions_while_enforcing_account_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        // Seed a local CLI/Desktop session (not owned by any IM account).
        agent.sessions.lock().await.push(SessionSummary {
            session_id: "cli-session-9999".into(),
            title: "Local CLI Task".into(),
            workspace_path: Some(PathBuf::from("/tmp/repo-a")),
            updated_at: Utc::now(),
            archived: false,
        });
        let router = SessionRouter::new(agent.clone(), state.clone());

        let acct_a = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-a".into(),
            chat_id: "user-a".into(),
            thread_id: None,
        };
        let acct_b = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-b".into(),
            chat_id: "user-b".into(),
            thread_id: None,
        };

        // Account A creates a private IM session.
        let RouteOutcome::Reply(_) = router.route(&acct_a, "/new Secret A", false).await.unwrap() else {
            panic!("expected reply");
        };

        // Account B runs `/resume` with no args: sees local CLI session, does NOT see Account A's session.
        let RouteOutcome::Reply(list_b) = router.route(&acct_b, "/resume", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(list_b.contains("Local CLI Task"), "{list_b}");
        assert!(!list_b.contains("Secret A"), "{list_b}");

        // Account B cannot resume Account A's session by exact ID.
        let RouteOutcome::Reply(denied) = router.route(&acct_b, "/resume sess-0002", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(denied.contains("⛔"), "{denied}");

        // Account B resumes the local CLI session by number from the `/resume` list.
        let RouteOutcome::Reply(resumed_idx) = router.route(&acct_b, "/resume 1", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(resumed_idx.contains("cli-session-9999"), "{resumed_idx}");

        // Account B resumes the local CLI session by ID prefix.
        let RouteOutcome::Reply(resumed) = router.route(&acct_b, "/resume cli-session", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(resumed.contains("cli-session-9999"), "{resumed}");
        assert!(resumed.contains("Local CLI Task"), "{resumed}");

        // Subsequent prompts from Account B now route to the resumed CLI session.
        let RouteOutcome::Prompt { session_id, workspace_path, .. } =
            router.route(&acct_b, "continue please", false).await.unwrap()
        else {
            panic!("expected prompt outcome");
        };
        assert_eq!(session_id, "cli-session-9999");
        assert_eq!(workspace_path, Some(PathBuf::from("/tmp/repo-a")));
    }

    #[tokio::test]
    async fn restart_command_reports_unsupported_on_non_im_run_hosts_and_validates_args() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(MockAgent::default());
        let router = SessionRouter::new(agent, state);
        let user = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "bot-a".into(),
            chat_id: "user-a".into(),
            thread_id: None,
        };

        // Invalid argument shows usage.
        let RouteOutcome::Reply(usage) = router.route(&user, "/restart --bogus", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(usage.contains("/restart [--continue]"), "{usage}");

        // Default AgentPort implementation (Desktop/server/non-`dcl im run`) returns Unsupported.
        let RouteOutcome::Reply(unsupported) = router.route(&user, "/restart", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(unsupported.contains("dcl im run"), "{unsupported}");

        let RouteOutcome::Reply(unsupported_cont) = router.route(&user, "/restart --continue", false).await.unwrap() else {
            panic!("expected reply");
        };
        assert!(unsupported_cont.contains("dcl im run"), "{unsupported_cont}");
    }
}
