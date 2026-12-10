//! Host-independent initialization and persistence. No window or HTTP server is needed.
use crate::{
    cache::FileCache,
    config::{AppConfig, ProviderConfig},
    db::{conversation_repo, message_repo, project_repo, DbManager},
    native_engine::{
        provider_manager::{ApiFormat, ModelConfig, Provider, ProviderManager},
        NativeEngine,
    },
    permissions::{AuditLogger, PermissionManager},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

#[path = "runtime_background_replay.rs"]
mod background_replay;

#[path = "runtime_user_content.rs"]
mod user_content;
pub(crate) use user_content::attachment_text;
pub use user_content::{
    image_block_from_file, image_media_type, image_media_type_from_bytes, normalize_user_content,
    MAX_IMAGE_BYTES,
};

/// Default data directory under the user's home.
pub const DATA_DIR_NAME: &str = ".deepseek-code";
/// Explicit data directory override.
pub const DATA_DIR_ENV: &str = "DEEPSEEK_CODE_DATA_DIR";

/// The account a request or engine runs for on a multi-user server. Each
/// account is served from its own data directory, so code that looks the
/// directory up instead of receiving it must see that account's directory,
/// never the server's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountScope {
    pub data_dir: PathBuf,
    /// Files may only be read or written inside the account's workspace
    /// ([`AccountScope::workspace`]) and data directory.
    pub confined: bool,
}

impl AccountScope {
    /// Where the account's projects live.
    pub fn workspace(&self) -> PathBuf {
        self.data_dir.join("workspace")
    }
}

tokio::task_local! {
    static SCOPE: AccountScope;
}

std::thread_local! {
    static THREAD_SCOPE: std::cell::RefCell<Option<AccountScope>> = const { std::cell::RefCell::new(None) };
}

/// Runs `future` inside `scope`.
pub async fn with_account_scope<F: std::future::Future>(scope: AccountScope, future: F) -> F::Output {
    SCOPE.scope(scope, future).await
}

/// Runs `work` on this thread as `scope`, restoring the previous binding.
pub fn with_scope_sync<T>(scope: AccountScope, work: impl FnOnce() -> T) -> T {
    let previous = THREAD_SCOPE.with(|slot| slot.replace(Some(scope)));
    let result = work();
    THREAD_SCOPE.with(|slot| *slot.borrow_mut() = previous);
    result
}

/// Where a session starts when the client names no directory: a confined
/// account's workspace, else the home directory.
pub fn default_project_dir() -> Option<PathBuf> {
    confined_workspace().or_else(dirs::home_dir)
}

/// Binds this thread to an account. A multi-user server gives each account
/// its own runtime and binds every thread of it, so tasks spawned from a
/// request stay in that account.
pub fn bind_thread_account_scope(scope: Option<AccountScope>) {
    THREAD_SCOPE.with(|slot| *slot.borrow_mut() = scope);
}

/// The account the current code runs for, if any.
pub fn account_scope() -> Option<AccountScope> {
    SCOPE
        .try_with(Clone::clone)
        .ok()
        .or_else(|| THREAD_SCOPE.with(|slot| slot.borrow().clone()))
}

/// The data directory of the current account scope, if any.
pub fn scoped_data_dir() -> Option<PathBuf> {
    account_scope().map(|scope| scope.data_dir)
}

/// The directory a confined account must stay in, if the current one is.
pub fn confined_workspace() -> Option<PathBuf> {
    account_scope().filter(|scope| scope.confined).map(|scope| scope.workspace())
}

/// Resolves `path` (following symlinks, also for parts that do not exist yet).
pub fn canonical_path(path: &std::path::Path) -> Option<PathBuf> {
    if let Ok(found) = path.canonicalize() {
        return Some(found);
    }
    let mut current = path.to_path_buf();
    let mut suffix = PathBuf::new();
    loop {
        if let Ok(found) = current.canonicalize() {
            return Some(found.join(suffix));
        }
        let name = current.file_name()?.to_owned();
        if name == ".." {
            return None;
        }
        suffix = PathBuf::from(name).join(suffix);
        current = current.parent()?.to_path_buf();
    }
}

/// Whether the current account may use `path`: always outside a confined
/// account; inside one, only its workspace and data directory.
pub fn account_allows(path: &std::path::Path) -> bool {
    let Some(scope) = account_scope().filter(|scope| scope.confined) else {
        return true;
    };
    let Some(path) = canonical_path(path) else {
        return false;
    };
    [scope.workspace(), scope.data_dir.clone()]
        .iter()
        .filter_map(|root| {
            let _ = std::fs::create_dir_all(root);
            root.canonicalize().ok()
        })
        .any(|root| path.starts_with(root))
}

/// Fails with a message the user can act on when [`account_allows`] refuses.
pub fn ensure_account_allows(path: &std::path::Path) -> Result<()> {
    ensure!(
        account_allows(path),
        "{} is outside your workspace; on this server your projects live in {}",
        path.display(),
        confined_workspace().unwrap_or_default().display()
    );
    Ok(())
}

/// The data directory: the current account scope ([`AccountScope`]), else
/// `DEEPSEEK_CODE_DATA_DIR` when set, else `~/.deepseek-code`.
pub fn resolve_default_data_dir() -> Result<PathBuf> {
    if let Some(scoped) = scoped_data_dir() {
        return Ok(scoped);
    }
    resolve(std::env::var_os(DATA_DIR_ENV), dirs::home_dir())
}

fn resolve(explicit: Option<std::ffi::OsString>, home: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    Ok(home
        .context("Cannot locate the home directory; use --data-dir")?
        .join(DATA_DIR_NAME))
}

#[derive(Clone, Debug)]
pub struct RuntimePaths {
    pub data_dir: PathBuf,
}

impl RuntimePaths {
    pub fn new(data_dir: PathBuf) -> Result<Self> {
        ensure!(data_dir.is_absolute(), "Data directory must be absolute");
        Ok(Self { data_dir })
    }

    /// Data directory shared by the CLI and Desktop, see [`resolve_default_data_dir`].
    pub fn default_data_dir() -> Result<PathBuf> {
        resolve_default_data_dir()
    }

    pub fn open_stores(&self) -> Result<crate::db::session_store::Stores> {
        crate::db::session_store::Stores::open(&self.data_dir)
    }

    pub fn list_published_sessions(&self) -> Result<Vec<conversation_repo::ConversationRow>> {
        crate::db::session_store::Stores::list_published(&self.data_dir)
    }

    pub fn open_database(&self) -> Result<Arc<crate::db::session_store::Stores>> {
        Ok(self.open_stores()?.host_handle())
    }

    /// Read the shared user settings document without creating it.
    pub fn user_settings(&self) -> Result<serde_json::Value> {
        crate::services::shell_settings::document(&self.data_dir)
    }

    /// Change one top-level key under the settings lock and atomically replace the document.
    pub fn set_user_setting(
        &self,
        key: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let path = self.layout().config_file("settings.json");
        let _lock = crate::services::permission_updates::lock_settings(&path)?;
        let mut settings = self.user_settings()?;
        settings[key] = value;
        crate::services::shell_settings::save_document(&self.data_dir, &settings)?;
        Ok(settings)
    }

    /// Read without silently discarding malformed configuration or creating defaults.
    pub fn read_config(&self) -> Result<AppConfig> {
        let path = self.layout().config_file("config.json");
        if !path.exists() {
            return Ok(AppConfig::default());
        }
        let mut config: AppConfig = serde_json::from_str(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("Invalid config: {}", path.display()))?;
        // Match `ConfigManager`: stored flags written before images were the
        // default must not hide the image policy for a known multimodal model.
        crate::config::normalize_model_capabilities(&mut config);
        Ok(config)
    }

    pub fn providers(&self) -> Result<Vec<Provider>> {
        if self.layout().config_file("config.json").exists() {
            return Ok(self
                .read_config()?
                .providers
                .iter()
                .map(provider_from_config)
                .collect());
        }
        let path = self.layout().config_file("providers.json");
        if !path.exists() {
            return Ok(Vec::new());
        }
        let mut providers: Vec<Provider> = serde_json::from_str(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("Invalid providers: {}", path.display()))?;
        for provider in &mut providers {
            for model in &mut provider.models {
                crate::native_engine::provider_manager::normalize_model_vision(model);
            }
        }
        Ok(providers)
    }

    /// The single path contract for this data directory.
    pub fn layout(&self) -> crate::data_layout::DataLayout {
        crate::data_layout::DataLayout::new(self.data_dir.clone())
    }
}

/// One mapping for Desktop's saved configuration and the standalone CLI.
pub fn provider_from_config(p: &ProviderConfig) -> Provider {
    Provider {
        lease: None,
        id: p.id.clone(),
        name: p.name.clone(),
        base_url: p.base_url.clone(),
        api_key: p.api_key.clone().unwrap_or_default(),
        api_format: if p.provider_type == "anthropic" && !p.base_url.contains("deepseek") {
            ApiFormat::Anthropic
        } else {
            ApiFormat::OpenAI
        },
        builtin_id: p
            .settings
            .get("builtinId")
            .and_then(Value::as_str)
            .map(String::from),
        enabled: p.enabled,
        web_search_strategy: p.web_search_strategy.clone(),
        models: p
            .models
            .iter()
            .map(|m| {
                let mut model = ModelConfig {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    enabled: m.enabled,
                    max_tokens: m.max_tokens,
                    context_window: m.context_window,
                    supports_text: m.supports_text,
                    supports_vision: m.supports_vision,
                    image_mode: m.image_mode.clone(),
                    api: m.api.clone(),
                    effort: None,
                    fast: false,
                    supports_web_search: false,
                    reasoning_replay: m.reasoning_replay,
                };
                crate::native_engine::provider_manager::normalize_model_vision(&mut model);
                model
            })
            .collect(),
    }
}

pub fn create_engine(
    paths: &RuntimePaths,
    db: Arc<crate::db::session_store::Stores>,
    providers: Arc<Mutex<ProviderManager>>,
    permissions: Arc<PermissionManager>,
    cache: Arc<FileCache>,
) -> NativeEngine {
    let engine = NativeEngine::new(
        providers,
        db,
        paths.layout().workspaces(),
        permissions,
        cache,
    );
    // Old frozen files belong to abandoned sessions. Scan off the request path
    // so engine startup and the first request are not delayed. A session that is
    // starting now writes files with the current time, so the age check keeps it.
    let prune_root = paths.data_dir.clone();
    let _ = std::thread::Builder::new()
        .name("session-file-prune".to_owned())
        .spawn(move || {
            crate::prompt::prune_session_files(&prune_root, crate::prompt::SESSION_FILE_MAX_AGE)
        });
    engine
}

pub fn default_permissions() -> Arc<PermissionManager> {
    Arc::new(PermissionManager::new(Arc::new(AuditLogger::new(1000))))
}

/// Whole-transaction retry budget for session writes, matching turn writes.
///
/// The contention budget includes SQLite lock acquisition and retry backoff.
const SESSION_WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// Sessions use the same project trust, Code prompt and SQLite schema as Desktop.
pub struct SessionStore<D = crate::db::session_store::Stores> {
    pub db: Arc<D>,
}

impl<D> SessionStore<D> {
    pub fn new(db: Arc<D>) -> Self {
        Self { db }
    }
}

#[path = "runtime_sessions.rs"]
mod sessions;

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    fn explicit_session_id_is_durable_and_never_overwrites_existing_history() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            store
                .create_with_id(root.path(), "model", "provider", &id)
                .unwrap(),
            id
        );
        store.append(&id, "user", "Keep this conversation").unwrap();
        assert!(store
            .create_with_id(root.path(), "other", "provider", &id)
            .is_err());
        assert!(store
            .create_with_id(root.path(), "model", "provider", "invalid")
            .is_err());
        assert_eq!(store.resume(&id).unwrap().model.as_deref(), Some("model"));
        assert_eq!(
            store.history(&id).unwrap()[0]["content"],
            "Keep this conversation"
        );
    }
}

pub(crate) fn replay_history(
    conn: &rusqlite::Connection,
    id: &str,
    format: &ApiFormat,
    native: impl Fn(&str) -> Result<Option<Value>>,
) -> Result<(Vec<Value>, Option<String>)> {
    replay_history_with_ids(conn, id, format, native, false, None)
}

fn replay_history_filtered(
    conn: &rusqlite::Connection,
    id: &str,
    format: &ApiFormat,
    native: impl Fn(&str) -> Result<Option<Value>>,
    include_provenance: bool,
    before: Option<&str>,
    skip_opaque_native: bool,
) -> Result<(Vec<Value>, Option<String>)> {
    let mut messages =
        crate::db::model_results::read_messages(conn, id, |row, collapsed| (row, collapsed))?;
    if let Some(input) = before {
        let end = messages
            .iter()
            .position(|(row, _)| row.id == input)
            .context("Admitted input missing")?;
        messages.truncate(end);
    }
    if skip_opaque_native {
        let mut readable = Vec::with_capacity(messages.len());
        for (row, collapsed) in messages {
            let is_opaque_native = row.is_compact_boundary
                && native(&row.id)?.is_some_and(|value| value["compaction"] == true);
            if !is_opaque_native {
                readable.push((row, collapsed));
            }
        }
        messages = readable;
    }
    replay_rows(conn, id, &messages, format, native, include_provenance)
}

pub(crate) fn replay_history_with_ids(
    conn: &rusqlite::Connection,
    id: &str,
    format: &ApiFormat,
    native: impl Fn(&str) -> Result<Option<Value>>,
    include_provenance: bool,
    before: Option<&str>,
) -> Result<(Vec<Value>, Option<String>)> {
    replay_history_filtered(conn, id, format, native, include_provenance, before, false)
}

/// Replays durable history up to `before`, skipping opaque Responses native compaction
/// boundary rows so a different provider/model can summarize from plain-text history.
pub(crate) fn replay_readable_history_with_ids(
    conn: &rusqlite::Connection,
    id: &str,
    format: &ApiFormat,
    native: impl Fn(&str) -> Result<Option<Value>>,
    include_provenance: bool,
    before: Option<&str>,
) -> Result<(Vec<Value>, Option<String>)> {
    replay_history_filtered(conn, id, format, native, include_provenance, before, true)
}

struct ModelRequestStep {
    request_id: String,
    thinking: Option<String>,
    text: String,
    calls: Vec<(String, Option<String>)>,
    provider_output: Option<Value>,
}

/// New envelopes carry the complete native output. Older ones carry only replayable reasoning.
pub(crate) fn valid_trajectory_provider_output(value: &Value) -> bool {
    if value["api"] != "openai-responses"
        || !value["provider"].as_str().is_some_and(|s| !s.is_empty())
        || !value["model"].as_str().is_some_and(|s| !s.is_empty())
    {
        return false;
    }
    let Some(items) = value["items"].as_array().filter(|items| !items.is_empty()) else {
        return false;
    };
    match value["reasoning_only"].as_bool() {
        Some(true) => items
            .iter()
            .all(crate::native_engine::reasoning::replayable),
        Some(false) => items.iter().all(|item| item["type"].is_string()),
        None => false,
    }
}

fn load_trajectory_provider_output(
    conn: &rusqlite::Connection,
    message_id: &str,
) -> Result<(HashMap<String, Value>, HashMap<i64, Value>)> {
    let mut stmt = match conn.prepare(
        "SELECT request_id, request_number, provider_reasoning_json
         FROM deepseek_code_message_trajectory_requests
         WHERE message_id = ?1 AND provider_reasoning_json IS NOT NULL
         ORDER BY seq ASC",
    ) {
        Ok(stmt) => stmt,
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg))) if msg.contains("no such table") => {
            return Ok((HashMap::new(), HashMap::new()));
        }
        Err(err) => return Err(err.into()),
    };
    let mut by_id = HashMap::new();
    let mut by_number = HashMap::new();
    let rows = stmt.query_map([message_id], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (request_id, request_number, raw) = row?;
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if !valid_trajectory_provider_output(&value) {
            continue;
        }
        if let Some(id) = request_id.filter(|id| !id.is_empty()) {
            by_id.insert(id, value.clone());
        }
        if let Some(number) = request_number {
            by_number.insert(number, value);
        }
    }
    Ok((by_id, by_number))
}

fn load_model_request_steps(
    conn: &rusqlite::Connection,
    message_id: &str,
) -> Result<Vec<ModelRequestStep>> {
    let mut stmt = match conn.prepare(
        "SELECT id, request_number, response_blocks_json FROM deepseek_code_model_requests \
         WHERE message_id = ?1 \
         ORDER BY request_number ASC, started_at_ms ASC, rowid ASC",
    ) {
        Ok(stmt) => stmt,
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg)))
            if msg.contains("no such table") || msg.contains("no such column") =>
        {
            return Ok(Vec::new());
        }
        Err(err) => return Err(err.into()),
    };
    let (by_id, by_number) = load_trajectory_provider_output(conn, message_id)?;
    let rows = stmt.query_map([message_id], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut steps = Vec::new();
    for entry in rows {
        let (request_id, request_number, raw) = entry?;
        let Ok(blocks) = serde_json::from_str::<Vec<Value>>(&raw) else {
            continue;
        };
        let mut thinking_parts = Vec::new();
        let mut text_parts = Vec::new();
        let mut calls = Vec::new();
        for block in &blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    if let Some(text) = block
                        .get("thinking")
                        .or_else(|| block.get("text"))
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                    {
                        thinking_parts.push(text);
                    }
                }
                Some("text") => {
                    if let Some(text) = block
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        text_parts.push(text);
                    }
                }
                Some("tool_call" | "tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned);
                    if !id.is_empty() || name.is_some() {
                        calls.push((id, name));
                    }
                }
                _ => {}
            }
        }
        let provider_output = (!request_id.is_empty())
            .then(|| by_id.get(&request_id).cloned())
            .flatten()
            .or_else(|| request_number.and_then(|n| by_number.get(&n).cloned()));
        steps.push(ModelRequestStep {
            request_id,
            thinking: (!thinking_parts.is_empty()).then(|| thinking_parts.join("\n\n")),
            text: text_parts.concat(),
            calls,
            provider_output,
        });
    }
    Ok(steps)
}

fn emit_tool_step(
    conn: &rusqlite::Connection,
    session_id: &str,
    format: &ApiFormat,
    step_calls: &[crate::db::model_results::ModelCall],
    step_thinking: Option<&str>,
    step_text: &str,
    step_provider_output: Option<&Value>,
    history: &mut Vec<Value>,
) -> Result<bool> {
    let mut thinking_replayed = false;
    match format {
        ApiFormat::OpenAI => {
            let tool_calls: Vec<_> = step_calls
                .iter()
                .map(|t| {
                    json!({
                        "id": t.wire_id(),
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "arguments": t.input.as_deref().unwrap_or("{}")
                        }
                    })
                })
                .collect();
            let mut assistant = json!({
                "role": "assistant",
                "content": step_text,
                "tool_calls": tool_calls
            });
            if let Some(thinking) = step_thinking.filter(|text| !text.trim().is_empty()) {
                assistant["reasoning_content"] = json!(thinking);
                thinking_replayed = true;
            }
            if let Some(pr) = step_provider_output {
                assistant["provider_content"] = pr.clone();
            }
            history.push(assistant);
            for tool in step_calls {
                history.push(tool.replay_result(json!({
                    "role": "tool",
                    "tool_call_id": tool.wire_id(),
                    "content": tool.text.as_deref().unwrap_or(message_repo::UNFINISHED_TOOL_RESULT)
                })));
            }
            for tool in step_calls {
                if let Some(note) = message_repo::tool_call_note(conn, &tool.id)? {
                    history
                        .push(json!({"role": "user", "content": note, "origin": "approval_note"}));
                }
            }
        }
        ApiFormat::Anthropic => {
            let mut blocks = Vec::new();
            if !step_text.is_empty() {
                blocks.push(json!({"type": "text", "text": step_text}));
            }
            blocks.extend(step_calls.iter().map(|t| {
                json!({
                    "type": "tool_use",
                    "id": t.wire_id(),
                    "name": t.name,
                    "input": t.input
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .unwrap_or(json!({}))
                })
            }));
            history.push(json!({"role": "assistant", "content": blocks}));
            let mut results: Vec<_> = step_calls
                .iter()
                .map(|t| {
                    t.replay_result(json!({
                        "type": "tool_result",
                        "tool_use_id": t.wire_id(),
                        "content": t.text.as_deref().unwrap_or(message_repo::UNFINISHED_TOOL_RESULT),
                        "is_error": t.is_error || t.text.is_none()
                    }))
                })
                .collect();
            // Approval notes follow the results as the user's own text.
            for tool in step_calls {
                if let Some(note) = message_repo::tool_call_note(conn, &tool.id)? {
                    results.push(json!({"type": "text", "text": note}));
                }
            }
            history.push(json!({"role": "user", "content": results, "origin": "tool_result"}));
        }
    }
    for tool in step_calls {
        for input in crate::services::input_queue::load_delivered(conn, &tool.id)? {
            let mut message = input.model_message();
            message["content"] = input.model_content(
                crate::db::model_results::data_root(conn)?.as_deref(),
                session_id,
            );
            history.push(message);
        }
    }
    Ok(thinking_replayed)
}

pub(crate) fn replay_rows(
    conn: &rusqlite::Connection,
    id: &str,
    messages: &[(message_repo::MessageRow, bool)],
    format: &ApiFormat,
    native: impl Fn(&str) -> Result<Option<Value>>,
    include_provenance: bool,
) -> Result<(Vec<Value>, Option<String>)> {
    let mut history = Vec::new();
    let start = messages
        .iter()
        .rposition(|(m, _)| m.is_compact_boundary)
        .unwrap_or(0);
    let boundary = messages
        .get(start)
        .filter(|(m, _)| m.is_compact_boundary)
        .map(|(m, _)| m.id.clone());
    let mut reports = Vec::new();
    for (message, collapsed) in messages.iter().skip(start) {
        if let Some(mut native) = native(&message.id)? {
            crate::native_engine::tool_loop::prepare_native_window(
                &mut native,
                crate::db::model_results::data_root(conn)?.as_deref(),
                id,
            );
            background_replay::native_fallbacks(&mut native);
            let mut row =
                json!({"role":message.role,"content":message.content,"provider_content":native});
            if let Some(thinking) = message
                .thinking
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                row["reasoning_content"] = json!(thinking);
            }
            if include_provenance {
                row["id"] = json!(message.id);
                row["origin"] = json!("compaction");
            }
            history.push(row);
            if let Some(git) = crate::services::git_snapshot::read_boundary(conn, &message.id)? {
                history.push(crate::services::compaction::git_row(git));
            }
            continue;
        }
        if message.role == "system" && !message.is_compact_boundary {
            if let Some(report) = background_replay::Report::parse(&message.content) {
                reports.push((history.len(), report));
                let mut row = json!({"role":"user", "content":report.notification()});
                if include_provenance {
                    row["id"] = json!(message.id);
                    row["origin"] = json!("task_notification");
                }
                history.push(row);
                continue;
            }
        }
        let mut calls = crate::db::model_results::replay_calls(conn, &message.id, id)?;
        // Nested ToolScript calls are history, not provider protocol:
        // the provider never emitted their ids, so replaying them would
        // fabricate an assistant tool_use with no matching requested
        // call. Their rows stay visible to transcript/display readers.
        let nested = crate::services::tool_history::nested_ids_for_message(conn, &message.id)?;
        calls.retain(|tool| !nested.contains(&tool.id));
        let mut thinking_replayed = false;
        let mut any_step_matched = false;
        let mut ended_on_tool_step = false;
        let mut segment_tail = Some(message.content.as_str());
        let mut final_step_text = None;
        let mut final_step_thinking: Option<String> = None;
        let mut final_step_provider_output: Option<Value> = None;
        if message.role == "assistant" {
            let steps = load_model_request_steps(conn, &message.id)?;
            if !calls.is_empty() {
                let mut remaining = calls;
                for step in steps {
                    let mut step_calls = Vec::new();
                    // Priority 1: exact `request_id` link from `tool_calls.request_id`.
                    // Preserve `step.calls` (`provider_call_id` / `id`) order first, then
                    // any remaining linked calls in their `sort_order`.
                    if !step.request_id.is_empty()
                        && remaining
                            .iter()
                            .any(|c| c.request_id.as_deref() == Some(step.request_id.as_str()))
                    {
                        for (call_id, _) in &step.calls {
                            if !call_id.is_empty() {
                                if let Some(pos) = remaining.iter().position(|c| {
                                    c.request_id.as_deref() == Some(step.request_id.as_str())
                                        && (c.provider_call_id.as_deref() == Some(call_id.as_str())
                                            || c.id == *call_id)
                                }) {
                                    step_calls.push(remaining.remove(pos));
                                }
                            }
                        }
                        let mut idx = 0;
                        while idx < remaining.len() {
                            if remaining[idx].request_id.as_deref()
                                == Some(step.request_id.as_str())
                            {
                                step_calls.push(remaining.remove(idx));
                            } else {
                                idx += 1;
                            }
                        }
                    } else {
                        // Priority 2 (legacy fallback, only when `c.request_id` is None):
                        // exact `c.id == call_id` or `c.provider_call_id == Some(call_id)`,
                        // then earliest remaining `c.name == name`.
                        for (call_id, call_name) in &step.calls {
                            let pos = (!call_id.is_empty())
                                .then(|| {
                                    remaining.iter().position(|c| {
                                        c.request_id.is_none()
                                            && (c.id == *call_id
                                                || c.provider_call_id.as_deref()
                                                    == Some(call_id.as_str()))
                                    })
                                })
                                .flatten()
                                .or_else(|| {
                                    call_name.as_deref().and_then(|name| {
                                        remaining
                                            .iter()
                                            .position(|c| c.request_id.is_none() && c.name == name)
                                    })
                                });
                            if let Some(pos) = pos {
                                step_calls.push(remaining.remove(pos));
                            }
                        }
                    }
                    if !step_calls.is_empty() {
                        any_step_matched = true;
                        ended_on_tool_step = true;
                        final_step_thinking = None;
                        final_step_provider_output = None;
                        // Hosts keep either joined text deltas or paragraphs in
                        // the segment. Count only text this step actually emits.
                        segment_tail = segment_tail.and_then(|tail| {
                            tail.strip_prefix(&step.text)
                                .or_else(|| tail.strip_prefix("\n\n")?.strip_prefix(&step.text))
                        });
                        if emit_tool_step(
                            conn,
                            id,
                            format,
                            &step_calls,
                            step.thinking.as_deref(),
                            &step.text,
                            step.provider_output.as_ref(),
                            &mut history,
                        )? {
                            thinking_replayed = true;
                        }
                    } else {
                        ended_on_tool_step = false;
                        final_step_thinking = step.thinking;
                        final_step_provider_output = step.provider_output;
                        // Keep edited or legacy segment text intact unless the
                        // recorded final response accounts for the exact tail.
                        final_step_text = segment_tail
                            .filter(|tail| {
                                !step.text.is_empty()
                                    && (*tail == step.text
                                        || tail.strip_prefix("\n\n") == Some(step.text.as_str()))
                            })
                            .map(|_| step.text);
                    }
                }
                if !remaining.is_empty() {
                    if any_step_matched {
                        ended_on_tool_step = true;
                    }
                    let fallback_thinking = if !any_step_matched {
                        final_step_thinking = None;
                        final_step_provider_output = None;
                        message.thinking.as_deref()
                    } else if !thinking_replayed && final_step_thinking.is_none() {
                        message.thinking.as_deref()
                    } else {
                        None
                    };
                    if emit_tool_step(
                        conn,
                        id,
                        format,
                        &remaining,
                        fallback_thinking,
                        "",
                        None,
                        &mut history,
                    )? {
                        thinking_replayed = true;
                    }
                }
            } else {
                final_step_provider_output =
                    steps.into_iter().rev().find_map(|s| s.provider_output);
            }
        }
        if message.role == "assistant" && ended_on_tool_step {
            continue;
        }
        use rusqlite::OptionalExtension;
        let structured: Option<String> = conn
            .query_row(
                "SELECT content_json FROM deepseek_code_message_user_content WHERE message_id=?1",
                [&message.id],
                |r| r.get(0),
            )
            .optional()?;
        let mut collapsed = *collapsed;
        let content = if let Some(json) = structured {
            let mut content: Value = serde_json::from_str(&json)?;
            if collapsed
                && content
                    .as_array()
                    .is_some_and(|b| b.len() == 1 && b[0]["type"] == "text")
            {
                content[0]["text"] = Value::String(message.content.clone());
            } else if message.role == "user" {
                collapsed |= crate::native_engine::tool_loop::project_notification(
                    &mut content,
                    crate::db::model_results::data_root(conn)?.as_deref(),
                    id,
                );
            }
            content
        } else if !message.content.is_empty() {
            Value::String(final_step_text.unwrap_or_else(|| message.content.clone()))
        } else {
            continue;
        };
        let mut item = json!({"role":message.role,"content":content});
        if message.role == "assistant" {
            let final_thinking = final_step_thinking
                .as_deref()
                .or_else(|| {
                    (!thinking_replayed && !any_step_matched)
                        .then_some(message.thinking.as_deref())
                        .flatten()
                })
                .filter(|text| !text.trim().is_empty());
            if let Some(thinking) = final_thinking {
                item["reasoning_content"] = json!(thinking);
            }
            if matches!(format, ApiFormat::OpenAI) {
                if let Some(pr) = final_step_provider_output {
                    item["provider_content"] = pr;
                }
            }
        }
        if collapsed {
            item["_collapsed_monitor"] = Value::Bool(true);
        }
        if include_provenance && message.role == "user" {
            item["id"] = json!(message.id);
            if let Some(origin) = crate::db::session_store::message_origin(conn, &message.id)? {
                item["origin"] = json!(origin);
            }
        }
        let summary = message.is_compact_boundary || item["origin"] == "summary";
        history.push(item);
        if summary {
            if let Some(git) = crate::services::git_snapshot::read_boundary(conn, &message.id)? {
                history.push(crate::services::compaction::git_row(git));
            }
        }
    }
    background_replay::merge(&mut history, reports);
    crate::native_engine::mcp_output::restore_history(&mut history, conn, id)?;
    Ok((history, boundary))
}

impl SessionStore<DbManager> {
    pub fn create(&self, workspace: &Path, model: &str, provider: &str) -> Result<String> {
        self.create_with_id(
            workspace,
            model,
            provider,
            &uuid::Uuid::new_v4().to_string(),
        )
    }

    /// Create a fresh conversation; existing IDs remain untouched.
    pub fn create_with_id(
        &self,
        workspace: &Path,
        model: &str,
        provider: &str,
        id: &str,
    ) -> Result<String> {
        let id = uuid::Uuid::parse_str(id)
            .context("Session ID must be a UUID")?
            .to_string();
        let workspace =
            std::fs::canonicalize(workspace).context("Project directory is unavailable")?;
        ensure!(workspace.is_dir(), "Project path must be a directory");
        let path = workspace.to_string_lossy().into_owned();
        self.db.with_conn(|conn| -> Result<()> {
            // Acquire the writer before reading project state, avoiding a stale WAL
            // snapshot upgrade. A competing host can hold the writer longer than the
            // pool's busy_timeout, so the whole unit retries with a bounded deadline
            // instead of turning one contention window into a failed session.
            crate::db::write_tx(conn, "session create", SESSION_WRITE_DEADLINE, |tx| {
                ensure!(
                    !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM deepseek_code_conversations WHERE id=?1)",
                        [&id],
                        |row| row.get::<_, bool>(0)
                    )?,
                    "Session ID already exists; use --resume to continue it"
                );
                // Reuse only a single-folder project; per-session --add-dir projects stay private to their session.
                let project = project_repo::list_projects(tx)?.into_iter().find(|p| {
                    !p.is_archived
                        && p.workspace_path
                            .as_deref()
                            .and_then(|s| std::fs::canonicalize(s).ok())
                            .as_ref()
                            == Some(&workspace)
                        && p.folders.len() == 1
                        && p.folders.iter().all(|f| f.trusted)
                });
                let now = chrono::Utc::now().to_rfc3339();
                let project_id = if let Some(project) = project {
                    project.id
                } else {
                    let project_id = uuid::Uuid::new_v4().to_string();
                    let name = workspace.file_name().unwrap_or_default().to_string_lossy();
                    project_repo::insert_project(
                        tx,
                        &project_id,
                        &name,
                        None,
                        None,
                        Some(&path),
                        false,
                        &now,
                        &now,
                    )?;
                    project_repo::set_folders(tx, &project_id, &[path.clone()])?;
                    // Invoking CLI in this directory (or passing --path) selects this project.
                    project_repo::trust_folders(tx, &project_id, &[path.clone()])?;
                    project_id
                };
                conversation_repo::insert_conversation(
                    tx,
                    &id,
                    Some("CLI session"),
                    Some(model),
                    Some(provider),
                    Some(&path),
                    Some(&project_id),
                    false,
                    false,
                    false,
                    &now,
                    &now,
                    0,
                )?;
                conversation_repo::set_workspace_mode(tx, &id, "code")?;
                Ok(())
            })
        })??;
        Ok(id)
    }

    pub fn resume(&self, id: &str) -> Result<conversation_repo::ConversationRow> {
        self.db.with_conn(|conn| -> Result<_> {
            let session =
                conversation_repo::get_conversation(conn, id)?.context("Session not found")?;
            ensure!(
                session.workspace_mode == "code",
                "Only Code sessions can be resumed in CLI"
            );
            ensure!(!session.archived, "Session is archived");
            crate::native_engine::workspace::conversation_project(conn, id)?;
            Ok(session)
        })?
    }

    pub fn history(&self, id: &str) -> Result<Vec<Value>> {
        self.db.with_conn(|conn| -> Result<_> {
            let rows = message_repo::get_messages_by_conversation(conn, id)?;
            Ok(rows
                .into_iter()
                .map(|m| json!({"role":m.role,"content":m.content}))
                .collect())
        })?
    }

    /// Latest usable Code session in this exact directory, shared with Desktop.
    /// Archived sessions and unavailable/untrusted projects are not candidates.
    pub fn latest(&self, workspace: &Path) -> Result<Option<conversation_repo::ConversationRow>> {
        let workspace =
            std::fs::canonicalize(workspace).context("Project directory is unavailable")?;
        ensure!(workspace.is_dir(), "Project path must be a directory");
        self.db.with_conn(|conn| -> Result<_> {
            let mut sessions = conversation_repo::list_conversations(conn)?;
            sessions.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| b.id.cmp(&a.id))
            });
            for session in sessions {
                // Empty sessions are not conversations to continue, as in the /resume list.
                if session.archived
                    || session.workspace_mode != "code"
                    || session.message_count == 0
                {
                    continue;
                }
                // Resolve the same project/worktree as the engine, rather than a
                // stale conversation workspace_path or the caller's override.
                let Ok((path, _)) = crate::native_engine::workspace::resolve_workspace(
                    conn,
                    &workspace,
                    &session.id,
                    None,
                ) else {
                    continue;
                };
                if std::fs::canonicalize(path).ok().as_ref() == Some(&workspace) {
                    return Ok(Some(session));
                }
            }
            Ok(None)
        })?
    }

    /// Fork using Desktop's branching implementation, including tools and attachments.
    pub fn fork(&self, id: &str) -> Result<String> {
        self.resume(id)?;
        self.db
            .with_conn(|conn| conversation_repo::branch_conversation(conn, id, None, None))?
    }

    /// Start an empty session in the same project without deleting the original.
    /// Copy bindings atomically so agent restrictions and worktrees survive clear.
    pub fn clear(&self, id: &str) -> Result<String> {
        self.resume(id)?;
        self.derive_empty(id, None, uuid::Uuid::new_v4().to_string(), |_, _| Ok(()))
    }

    /// Derive a child without converting Desktop modes/private folders into Code projects.
    pub fn derive_owned_child(
        &self,
        id: &str,
        workspaces_root: &Path,
        expected_cwd: &Path,
    ) -> Result<String> {
        self.derive_empty(
            id,
            Some((workspaces_root, expected_cwd)),
            uuid::Uuid::new_v4().to_string(),
            |_, _| Ok(()),
        )
    }

    pub fn clear_with(
        &self,
        id: &str,
        new_id: String,
        initialize: impl FnOnce(&rusqlite::Connection, &str) -> Result<()>,
    ) -> Result<String> {
        self.resume(id)?;
        self.derive_empty(id, None, new_id, initialize)
    }

    fn derive_empty(
        &self,
        id: &str,
        owned: Option<(&Path, &Path)>,
        new_id: String,
        initialize: impl FnOnce(&rusqlite::Connection, &str) -> Result<()>,
    ) -> Result<String> {
        self.db.with_conn(|conn| -> Result<String> {
            let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
            let source = conversation_repo::get_conversation(&tx, id)?.context("Session not found")?;
            ensure!(!source.archived, "Parent session is archived");
            crate::native_engine::workspace::conversation_project(&tx, id)?;
            if let Some((root, expected)) = owned {
                let actual = crate::native_engine::workspace::resolve_workspace(&tx, root, id, None)?.0;
                ensure!(actual.canonicalize()? == expected.canonicalize()?, "Parent runtime workspace differs from its persisted binding");
            }
            let now = chrono::Utc::now().to_rfc3339();
            conversation_repo::insert_conversation(
                &tx, &new_id, Some("CLI session"), source.model.as_deref(),
                source.provider.as_deref(), source.workspace_path.as_deref(),
                source.project_id.as_deref(), source.research_mode, false, false,
                &now, &now, 0,
            )?;
            conversation_repo::set_workspace_mode(&tx, &new_id, &source.workspace_mode)?;
            tx.execute(
                "INSERT INTO deepseek_code_session_agents (conversation_id, definition) SELECT ?1, definition FROM deepseek_code_session_agents WHERE conversation_id = ?2",
                rusqlite::params![new_id, id],
            )?;
            tx.execute(
                "INSERT INTO deepseek_code_conversation_worktrees (conversation_id, project_id, source_path, repo_path, path, branch) SELECT ?1, project_id, source_path, repo_path, path, branch FROM deepseek_code_conversation_worktrees WHERE conversation_id = ?2",
                rusqlite::params![new_id, id],
            )?;
            tx.execute(
                "INSERT INTO deepseek_code_conversation_worktree_backends (conversation_id, backend, metadata) SELECT ?1, backend, metadata FROM deepseek_code_conversation_worktree_backends WHERE conversation_id=?2",
                rusqlite::params![new_id, id],
            )?;
            if owned.is_some() && source.project_id.as_deref().is_none_or(str::is_empty) {
                tx.execute("INSERT INTO deepseek_code_conversation_private_workspace_bindings(child_id,parent_id) VALUES(?1,?2)", rusqlite::params![new_id,id])?;
            }
            if let Some((root, expected)) = owned {
                let actual = crate::native_engine::workspace::resolve_workspace(&tx, root, &new_id, None)?.0;
                ensure!(actual.canonicalize()? == expected.canonicalize()?, "Child workspace differs from its parent binding");
            }
            if owned.is_some() { crate::services::permission_authority::inherit_conn(&tx, id, &new_id)?; }
            initialize(&tx, &new_id)?;
            tx.commit()?;
            Ok(new_id)
        })?
    }

    pub fn workspace(&self, id: &str, workspaces_root: &Path) -> Result<PathBuf> {
        self.resume(id)?;
        self.db.with_conn(|conn| {
            crate::native_engine::workspace::resolve_workspace(conn, workspaces_root, id, None)
                .map(|(path, _)| path)
        })?
    }

    /// Rebuild protocol-valid tool history from the shared SQLite tool rows.
    pub fn model_history(&self, id: &str, format: &ApiFormat) -> Result<Vec<Value>> {
        Ok(self.model_history_with_boundary(id, format)?.0)
    }

    /// The history and the compaction boundary it was built from, read in one
    /// store view. The id describes the returned messages, so a request cannot
    /// claim a boundary that was committed after this snapshot was taken.
    pub fn model_history_with_boundary(
        &self,
        id: &str,
        format: &ApiFormat,
    ) -> Result<(Vec<Value>, Option<String>)> {
        self.db.with_conn(|conn| {
            replay_history(conn, id, format, |message| {
                crate::services::compaction::native::load(conn, message)
            })
        })?
    }

    pub fn append(&self, id: &str, role: &str, text: &str) -> Result<String> {
        self.append_with_content(id, role, text, None, "generated")
    }

    pub fn append_user_content(
        &self,
        id: &str,
        text: &str,
        content: &Value,
        origin: &str,
    ) -> Result<String> {
        let content = normalize_user_content(content)?;
        self.append_with_content(id, "user", text, Some(&content), origin)
    }

    pub fn append_hook_user(&self, id: &str, text: &str) -> Result<String> {
        self.append_with_content(id, "user", text, None, "hook")
    }

    fn append_with_content(
        &self,
        id: &str,
        role: &str,
        text: &str,
        content: Option<&Value>,
        origin: &str,
    ) -> Result<String> {
        let message_id = uuid::Uuid::new_v4().to_string();
        self.db.with_conn(|conn| -> Result<()> {
            // Message ordering is a read/modify/write operation shared by CLI and
            // Desktop hosts. Retry the whole unit on writer contention so a short
            // busy window does not drop the message or half of its counters.
            crate::db::write_tx(conn, "session append", SESSION_WRITE_DEADLINE, |tx| {
                let order: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM deepseek_code_messages WHERE conversation_id = ?1",
                    [id],
                    |row| row.get(0),
                )?;
                let now = chrono::Utc::now().to_rfc3339();
                message_repo::insert_message(
                    tx,
                    &message_id,
                    id,
                    role,
                    text,
                    None,
                    &now,
                    false,
                    order,
                )?;
                if role == "user" {
                    let mut metadata = json!({"promptOrigin":origin});
                    if origin == "hook" {
                        metadata["type"] = json!("hook");
                        metadata["hookEvent"] = json!("SessionStart");
                    }
                    tx.execute(
                        "INSERT INTO deepseek_code_peripheral_settings(key,value) VALUES(?1,?2)",
                        rusqlite::params![
                            format!("message-origin:{message_id}"),
                            metadata.to_string()
                        ],
                    )?;
                }
                conversation_repo::increment_message_count(tx, id)?;
                if let Some(content) = content {
                    tx.execute(
                        "INSERT INTO deepseek_code_message_user_content (message_id,content_json) VALUES (?1,?2)",
                        rusqlite::params![message_id, serde_json::to_string(content)?],
                    )?;
                }
                conversation_repo::update_conversation_timestamp(tx, id, &now)?;
                Ok(())
            })
        })??;
        Ok(message_id)
    }
}

#[cfg(test)]
mod data_dir_tests {
    use super::*;

    #[test]
    fn explicit_directory_wins_over_the_home_default() {
        let home = PathBuf::from("/home/user");
        assert_eq!(
            resolve(None, Some(home.clone())).unwrap(),
            home.join(DATA_DIR_NAME)
        );
        assert_eq!(
            resolve(Some("".into()), Some(home.clone())).unwrap(),
            home.join(DATA_DIR_NAME)
        );
        assert_eq!(
            resolve(Some("/data/dcl".into()), Some(home)).unwrap(),
            PathBuf::from("/data/dcl")
        );
        assert!(resolve(None, None).is_err());
    }

    #[test]
    fn providers_file_repairs_stale_vision_flags_and_config_is_normalized() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        std::fs::create_dir_all(paths.layout().config_root()).unwrap();
        std::fs::write(
            paths.layout().config_file("providers.json"),
            r#"[{"id":"p","name":"p","base_url":"http://localhost","api_key":"","api_format":"openai","enabled":true,
                "models":[
                  {"id":"old-unknown-model","name":"Old","enabled":true,"supports_vision":false,"supports_web_search":false},
                  {"id":"deepseek-v4-pro","name":"DS","enabled":true,"supports_vision":false,"supports_web_search":false}
                ]}]"#,
        )
        .unwrap();
        let providers = paths.providers().unwrap();
        assert_eq!(providers[0].models[0].supports_vision, Some(true));
        assert_eq!(providers[0].models[1].supports_vision, Some(false));

        std::fs::remove_file(paths.layout().config_file("providers.json")).unwrap();
        std::fs::write(
            paths.layout().config_file("config.json"),
            r#"{"providers":[{"id":"p","name":"p","base_url":"http://localhost","provider_type":"openai","enabled":true,
                "is_default":false,"settings":{},"supports_web_search":false,
                "models":[{"id":"deepseek-v4.1-flash","name":"Flash","enabled":true,
                  "supports_vision":false,"supports_tools":true,"supports_streaming":true,
                  "context_window":null,"cost_per_1k_input":null,"cost_per_1k_output":null}]}]}"#,
        )
        .unwrap();
        let config = paths.read_config().unwrap();
        assert_eq!(config.providers[0].models[0].supports_vision, Some(true));
    }
}

#[cfg(test)]
mod pool_reuse_tests {
    use super::*;
    #[test]
    fn status_contexts_reuse_initialized_pool_and_isolate_directories() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let first = paths.open_database().unwrap();
        for _ in 0..20 {
            assert!(Arc::ptr_eq(&first, &paths.open_database().unwrap()));
        }
        let alias = RuntimePaths::new(paths.data_dir.join(".")).unwrap();
        assert!(Arc::ptr_eq(&first, &alias.open_database().unwrap()));
        let other = RuntimePaths::new(root.path().join("other"))
            .unwrap()
            .open_database()
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &other));
        drop(first);
        assert!(paths.open_database().is_ok());
    }
}

#[cfg(test)]
mod database_cache_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn slow_initialization_does_not_block_other_directories() {
        let root = tempfile::tempdir().unwrap();
        let data_a = root.path().join("a");
        let paths = RuntimePaths::new(data_a.clone()).unwrap();
        let bootstrap = paths.layout().bootstrap();
        std::fs::create_dir_all(bootstrap.parent().unwrap()).unwrap();
        let blocker = std::fs::File::create(bootstrap).unwrap();
        blocker.lock().unwrap();
        let data_a = data_a.canonicalize().unwrap();
        let slow = std::thread::spawn(move || paths.open_database());
        let deadline = Instant::now() + Duration::from_secs(30);
        while !crate::db::session_store::root_initialization_in_progress(&data_a) {
            assert!(
                Instant::now() < deadline,
                "A never reached its bootstrap lock"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let other = RuntimePaths::new(root.path().join("b")).unwrap();
        let (done, completed) = std::sync::mpsc::channel();
        let fast = std::thread::spawn(move || done.send(other.open_database()));
        // A stays locked until B opens. The receive timeout detects a deadlock.
        let opened = completed.recv_timeout(Duration::from_secs(30));
        assert!(!slow.is_finished());
        blocker.unlock().unwrap();
        opened.expect("B waited for A to finish").unwrap();
        fast.join().unwrap().unwrap();
        assert!(slow.join().unwrap().is_ok());
    }

    #[test]
    fn same_directory_returns_one_pool() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let first = paths.open_database().unwrap();
        let again = paths.open_database().unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        let cached = Arc::downgrade(&first);
        drop(first);
        drop(again);
        assert!(cached.upgrade().is_none());
        assert!(paths.open_database().is_ok());
    }
}

#[cfg(test)]
mod model_history_step_replay_tests {
    use super::*;

    fn open_session_db(store: &SessionStore, id: &str) -> rusqlite::Connection {
        let global = rusqlite::Connection::open(store.db.data_dir().join("global.db")).unwrap();
        let key: String = global
            .query_row(
                "SELECT storage_key FROM deepseek_code_conversations WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        rusqlite::Connection::open(
            store
                .db
                .data_dir()
                .join("data")
                .join("sessions")
                .join(key)
                .join("session.db"),
        )
        .unwrap()
    }

    #[test]
    fn openai_replays_per_step_reasoning_and_tool_calls_without_merging() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(root.path(), "model", "provider").unwrap();
        store.append(&id, "user", "Inspect the repo").unwrap();
        let assistant_id = store.append(&id, "assistant", "Final answer").unwrap();

        let conn = open_session_db(&store, &id);
        conn.execute(
            "UPDATE deepseek_code_messages SET thinking = ?1 WHERE id = ?2",
            rusqlite::params!["thinking1\n\nthinking2\n\nthinking3", assistant_id],
        )
        .unwrap();
        message_repo::insert_tool_call(
            &conn,
            "call_1",
            &assistant_id,
            "Read",
            Some(r#"{"file_path":"a.rs"}"#),
            Some("content of a.rs"),
            false,
            0,
        )
        .unwrap();
        message_repo::insert_tool_call(
            &conn,
            "call_2",
            &assistant_id,
            "Read",
            Some(r#"{"file_path":"b.rs"}"#),
            Some("content of b.rs"),
            false,
            1,
        )
        .unwrap();
        crate::db::request_repo::save_request(
            &conn,
            &assistant_id,
            &json!({
                "id": "req-1",
                "number": 1,
                "startedAt": 1000,
                "responseBlocks": [
                    {"type": "thinking", "thinking": "thinking1"},
                    {"type": "tool_call", "id": "call_1", "name": "Read"}
                ]
            }),
        )
        .unwrap();
        crate::db::request_repo::save_request(
            &conn,
            &assistant_id,
            &json!({
                "id": "req-2",
                "number": 2,
                "startedAt": 2000,
                "responseBlocks": [
                    {"type": "thinking", "thinking": "thinking2"},
                    {"type": "tool_call", "id": "call_2", "name": "Read"}
                ]
            }),
        )
        .unwrap();
        crate::db::request_repo::save_request(
            &conn,
            &assistant_id,
            &json!({
                "id": "req-3",
                "number": 3,
                "startedAt": 3000,
                "responseBlocks": [
                    {"type": "thinking", "thinking": "thinking3"},
                    {"type": "text", "text": "Final answer"}
                ]
            }),
        )
        .unwrap();
        drop(conn);

        let history = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
        assert_eq!(
            history.len(),
            6,
            "user + 3 assistant steps + 2 tool results"
        );

        assert_eq!(history[0]["role"], "user");
        assert_eq!(history[0]["content"], "Inspect the repo");

        assert_eq!(history[1]["role"], "assistant");
        assert_eq!(history[1]["reasoning_content"], "thinking1");
        assert_eq!(history[1]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(history[1]["tool_calls"][0]["id"], "call_1");

        assert_eq!(history[2]["role"], "tool");
        assert_eq!(history[2]["tool_call_id"], "call_1");
        assert_eq!(history[2]["content"], "content of a.rs");

        assert_eq!(history[3]["role"], "assistant");
        assert_eq!(history[3]["reasoning_content"], "thinking2");
        assert_eq!(history[3]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(history[3]["tool_calls"][0]["id"], "call_2");

        assert_eq!(history[4]["role"], "tool");
        assert_eq!(history[4]["tool_call_id"], "call_2");
        assert_eq!(history[4]["content"], "content of b.rs");

        assert_eq!(history[5]["role"], "assistant");
        assert_eq!(history[5]["reasoning_content"], "thinking3");
        assert_eq!(history[5]["content"], "Final answer");
        assert!(history[5].get("tool_calls").is_none());
    }

    #[test]
    fn legacy_fallback_without_model_requests_replays_calls_and_thinking() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(root.path(), "model", "provider").unwrap();
        store.append(&id, "user", "Check legacy").unwrap();
        let assistant_id = store.append(&id, "assistant", "Legacy answer").unwrap();

        let conn = open_session_db(&store, &id);
        conn.execute(
            "UPDATE deepseek_code_messages SET thinking = ?1 WHERE id = ?2",
            rusqlite::params!["merged legacy thinking", assistant_id],
        )
        .unwrap();
        message_repo::insert_tool_call(
            &conn,
            "legacy_call_1",
            &assistant_id,
            "Read",
            Some(r#"{"file_path":"a.rs"}"#),
            Some("a"),
            false,
            0,
        )
        .unwrap();
        message_repo::insert_tool_call(
            &conn,
            "legacy_call_2",
            &assistant_id,
            "Read",
            Some(r#"{"file_path":"b.rs"}"#),
            Some("b"),
            false,
            1,
        )
        .unwrap();
        drop(conn);

        let history = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
        assert_eq!(
            history.len(),
            5,
            "user + merged assistant + 2 tools + final assistant"
        );

        assert_eq!(history[1]["role"], "assistant");
        assert_eq!(history[1]["reasoning_content"], "merged legacy thinking");
        assert_eq!(history[1]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(history[1]["tool_calls"][0]["id"], "legacy_call_1");
        assert_eq!(history[1]["tool_calls"][1]["id"], "legacy_call_2");

        assert_eq!(history[2]["role"], "tool");
        assert_eq!(history[2]["tool_call_id"], "legacy_call_1");
        assert_eq!(history[3]["role"], "tool");
        assert_eq!(history[3]["tool_call_id"], "legacy_call_2");

        assert_eq!(history[4]["role"], "assistant");
        assert_eq!(history[4]["content"], "Legacy answer");
        assert!(history[4].get("reasoning_content").is_none());
    }

    #[test]
    fn openai_replays_per_step_with_text_thinking_and_durable_inv_ids() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(root.path(), "model", "provider").unwrap();
        store.append(&id, "user", "Hide two buttons").unwrap();
        let assistant_id = store.append(&id, "assistant", "Done hiding").unwrap();

        let conn = open_session_db(&store, &id);
        conn.execute(
            "UPDATE deepseek_code_messages SET thinking = ?1 WHERE id = ?2",
            rusqlite::params!["step1step2step3", assistant_id],
        )
        .unwrap();
        let inv1 = format!("{assistant_id}:inv-aaaa-1");
        let inv2 = format!("{assistant_id}:inv-aaaa-2");
        let inv3 = format!("{assistant_id}:inv-aaaa-3");
        message_repo::insert_tool_call(
            &conn,
            &inv1,
            &assistant_id,
            "Bash",
            Some("{}"),
            Some("out1"),
            false,
            0,
        )
        .unwrap();
        message_repo::insert_tool_call(
            &conn,
            &inv2,
            &assistant_id,
            "Grep",
            Some("{}"),
            Some("out2"),
            false,
            1,
        )
        .unwrap();
        message_repo::insert_tool_call(
            &conn,
            &inv3,
            &assistant_id,
            "Read",
            Some("{}"),
            Some("out3"),
            false,
            2,
        )
        .unwrap();

        // Production model_requests shape: thinking uses `"text"` and tool_call uses provider `"call_..."` id.
        let req1 = json!([
            {"type": "thinking", "text": "Step 1 explore"},
            {"type": "tool_call", "id": "call_provider_1", "name": "Bash", "arguments": "{}"},
            {"type": "tool_call", "id": "call_provider_2", "name": "Grep", "arguments": "{}"}
        ])
        .to_string();
        let req2 = json!([
            {"type": "thinking", "text": "Step 2 read"},
            {"type": "tool_call", "id": "call_provider_3", "name": "Read", "arguments": "{}"}
        ])
        .to_string();
        let req3 = json!([
            {"type": "thinking", "text": "Step 3 report"},
            {"type": "text", "text": "Done hiding"}
        ])
        .to_string();
        for (idx, blocks) in [(1, req1), (2, req2), (3, req3)] {
            conn.execute(
                "INSERT INTO deepseek_code_model_requests (id, message_id, conversation_id, request_number, provider_id, model, api_format, status, started_at_ms, response_blocks_json)
                 VALUES (?1, ?2, ?3, ?4, 'p', 'm', 'openai', 'completed', ?5, ?6)",
                rusqlite::params![format!("req-{idx}"), assistant_id, id, idx, idx * 1000, blocks],
            )
            .unwrap();
        }
        drop(conn);

        let history = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
        assert_eq!(
            history.len(),
            7,
            "user + step1(asst+2tools) + step2(asst+1tool) + step3(asst)"
        );
        assert_eq!(history[1]["reasoning_content"], "Step 1 explore");
        assert_eq!(history[1]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(history[1]["tool_calls"][0]["id"], inv1);
        assert_eq!(history[1]["tool_calls"][1]["id"], inv2);
        assert_eq!(history[2]["tool_call_id"], inv1);
        assert_eq!(history[3]["tool_call_id"], inv2);
        assert_eq!(history[4]["reasoning_content"], "Step 2 read");
        assert_eq!(history[4]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(history[4]["tool_calls"][0]["id"], inv3);
        assert_eq!(history[5]["tool_call_id"], inv3);
        assert_eq!(history[6]["reasoning_content"], "Step 3 report");
        assert_eq!(history[6]["content"], "Done hiding");
    }

    #[test]
    fn openai_replays_exact_request_id_and_provider_call_id_even_with_skipped_same_tool_name() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(root.path(), "model", "provider").unwrap();
        store.append(&id, "user", "Run bash across steps").unwrap();
        let assistant_id = store
            .append(&id, "assistant", "Running both.\n\nAll done")
            .unwrap();

        let conn = open_session_db(&store, &id);
        let inv_step2_first = format!("{assistant_id}:inv-step2-first");
        let inv_step2_second = format!("{assistant_id}:inv-step2-second");
        // Intentionally insert step 2's second call with an earlier sort_order
        // and omit step 1's Bash call entirely: without `request_id` + `provider_call_id`,
        // step 1 would steal step 2's Bash call by tool name.
        message_repo::insert_tool_call(
            &conn,
            &inv_step2_second,
            &assistant_id,
            "Bash",
            Some(r#"{"command":"echo second"}"#),
            Some("second"),
            false,
            0,
        )
        .unwrap();
        message_repo::insert_tool_call(
            &conn,
            &inv_step2_first,
            &assistant_id,
            "Bash",
            Some(r#"{"command":"echo first"}"#),
            Some("first"),
            false,
            1,
        )
        .unwrap();

        let req1 = json!([
            {"type": "thinking", "text": "Step 1 skipped bash"},
            {"type": "tool_call", "id": "call_step1_bash", "name": "Bash", "arguments": "{}"}
        ])
        .to_string();
        let req2 = json!([
            {"type": "thinking", "text": "Step 2 two bashes"},
            {"type": "text", "text": "Running both."},
            {"type": "tool_call", "id": "call_step2_first", "name": "Bash", "arguments": "{}"},
            {"type": "tool_call", "id": "call_step2_second", "name": "Bash", "arguments": "{}"}
        ])
        .to_string();
        let req3 = json!([
            {"type": "thinking", "text": "Step 3 summary"},
            {"type": "text", "text": "All done"}
        ])
        .to_string();
        for (idx, blocks) in [(1, req1), (2, req2), (3, req3)] {
            conn.execute(
                "INSERT INTO deepseek_code_model_requests (id, message_id, conversation_id, request_number, provider_id, model, api_format, status, started_at_ms, response_blocks_json)
                 VALUES (?1, ?2, ?3, ?4, 'p', 'm', 'openai', 'completed', ?5, ?6)",
                rusqlite::params![format!("req-{idx}"), assistant_id, id, idx, idx * 1000, blocks],
            )
            .unwrap();
        }
        message_repo::set_tool_call_request_link(
            &conn,
            &inv_step2_first,
            Some("req-2"),
            Some("call_step2_first"),
        )
        .unwrap();
        message_repo::set_tool_call_request_link(
            &conn,
            &inv_step2_second,
            Some("req-2"),
            Some("call_step2_second"),
        )
        .unwrap();
        drop(conn);

        let history = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
        // user + step2(assistant + 2 tools) + final assistant (step 1 had no executed tool call)
        assert_eq!(history.len(), 5);
        assert_eq!(history[1]["role"], "assistant");
        assert_eq!(history[1]["reasoning_content"], "Step 2 two bashes");
        assert_eq!(history[1]["content"], "Running both.");
        assert_eq!(history[1]["tool_calls"].as_array().unwrap().len(), 2);
        // Order follows step 2's provider_call_id order (`first` then `second`).
        assert_eq!(history[1]["tool_calls"][0]["id"], "call_step2_first");
        assert_eq!(history[1]["tool_calls"][1]["id"], "call_step2_second");
        assert_eq!(history[2]["tool_call_id"], "call_step2_first");
        assert_eq!(history[2]["content"], "first");
        assert_eq!(history[3]["tool_call_id"], "call_step2_second");
        assert_eq!(history[3]["content"], "second");
        assert_eq!(history[4]["role"], "assistant");
        assert_eq!(history[4]["reasoning_content"], "Step 3 summary");
        assert_eq!(history[4]["content"], "All done");

        let history = store.model_history(&id, &ApiFormat::Anthropic).unwrap();
        for (index, (provider, occurrence)) in [
            ("call_step2_first", inv_step2_first),
            ("call_step2_second", inv_step2_second),
        ]
        .into_iter()
        .enumerate()
        {
            let call = &history[1]["content"][index + 1];
            let result = &history[2]["content"][index];
            assert_eq!(call["id"], provider);
            assert_eq!(result["tool_use_id"], provider);
            assert_eq!(
                crate::db::model_results::result_occurrence(result, "tool_use_id"),
                Some(occurrence.as_str())
            );
        }
        let conn = open_session_db(&store, &id);
        message_repo::update_message_content(&conn, &assistant_id, "Edited intro. All done")
            .unwrap();
        let edited = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
        assert_eq!(edited.last().unwrap()["content"], "Edited intro. All done");
    }

    #[test]
    fn openai_replays_persisted_encrypted_reasoning_across_turns_and_fork() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store
            .create(root.path(), "gpt-6.2-astra", "java-llm-proxy")
            .unwrap();

        store.append(&id, "user", "Turn 1: check config").unwrap();
        let turn1_asst = store.append(&id, "assistant", "Turn 1 answer").unwrap();
        let conn = open_session_db(&store, &id);
        let inv1 = format!("{turn1_asst}:inv-turn1-1");
        message_repo::insert_tool_call(
            &conn,
            &inv1,
            &turn1_asst,
            "Read",
            Some(r#"{"file_path":"a.rs"}"#),
            Some("a-body"),
            false,
            0,
        )
        .unwrap();
        let turn1_snapshots = json!([
            {
                "id": "req-t1-1",
                "number": 1,
                "startedAt": 1000,
                "responseBlocks": [
                    {"type": "tool_call", "id": "call_t1_1", "name": "Read", "arguments": "{\"file_path\":\"a.rs\"}"}
                ],
                "providerReasoning": {
                    "api": "openai-responses",
                    "provider": "java-llm-proxy",
                    "model": "gpt-6.2-astra",
                    "reasoning_only": true,
                    "items": [
                        {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "enc-t1-1"}
                    ]
                }
            },
            {
                "id": "req-t1-2",
                "number": 2,
                "startedAt": 2000,
                "responseBlocks": [
                    {"type": "text", "text": "Turn 1 answer"}
                ],
                "providerReasoning": {
                    "api": "openai-responses",
                    "provider": "java-llm-proxy",
                    "model": "gpt-6.2-astra",
                    "reasoning_only": true,
                    "items": [
                        {"type": "reasoning", "id": "rs_2", "summary": [], "encrypted_content": "enc-t1-2"}
                    ]
                }
            }
        ]);
        message_repo::save_request_snapshots(&conn, &turn1_asst, &turn1_snapshots).unwrap();
        message_repo::set_tool_call_request_link(&conn, &inv1, Some("req-t1-1"), Some("call_t1_1"))
            .unwrap();

        // Turn 2: 0-tool-call assistant turn with persisted encrypted reasoning.
        store.append(&id, "user", "Turn 2: follow up").unwrap();
        let turn2_asst = store.append(&id, "assistant", "Turn 2 answer").unwrap();
        let turn2_snapshots = json!([
            {
                "id": "req-t2-1",
                "number": 3,
                "startedAt": 3000,
                "responseBlocks": [
                    {"type": "text", "text": "Turn 2 answer"}
                ],
                "providerReasoning": {
                    "api": "openai-responses",
                    "provider": "java-llm-proxy",
                    "model": "gpt-6.2-astra",
                    "reasoning_only": true,
                    "items": [
                        {"type": "reasoning", "id": "rs_3", "summary": [], "encrypted_content": "enc-t2-1"}
                    ]
                }
            }
        ]);
        message_repo::save_request_snapshots(&conn, &turn2_asst, &turn2_snapshots).unwrap();
        drop(conn);

        let same_provider: crate::native_engine::provider_manager::ResolvedProvider = {
            let p: Provider = serde_json::from_value(json!({
                "id": "java-llm-proxy",
                "name": "java-llm-proxy",
                "base_url": "http://127.0.0.1:8318/tools/codex/v1",
                "api_key": "fixture",
                "api_format": "openai",
                "enabled": true,
                "models": [
                    {"id": "gpt-6.2-astra", "name": "gpt-6.2-astra", "api": "openai-responses", "enabled": true, "supports_vision": false, "supports_web_search": false},
                    {"id": "deepseek-v4.1-flash", "name": "deepseek-v4.1-flash", "api": "openai-responses", "enabled": true, "supports_vision": false, "supports_web_search": false}
                ]
            }))
            .unwrap();
            crate::native_engine::provider_manager::ResolvedProvider {
                model: p.models[0].clone(),
                provider: p,
            }
        };

        let verify_wire = |session_id: &str| {
            let history = store.model_history(session_id, &ApiFormat::OpenAI).unwrap();
            let msgs: Vec<_> = history
                .iter()
                .map(|m| serde_json::from_value(m.clone()).unwrap())
                .collect();
            let wire = crate::native_engine::provider_runtime::compaction_request(
                &same_provider,
                msgs,
                "sys",
                None,
            )
            .unwrap();
            let input = wire["input"].as_array().unwrap();
            let encrypted: Vec<&str> = input
                .iter()
                .filter(|item| item["type"] == "reasoning")
                .filter_map(|item| item["encrypted_content"].as_str())
                .collect();
            assert_eq!(encrypted, vec!["enc-t1-1", "enc-t1-2", "enc-t2-1"]);
            assert!(input
                .iter()
                .all(
                    |item| item.get("role").and_then(Value::as_str) != Some("assistant")
                        || item["content"] != json!([{"type": "output_text", "text": ""}])
                ));
            let fc = input
                .iter()
                .find(|item| item["type"] == "function_call")
                .unwrap();
            let fco = input
                .iter()
                .find(|item| item["type"] == "function_call_output")
                .unwrap();
            assert_eq!(fc["call_id"], fco["call_id"]);
        };

        verify_wire(&id);

        // Model switch drops all encrypted reasoning while preserving history.
        let mut switched = same_provider.clone();
        switched.model = switched.provider.models[1].clone();
        let history = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
        let msgs: Vec<_> = history
            .iter()
            .map(|m| serde_json::from_value(m.clone()).unwrap())
            .collect();
        let switched_wire = crate::native_engine::provider_runtime::compaction_request(
            &switched, msgs, "sys", None,
        )
        .unwrap();
        assert!(!switched_wire["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "reasoning"));

        // Forked session retains all three encrypted reasoning items and valid tool call pairing.
        let forked = store.fork(&id).unwrap();
        verify_wire(&forked);
    }

    #[test]
    fn openai_replays_persisted_plaintext_reasoning_across_turns_and_model_switch() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store
            .create(root.path(), "deepseek-v4.1-flash", "java-llm-proxy")
            .unwrap();

        store.append(&id, "user", "Turn 1").unwrap();
        let assistant = store.append(&id, "assistant", "Turn 1 answer").unwrap();
        let conn = open_session_db(&store, &id);
        let snapshots = json!([{
            "id": "req-plain-1",
            "number": 1,
            "startedAt": 1000,
            "responseBlocks": [{"type": "text", "text": "Turn 1 answer"}],
            "providerReasoning": {
                "api": "openai-responses",
                "provider": "java-llm-proxy",
                "model": "deepseek-v4.1-flash",
                "reasoning_only": true,
                "items": [
                    {"type": "reasoning", "id": "rs_plain", "summary": [{"type": "summary_text", "text": "checked config"}]}
                ]
            }
        }]);
        message_repo::save_request_snapshots(&conn, &assistant, &snapshots).unwrap();
        drop(conn);

        let p: Provider = serde_json::from_value(json!({
            "id": "java-llm-proxy",
            "name": "java-llm-proxy",
            "base_url": "http://127.0.0.1:8318/tools/codex/v1",
            "api_key": "fixture",
            "api_format": "openai",
            "enabled": true,
            "models": [
                {"id": "deepseek-v4.1-flash", "name": "deepseek-v4.1-flash", "api": "openai-responses", "enabled": true, "supports_vision": false, "supports_web_search": false},
                {"id": "gpt-6.2-astra", "name": "gpt-6.2-astra", "api": "openai-responses", "enabled": true, "supports_vision": false, "supports_web_search": false}
            ]
        }))
        .unwrap();
        let resolved = |model_id: &str| crate::native_engine::provider_manager::ResolvedProvider {
            model: p.models.iter().find(|m| m.id == model_id).unwrap().clone(),
            provider: p.clone(),
        };
        let reasoning_items = |model: &crate::native_engine::provider_manager::ResolvedProvider| {
            let history = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
            let msgs: Vec<_> = history
                .iter()
                .map(|m| serde_json::from_value(m.clone()).unwrap())
                .collect();
            let wire =
                crate::native_engine::provider_runtime::compaction_request(model, msgs, "sys", None)
                    .unwrap();
            wire["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == "reasoning")
                .cloned()
                .collect::<Vec<_>>()
        };

        let same = reasoning_items(&resolved("deepseek-v4.1-flash"));
        assert_eq!(same.len(), 1);
        assert_eq!(same[0]["summary"][0]["text"], "checked config");

        // The target accepts portable plaintext, so the switch keeps it without
        // the issuer's opaque blob or its server-side item ID.
        let switched = reasoning_items(&resolved("gpt-6.2-astra"));
        assert_eq!(switched.len(), 1);
        assert_eq!(switched[0]["summary"][0]["text"], "checked config");
        assert!(switched[0].get("encrypted_content").is_none());
        assert!(switched[0].get("id").is_none());

        // A target that only replays its own encrypted state drops it.
        let mut strict = resolved("gpt-6.2-astra");
        strict.model.reasoning_replay = Some(crate::config::ReasoningReplay::Encrypted);
        assert!(reasoning_items(&strict).is_empty());
    }

    #[test]
    fn replay_rows_preserves_order_without_duplicating_pre_steer_narration() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(root.path(), "model", "provider").unwrap();

        store.append(&id, "user", "initial task").unwrap();
        let a1 = store.append(&id, "assistant", "running probe").unwrap();
        let conn = open_session_db(&store, &id);
        let inv1 = format!("{a1}:call_1");
        message_repo::insert_tool_call(
            &conn,
            &inv1,
            &a1,
            "Read",
            Some(r#"{"file_path":"a.rs"}"#),
            Some("ok"),
            false,
            0,
        )
        .unwrap();
        let req1 = json!([
            {"type": "text", "text": "running probe"},
            {"type": "tool_call", "id": "call_1", "name": "Read", "arguments": "{}"}
        ])
        .to_string();
        conn.execute(
            "INSERT INTO deepseek_code_model_requests (id, message_id, conversation_id, request_number, provider_id, model, api_format, status, started_at_ms, response_blocks_json)
             VALUES ('req-1', ?1, ?2, 1, 'p', 'm', 'openai', 'completed', 1000, ?3)",
            rusqlite::params![a1, id, req1],
        )
        .unwrap();
        message_repo::set_tool_call_request_link(&conn, &inv1, Some("req-1"), Some("call_1"))
            .unwrap();
        drop(conn);

        store.append(&id, "user", "mid-turn steer").unwrap();
        store.append(&id, "assistant", "final steered answer").unwrap();

        for format in [ApiFormat::OpenAI, ApiFormat::Anthropic] {
            let history = store.model_history(&id, &format).unwrap();
            let serialized = serde_json::to_string(&history).unwrap();
            assert_eq!(
                serialized.matches("running probe").count(),
                1,
                "pre-steer narration must not be duplicated after tool result ({format:?}): {serialized}"
            );
            let probe = history
                .iter()
                .position(|m| m.to_string().contains("running probe"))
                .unwrap();
            let steer = history
                .iter()
                .position(|m| m.to_string().contains("mid-turn steer"))
                .unwrap();
            let final_ans = history
                .iter()
                .position(|m| m.to_string().contains("final steered answer"))
                .unwrap();
            assert!(probe < steer && steer < final_ans, "{serialized}");
        }
    }

    #[test]
    fn replay_rows_keeps_text_only_segment_before_end_of_turn_steer() {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(root.path(), "model", "provider").unwrap();

        store.append(&id, "user", "first ask").unwrap();
        let a1 = store.append(&id, "assistant", "first reply").unwrap();
        let conn = open_session_db(&store, &id);
        let req1 = json!([{"type": "text", "text": "first reply"}]).to_string();
        conn.execute(
            "INSERT INTO deepseek_code_model_requests (id, message_id, conversation_id, request_number, provider_id, model, api_format, status, started_at_ms, response_blocks_json)
             VALUES ('req-1', ?1, ?2, 1, 'p', 'm', 'openai', 'completed', 1000, ?3)",
            rusqlite::params![a1, id, req1],
        )
        .unwrap();
        drop(conn);

        store.append(&id, "user", "deferred steer").unwrap();
        store.append(&id, "assistant", "second reply").unwrap();

        let history = store.model_history(&id, &ApiFormat::OpenAI).unwrap();
        let contents: Vec<_> = history
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert_eq!(
            contents,
            vec!["first ask", "first reply", "deferred steer", "second reply"]
        );
    }
}

#[cfg(test)]
mod account_scope_tests {
    use super::*;

    #[test]
    fn a_confined_account_reaches_only_its_workspace_and_data() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let scope = AccountScope {
            data_dir: root.path().join("users").join("bob"),
            confined: true,
        };
        std::fs::create_dir_all(scope.workspace()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), scope.workspace().join("escape")).unwrap();
        with_scope_sync(scope.clone(), || {
            assert_eq!(resolve_default_data_dir().unwrap(), scope.data_dir);
            assert!(account_allows(&scope.workspace().join("new/file.rs")));
            assert!(account_allows(&scope.data_dir.join("config/config.json")));
            assert!(!account_allows(outside.path()));
            assert!(!account_allows(&scope.workspace().join("../../alice")));
            #[cfg(unix)]
            assert!(!account_allows(&scope.workspace().join("escape/secret")));
            let error = crate::tools::resolve_path("/etc/hostname", &scope.workspace().to_string_lossy())
                .unwrap_err();
            assert!(error.to_string().contains("outside allowed directories"));
        });
        let owner = AccountScope { confined: false, ..scope };
        with_scope_sync(owner, || assert!(account_allows(outside.path())));
        assert!(account_scope().is_none(), "the binding ends with the closure");
    }
}
