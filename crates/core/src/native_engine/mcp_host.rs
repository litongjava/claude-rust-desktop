//! Built-in tools served to a remote MCP client (`dcd-server --enable-mcp-server`).
//!
//! The remote model plans; this host only executes. Every call goes through the
//! same executor path as a model turn (hard denials, permission rules and mode,
//! hooks, sandbox, result limits), so the remote endpoint has no separate
//! permission semantics. One host serves one MCP session in one workspace.

use super::provider_manager::{ProviderManager, ResolvedProvider};
use super::tool_loop::{EngineEvent, ToolLoopExecutor};
use crate::permissions::PermissionMode;
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

/// Tools that need a model, an interactive user or a chat turn of their own.
/// A remote client drives its own loop, so they are never offered.
const UNAVAILABLE: &[&str] = &[
    "Agent",
    "team",
    "Workflow",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "CompactContext",
    "Restart",
    "ProposeGoal",
    "ImageGeneration",
    // Messages teammates and subagents, which a remote session never has.
    "SendMessage",
];

pub struct McpHostOptions {
    pub data_dir: PathBuf,
    pub workspace: PathBuf,
    /// The conversation id the calls are recorded under.
    pub session_id: String,
    /// The mode whose tool selection is served.
    pub mode: crate::modes::ModeConfig,
    pub permission_mode: PermissionMode,
    /// Tools an earlier session of the same client loaded with ToolLoad.
    pub loaded_tools: Vec<String>,
}

pub struct McpToolHost {
    executor: Mutex<ToolLoopExecutor>,
    workspace: PathBuf,
    calls: std::sync::atomic::AtomicU64,
    _events: tokio::task::JoinHandle<()>,
}

/// The first enabled provider and model. Tool execution needs no model; the
/// executor keeps one for the auto-mode classifier's "current" reference.
fn default_provider(data_dir: &Path) -> Result<ResolvedProvider> {
    let mut manager = ProviderManager::new(
        crate::data_layout::DataLayout::from_root(data_dir).config_file("providers.json"),
    );
    manager.load();
    let providers = manager.list_providers().into_owned();
    for provider in providers.iter().filter(|provider| provider.enabled) {
        if let Some(model) = provider.models.iter().find(|model| model.enabled) {
            if let Some(resolved) = manager.resolve_selected(&provider.id, &model.id) {
                return Ok(resolved);
            }
        }
    }
    Ok(placeholder_provider())
}

fn placeholder_provider() -> ResolvedProvider {
    let provider: super::provider_manager::Provider = serde_json::from_value(serde_json::json!({
        "id": "none", "name": "none", "base_url": "http://127.0.0.1:9", "api_key": "",
        "enabled": true, "api_format": "openai",
        "models": [{"id": "none", "name": "none", "enabled": true, "supports_web_search": false}]
    }))
    .expect("placeholder provider");
    let model = provider.models[0].clone();
    ResolvedProvider { provider, model }
}

impl McpToolHost {
    pub fn open(options: McpHostOptions) -> Result<Self> {
        let provider = default_provider(&options.data_dir)?;
        let permissions = crate::runtime::default_permissions();
        let loaded = crate::services::permission_updates::load_settings_strict(
            &options.data_dir,
            &options.workspace,
            true,
        )
        .context("Reading the permission settings")?;
        permissions
            .set_launch_rules(&options.session_id, loaded.rules)
            .context("Applying the permission rules")?;
        permissions.set_session_directories(&options.session_id, loaded.directories);
        permissions.set_mode(options.permission_mode);

        let (tx, mut rx) = mpsc::channel::<EngineEvent>(1024);
        // Events are drained so a full channel never stalls a call.
        let events = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let hooks =
            crate::services::tool_hooks::HookRunner::load(&options.data_dir, &options.workspace)
                .context("Loading hooks")?;
        let executor = ToolLoopExecutor::new(
            provider,
            Vec::new(),
            None,
            8192,
            tx,
            options.workspace.to_string_lossy().into_owned(),
            super::engine_core::ReasoningMode::Standard,
        )
        .with_conv_id(options.session_id.clone())
        .with_search_config_path(
            crate::data_layout::DataLayout::from_root(&options.data_dir)
                .config_file("settings.json"),
        )
        .with_permission_manager(permissions)
        .with_mode_override(options.mode)
        .with_loaded_tools(options.loaded_tools)
        // Step 1 has no approval channel: a call that needs confirmation is
        // refused with a message instead of waiting for nobody.
        .with_permission_host(false)
        .with_hooks(hooks);
        Ok(Self {
            executor: Mutex::new(executor),
            workspace: options.workspace,
            calls: Default::default(),
            _events: events,
        })
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// The tools this session offers, in the executor's order.
    pub async fn tools(&self) -> Result<Vec<crate::tools::ToolDefinition>> {
        let executor = self.executor.lock().await;
        let mut tools = executor.tool_definitions()?;
        tools.retain(|tool| !UNAVAILABLE.contains(&tool.name.as_str()));
        Ok(tools)
    }

    /// Whether a tool only reads, for the MCP `readOnlyHint` annotation.
    pub fn is_read_only(name: &str) -> bool {
        crate::permissions::PermissionManager::is_read_only_tool(name)
    }

    /// Runs one call; returns the tool output and whether it failed.
    pub async fn call(&self, name: &str, input: Value) -> (String, bool) {
        if UNAVAILABLE.contains(&name) {
            return (format!("Tool '{name}' is not available over MCP"), true);
        }
        let offered = match self.tools().await {
            Ok(tools) => tools.iter().any(|tool| tool.name == name),
            Err(error) => return (format!("Error: {error:#}"), true),
        };
        if !offered {
            return (format!("Unknown tool: {name}"), true);
        }
        let number = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("mcp_{}_{number}", uuid::Uuid::new_v4().simple());
        let mut executor = self.executor.lock().await;
        let (_, output, failed) = executor.execute_tool_call(name, &input, &id).await;
        if name == "ToolLoad" && !failed {
            executor.record_tool_load(&output);
        }
        // The same text a model turn sees, not the tool's raw JSON.
        (super::tool_loop::model_tool_output(name, &output), failed)
    }

    /// The tools loaded with ToolLoad, to carry into the client's next session.
    pub async fn loaded_tools(&self) -> Vec<String> {
        self.executor.lock().await.loaded_tool_names()
    }
}

/// Shared handle used by the HTTP layer.
pub type SharedMcpToolHost = Arc<McpToolHost>;
