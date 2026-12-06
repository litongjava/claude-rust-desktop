//! `dcl acp`: an Agent Client Protocol (ACP) server over stdio.
//!
//! ACP clients (Zed, ds-harness-remote, ...) speak JSON-RPC 2.0 on stdin/stdout.
//! Every prompt runs one headless `dcl` turn in SDK stream-json mode, so the real
//! engine, tools, permissions, and persisted session are shared with `dcl` and
//! Desktop. The first turn of an ACP session creates the conversation with
//! `--session-id`; later turns resume it with `--resume`.
//!
//! Supported: `initialize`, `authenticate`, `session/new`, `session/load`,
//! `session/list`, `session/prompt`, `session/cancel`, `session/set_model`.
//! Agent output is streamed through `session/update` (`agent_message_chunk`,
//! `agent_thought_chunk`, `tool_call`, `tool_call_update`); `session/load`
//! replays the saved conversation with the same updates plus
//! `user_message_chunk`. Tool approvals go through `session/request_permission`
//! (single-use allow/reject). Cancelling interrupts the running turn so it is
//! recorded as cancelled, and stops the process only if it does not finish.
use crate::headless::{
    self, configured_default, content_text, model_catalog, qualified, tool_output, Control, Stop,
    TurnEvent, Verdict,
};
use anyhow::Result;
use deepseek_code_core::runtime::RuntimePaths;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, Mutex},
};

const PROTOCOL_VERSION: i64 = 1;
/// Sessions per `session/list` page.
const LIST_PAGE: usize = 100;

struct Session {
    cwd: PathBuf,
    /// Model chosen with `session/set_model` (or `DCL_ACP_MODEL`), passed as `-m`.
    model: Mutex<Option<String>>,
    /// The model a turn uses when none was chosen: the configured default for
    /// a new session, the saved model for a loaded one.
    default_model: Option<String>,
    /// Controls the running turn, if any.
    control: Mutex<Option<mpsc::UnboundedSender<Control>>>,
    /// The session's `dcl` child, kept between turns.
    worker: headless::Worker,
}

struct Server {
    paths: RuntimePaths,
    /// `--permission-mode` given to `dcl acp`, forwarded to every turn.
    permission_mode: Option<String>,
    out: mpsc::UnboundedSender<Value>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Responses to requests this agent sent to the client (permission prompts).
    pending: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    next_id: AtomicI64,
}

type RpcResult = Result<Value, (i64, String)>;

pub async fn run(paths: RuntimePaths, permission_mode: Option<String>) -> Result<()> {
    let (out, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(value) = rx.recv().await {
            let mut line = value.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });
    let server = Arc::new(Server {
        paths,
        permission_mode,
        out,
        sessions: Mutex::default(),
        pending: Mutex::default(),
        next_id: AtomicI64::new(1),
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            server.send(error_response(Value::Null, -32700, "Parse error"));
            continue;
        };
        if message.get("method").is_some() {
            let server = server.clone();
            tokio::spawn(async move { server.dispatch(message).await });
        } else if let Some(id) = message["id"].as_i64() {
            if let Some(tx) = server.pending.lock().await.remove(&id) {
                let _ = tx.send(message);
            }
        }
    }
    // Client closed stdin: stop every running turn and flush output.
    for session in server.sessions.lock().await.values() {
        if let Some(control) = session.control.lock().await.take() {
            let _ = control.send(Control::Cancel);
        }
    }
    drop(server);
    let _ = writer.await;
    Ok(())
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn invalid(message: &str) -> (i64, String) {
    (-32602, message.to_owned())
}

fn internal(error: impl std::fmt::Display) -> (i64, String) {
    (-32603, error.to_string())
}

impl Server {
    fn send(&self, value: Value) {
        let _ = self.out.send(value);
    }

    fn notify(&self, session_id: &str, update: Value) {
        self.send(json!({
            "jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":session_id,"update":update}
        }));
    }

    async fn dispatch(self: Arc<Self>, message: Value) {
        let method = message["method"].as_str().unwrap_or("").to_owned();
        let params = message["params"].clone();
        let id = message.get("id").cloned();
        let result = match method.as_str() {
            "initialize" => Ok(self.initialize()),
            "authenticate" => Ok(json!({})),
            "session/new" => self.new_session(&params).await,
            "session/load" => self.load_session(&params).await,
            "session/list" => self.list_sessions(&params).await,
            "session/prompt" => self.prompt(&params).await,
            "session/cancel" => {
                self.cancel(&params).await;
                Ok(Value::Null)
            }
            "session/set_model" => self.set_model(&params).await,
            other => Err((-32601, format!("Method not found: {other}"))),
        };
        // Notifications carry no id and get no response.
        let Some(id) = id else { return };
        self.send(match result {
            Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
            Err((code, message)) => error_response(id, code, &message),
        });
    }

    fn initialize(&self) -> Value {
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": {"list": {}},
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true},
                "mcpCapabilities": {"http": false, "sse": false}
            },
            "agentInfo": {"name": "deepseek-code", "title": "DeepSeek Code", "version": env!("CARGO_PKG_VERSION")},
            "authMethods": []
        })
    }

    /// Enabled models plus the one a new session would use, read fresh so a
    /// provider configured while the server runs shows up in the next session.
    async fn models(&self) -> (Vec<(String, String)>, Option<String>) {
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || {
            let catalog = paths
                .providers()
                .map(|providers| model_catalog(&providers))
                .unwrap_or_default();
            (catalog, configured_default(&paths))
        })
        .await
        .unwrap_or_default()
    }

    async fn register(&self, id: String, cwd: PathBuf, default_model: Option<String>) -> RpcResult {
        let (catalog, configured) = self.models().await;
        let session = Arc::new(Session {
            cwd,
            model: Mutex::new(
                std::env::var("DCL_ACP_MODEL")
                    .ok()
                    .filter(|m| !m.is_empty()),
            ),
            default_model: default_model.or(configured),
            control: Mutex::new(None),
            worker: Default::default(),
        });
        let current = session
            .model
            .lock()
            .await
            .clone()
            .or_else(|| session.default_model.clone());
        self.sessions.lock().await.insert(id.clone(), session);
        let mut result = json!({"sessionId": id});
        if let Some(models) = models_state(&catalog, current.as_deref()) {
            result["models"] = models;
        }
        Ok(result)
    }

    async fn new_session(&self, params: &Value) -> RpcResult {
        let cwd = directory(params)?;
        self.register(uuid::Uuid::new_v4().to_string(), cwd, None)
            .await
    }

    async fn load_session(&self, params: &Value) -> RpcResult {
        let cwd = directory(params)?;
        let id = params["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("sessionId is required"))?
            .to_owned();
        if let Some(live) = self.sessions.lock().await.get(&id) {
            if live.control.lock().await.is_some() {
                return Err((-32000, "A prompt is running in this session".to_owned()));
            }
        }
        let paths = self.paths.clone();
        let lookup = id.clone();
        let (row, messages) =
            tokio::task::spawn_blocking(move || paths.open_stores()?.conversation_detail(&lookup))
                .await
                .map_err(internal)?
                .map_err(|error| internal(format!("{error:#}")))?;
        let row = row.ok_or_else(|| invalid("Unknown sessionId"))?;
        // The saved conversation must be replayed before the response.
        for update in history_updates(&messages) {
            self.notify(&id, update);
        }
        let saved = row
            .model
            .filter(|model| !model.is_empty())
            .map(|model| qualified(row.provider.as_deref(), model));
        let mut result = self.register(id, cwd, saved).await?;
        result
            .as_object_mut()
            .map(|fields| fields.remove("sessionId"));
        Ok(result)
    }

    async fn list_sessions(&self, params: &Value) -> RpcResult {
        let cwd = match params["cwd"].as_str() {
            Some(path) => {
                let path = Path::new(path);
                if !path.is_absolute() {
                    return Err(invalid("cwd must be an absolute path"));
                }
                Some(canonical(path))
            }
            None => None,
        };
        let offset = match params["cursor"].as_str() {
            Some(cursor) => cursor
                .parse::<usize>()
                .map_err(|_| invalid("Invalid cursor"))?,
            None => 0,
        };
        let paths = self.paths.clone();
        let rows = tokio::task::spawn_blocking(move || paths.list_published_sessions())
            .await
            .map_err(internal)?
            .map_err(|error| internal(format!("{error:#}")))?;
        let entries = rows
            .into_iter()
            .filter(|row| !row.archived)
            .filter_map(|row| {
                let path = row
                    .workspace_path
                    .as_deref()
                    .map(Path::new)
                    .filter(|path| path.is_absolute())?;
                Some(SessionEntry {
                    id: row.id,
                    cwd: canonical(path),
                    title: row.title.filter(|title| !title.trim().is_empty()),
                    updated_at: row.updated_at,
                })
            })
            .collect();
        Ok(session_page(entries, cwd.as_deref(), offset))
    }

    async fn session(&self, params: &Value) -> Result<(String, Arc<Session>), (i64, String)> {
        let id = params["sessionId"].as_str().unwrap_or("").to_owned();
        let session = self.sessions.lock().await.get(&id).cloned();
        session
            .map(|session| (id, session))
            .ok_or_else(|| invalid("Unknown sessionId"))
    }

    async fn set_model(&self, params: &Value) -> RpcResult {
        let (_, session) = self.session(params).await?;
        let model = params["modelId"]
            .as_str()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("modelId is required"))?;
        *session.model.lock().await = Some(model.to_owned());
        Ok(json!({}))
    }

    async fn cancel(&self, params: &Value) {
        if let Ok((_, session)) = self.session(params).await {
            if let Some(control) = session.control.lock().await.take() {
                let _ = control.send(Control::Cancel);
            }
        }
    }

    async fn prompt(self: &Arc<Self>, params: &Value) -> RpcResult {
        let (id, session) = self.session(params).await?;
        let text = prompt_text(&params["prompt"]);
        if text.trim().is_empty() {
            return Err(invalid("prompt has no text content"));
        }
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        {
            let mut slot = session.control.lock().await;
            if slot.is_some() {
                return Err((
                    -32000,
                    "A prompt is already running for this session".to_owned(),
                ));
            }
            *slot = Some(control_tx);
        }
        let outcome = self.run_turn(&id, &session, text, control_rx).await;
        session.control.lock().await.take();
        match outcome {
            Ok(Stop::EndTurn) => Ok(json!({"stopReason": "end_turn"})),
            Ok(Stop::MaxTokens) => Ok(json!({"stopReason": "max_tokens"})),
            Ok(Stop::Cancelled) => Ok(json!({"stopReason": "cancelled"})),
            Err(error) => Err(internal(format!("{error:#}"))),
        }
    }

    async fn run_turn(
        self: &Arc<Self>,
        id: &str,
        session: &Arc<Session>,
        text: String,
        control: mpsc::UnboundedReceiver<Control>,
    ) -> Result<Stop> {
        let request = headless::TurnRequest {
            data_dir: self.paths.data_dir.clone(),
            cwd: session.cwd.clone(),
            session_id: id.to_owned(),
            resume: headless::saved(&self.paths, id).await,
            model: session.model.lock().await.clone(),
            effort: None,
            permission_mode: self.permission_mode.clone(),
            sandbox: None,
            content: json!(text),
        };
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let turn = session.worker.run(request, events_tx, control);
        tokio::pin!(turn);
        let mut announced: HashSet<String> = HashSet::new();
        let outcome = loop {
            tokio::select! {
                biased;
                Some(event) = events.recv() => self.forward(id, event, &mut announced),
                outcome = &mut turn => break outcome,
            }
        };
        while let Ok(event) = events.try_recv() {
            self.forward(id, event, &mut announced);
        }
        outcome
    }

    /// Streams one turn event to the client as a `session/update`.
    fn forward(self: &Arc<Self>, id: &str, event: TurnEvent, announced: &mut HashSet<String>) {
        match event {
            TurnEvent::Text(delta) => self.notify(id, text_update("agent_message_chunk", &delta)),
            TurnEvent::Thinking(delta) => {
                self.notify(id, text_update("agent_thought_chunk", &delta))
            }
            TurnEvent::ToolStart {
                id: call,
                name,
                input,
            } => {
                if announced.insert(call.clone()) {
                    self.notify(id, tool_call(&call, &name, &input));
                }
            }
            TurnEvent::ToolResult {
                id: call,
                failed,
                output,
            } => self.notify(id, tool_result(&call, failed, &output)),
            TurnEvent::Permission {
                id: call,
                name,
                input,
                reply,
            } => {
                if announced.insert(call.clone()) {
                    self.notify(id, tool_call(&call, &name, &input));
                }
                // The turn keeps streaming and stays cancellable while the client decides.
                let server = self.clone();
                let session_id = id.to_owned();
                tokio::spawn(async move {
                    let mut reply = reply;
                    let request_id = server.next_id.fetch_add(1, Ordering::Relaxed);
                    tokio::select! {
                        verdict = server.ask_permission(request_id, &session_id, &call, &name, &input) => {
                            let _ = reply.send(verdict);
                        }
                        // The turn ended (cancelled) before the client answered.
                        _ = reply.closed() => {
                            server.pending.lock().await.remove(&request_id);
                        }
                    }
                });
            }
        }
    }

    /// Asks the client to approve one tool call; any failure counts as a rejection.
    async fn ask_permission(
        &self,
        request_id: i64,
        session_id: &str,
        call: &str,
        name: &str,
        input: &Value,
    ) -> Verdict {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(request_id, tx);
        self.send(json!({
            "jsonrpc":"2.0","id":request_id,"method":"session/request_permission",
            "params":{
                "sessionId":session_id,
                "toolCall":{"toolCallId":call,"title":tool_title(name, input),"kind":tool_kind(name),
                            "status":"pending","rawInput":input},
                "options":[
                    {"optionId":"allow_once","name":"Allow","kind":"allow_once"},
                    {"optionId":"allow_always","name":"Allow for this session","kind":"allow_always"},
                    {"optionId":"reject_once","name":"Reject","kind":"reject_once"}
                ]
            }
        }));
        let Ok(response) = rx.await else {
            return Verdict::Deny;
        };
        let outcome = &response["result"]["outcome"];
        if outcome["outcome"] != "selected" {
            return Verdict::Deny;
        }
        match outcome["optionId"].as_str() {
            Some("allow_once") => Verdict::Once,
            Some("allow_always") => Verdict::Session,
            _ => Verdict::Deny,
        }
    }
}

fn directory(params: &Value) -> Result<PathBuf, (i64, String)> {
    params["cwd"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .ok_or_else(|| invalid("cwd must be an existing absolute directory"))
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

/// The ACP `models` state; the current model is listed even when it is not
/// a catalog entry (an alias or a temporary provider).
fn models_state(catalog: &[(String, String)], current: Option<&str>) -> Option<Value> {
    let current = current
        .map(str::to_owned)
        .or_else(|| catalog.first().map(|(id, _)| id.clone()))?;
    let mut available: Vec<Value> = catalog
        .iter()
        .map(|(id, name)| json!({"modelId": id, "name": name}))
        .collect();
    if !catalog.iter().any(|(id, _)| *id == current) {
        available.insert(0, json!({"modelId": current, "name": current}));
    }
    Some(json!({"currentModelId": current, "availableModels": available}))
}

struct SessionEntry {
    id: String,
    cwd: PathBuf,
    title: Option<String>,
    updated_at: String,
}

/// Newest first, optionally limited to one directory, `LIST_PAGE` per page.
fn session_page(mut entries: Vec<SessionEntry>, cwd: Option<&Path>, offset: usize) -> Value {
    entries.retain(|entry| cwd.is_none_or(|cwd| entry.cwd == cwd));
    let time = |entry: &SessionEntry| {
        chrono::DateTime::parse_from_rfc3339(&entry.updated_at)
            .map(|t| t.timestamp_millis())
            .unwrap_or(0)
    };
    entries.sort_by(|a, b| time(b).cmp(&time(a)).then_with(|| a.id.cmp(&b.id)));
    let total = entries.len();
    let sessions: Vec<Value> = entries
        .into_iter()
        .skip(offset)
        .take(LIST_PAGE)
        .map(|entry| {
            let mut session =
                json!({"sessionId": entry.id, "cwd": entry.cwd, "updatedAt": entry.updated_at});
            if let Some(title) = entry.title {
                session["title"] = json!(title);
            }
            session
        })
        .collect();
    let next = offset + LIST_PAGE;
    json!({"sessions": sessions, "nextCursor": (next < total).then(|| next.to_string())})
}

/// `session/update` payloads that replay a saved conversation: user text,
/// then for each answer its reasoning, tool calls with results, and text.
fn history_updates(messages: &[Value]) -> Vec<Value> {
    let mut updates = Vec::new();
    for message in messages {
        if message["is_compact_boundary"].as_bool().unwrap_or(false) {
            continue;
        }
        match message["role"].as_str().unwrap_or("") {
            "user" => {
                let text = content_text(&message["content"]);
                if !text.trim().is_empty() {
                    updates.push(text_update("user_message_chunk", &text));
                }
            }
            "assistant" => {
                if let Some(thinking) = message["thinking"]
                    .as_str()
                    .filter(|t| !t.trim().is_empty())
                {
                    updates.push(text_update("agent_thought_chunk", thinking));
                }
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    // The same id the live turn streamed, so a client can match them.
                    let id = call["id"].as_str().unwrap_or("");
                    let name = call["name"].as_str().unwrap_or("tool");
                    updates.push(tool_call(id, name, &call["input"]));
                    // A call without a result never finished.
                    let failed = call["status"] != "done";
                    updates.push(tool_result(
                        id,
                        failed,
                        call["result"].as_str().unwrap_or(""),
                    ));
                }
                let text = content_text(&message["content"]);
                if !text.trim().is_empty() {
                    updates.push(text_update("agent_message_chunk", &text));
                }
            }
            _ => {}
        }
    }
    updates
}

fn text_update(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate":kind,"content":{"type":"text","text":text}})
}

fn prompt_text(blocks: &Value) -> String {
    let mut parts = Vec::new();
    for block in blocks.as_array().into_iter().flatten() {
        match block["type"].as_str().unwrap_or("") {
            "text" => parts.extend(block["text"].as_str().map(str::to_owned)),
            "resource_link" => parts.extend(
                block["uri"]
                    .as_str()
                    .map(|uri| format!("@{}", uri.trim_start_matches("file://"))),
            ),
            "resource" => {
                let resource = &block["resource"];
                if let Some(text) = resource["text"].as_str() {
                    let uri = resource["uri"].as_str().unwrap_or("context");
                    parts.push(format!("<context uri=\"{uri}\">\n{text}\n</context>"));
                }
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "Read" | "NotebookRead" => "read",
        "Glob" | "Grep" | "LS" => "search",
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "ApplyPatch" => "edit",
        "Bash" | "BashOutput" | "KillShell" => "execute",
        "WebFetch" | "WebSearch" => "fetch",
        "Task" | "Agent" | "TodoWrite" | "ExitPlanMode" => "think",
        _ => "other",
    }
}

fn tool_title(name: &str, input: &Value) -> String {
    let detail = [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
    ]
    .iter()
    .find_map(|key| input[*key].as_str())
    .map(|value| {
        value
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect::<String>()
    });
    match detail {
        Some(detail) if !detail.is_empty() => format!("{name}: {detail}"),
        _ => name.to_owned(),
    }
}

fn tool_call(call: &str, name: &str, input: &Value) -> Value {
    json!({
        "sessionUpdate":"tool_call","toolCallId":call,"title":tool_title(name, input),
        "kind":tool_kind(name),"status":"in_progress","rawInput":input
    })
}

fn tool_result(call: &str, failed: bool, output: &str) -> Value {
    json!({
        "sessionUpdate":"tool_call_update","toolCallId":call,
        "status": if failed {"failed"} else {"completed"},
        "content": [{"type":"content","content":{"type":"text","text":tool_output(output)}}]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_text_joins_text_and_context() {
        let blocks = json!([
            {"type":"text","text":"read this"},
            {"type":"resource_link","uri":"file:///tmp/a.rs","name":"a.rs"},
            {"type":"resource","resource":{"uri":"file:///tmp/b.rs","text":"fn b() {}"}},
            {"type":"image","data":"x","mimeType":"image/png"}
        ]);
        let text = prompt_text(&blocks);
        assert!(text.starts_with("read this\n\n@/tmp/a.rs\n\n<context uri=\"file:///tmp/b.rs\">"));
        assert!(text.contains("fn b() {}"));
    }

    #[test]
    fn tool_metadata_maps_to_acp_kinds() {
        assert_eq!(tool_kind("Bash"), "execute");
        assert_eq!(tool_kind("Edit"), "edit");
        assert_eq!(tool_kind("ApplyPatch"), "edit");
        assert_eq!(tool_kind("Mystery"), "other");
        assert_eq!(
            tool_title("Bash", &json!({"command":"echo hi\nmore"})),
            "Bash: echo hi"
        );
        assert_eq!(tool_title("Task", &json!({})), "Task");
    }

    fn provider(
        id: &str,
        enabled: bool,
        models: Value,
    ) -> deepseek_code_core::native_engine::provider_manager::Provider {
        serde_json::from_value(json!({
            "id": id, "name": id.to_uppercase(), "base_url": "http://127.0.0.1:1", "api_key": "",
            "api_format": "openai", "enabled": enabled, "models": models
        }))
        .unwrap()
    }

    fn model(id: &str, enabled: bool, text: bool) -> Value {
        json!({"id": id, "name": format!("{id} name"), "enabled": enabled, "supports_text": text,
               "supports_tools": true, "supports_streaming": true, "supports_web_search": false})
    }

    #[test]
    fn catalog_lists_enabled_text_models_of_enabled_providers() {
        let providers = vec![
            provider(
                "ds",
                true,
                json!([
                    model("flash", true, true),
                    model("off", false, true),
                    model("image", true, false)
                ]),
            ),
            provider("gone", false, json!([model("pro", true, true)])),
        ];
        assert_eq!(
            model_catalog(&providers),
            vec![("ds::flash".to_owned(), "flash name (DS)".to_owned())]
        );
    }

    #[test]
    fn models_state_keeps_the_current_model_listed() {
        let catalog = vec![("ds::flash".to_owned(), "Flash".to_owned())];
        let state = models_state(&catalog, Some("ds::flash")).unwrap();
        assert_eq!(state["currentModelId"], "ds::flash");
        assert_eq!(state["availableModels"].as_array().unwrap().len(), 1);
        let alias = models_state(&catalog, Some("sonnet")).unwrap();
        assert_eq!(
            alias["availableModels"][0],
            json!({"modelId":"sonnet","name":"sonnet"})
        );
        assert_eq!(
            models_state(&catalog, None).unwrap()["currentModelId"],
            "ds::flash"
        );
        assert!(models_state(&[], None).is_none());
    }

    fn entry(id: &str, cwd: &str, updated: &str) -> SessionEntry {
        SessionEntry {
            id: id.into(),
            cwd: cwd.into(),
            title: Some(format!("title {id}")),
            updated_at: updated.into(),
        }
    }

    #[test]
    fn session_pages_are_newest_first_and_filtered_by_directory() {
        let entries = vec![
            entry("old", "/a", "2026-12-01T00:00:00+00:00"),
            entry("new", "/a", "2026-12-03T00:00:00+00:00"),
            entry("other", "/b", "2026-12-02T00:00:00+00:00"),
        ];
        let page = session_page(entries, Some(Path::new("/a")), 0);
        let ids: Vec<_> = page["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["new", "old"]);
        assert_eq!(page["sessions"][0]["cwd"], "/a");
        assert_eq!(page["sessions"][0]["title"], "title new");
        assert!(page["nextCursor"].is_null());
    }

    #[test]
    fn session_pages_continue_with_a_cursor() {
        let entries: Vec<_> = (0..LIST_PAGE + 5)
            .map(|i| {
                entry(
                    &format!("s{i:03}"),
                    "/a",
                    &format!("2026-12-01T00:{:02}:{:02}+00:00", i / 60, i % 60),
                )
            })
            .collect();
        let first = session_page(entries, None, 0);
        assert_eq!(first["sessions"].as_array().unwrap().len(), LIST_PAGE);
        assert_eq!(first["nextCursor"], LIST_PAGE.to_string());
        let entries: Vec<_> = (0..LIST_PAGE + 5)
            .map(|i| {
                entry(
                    &format!("s{i:03}"),
                    "/a",
                    &format!("2026-12-01T00:{:02}:{:02}+00:00", i / 60, i % 60),
                )
            })
            .collect();
        let rest = session_page(entries, None, LIST_PAGE);
        assert_eq!(rest["sessions"].as_array().unwrap().len(), 5);
        assert_eq!(rest["sessions"][4]["sessionId"], "s000");
        assert!(rest["nextCursor"].is_null());
    }

    #[test]
    fn history_replays_turns_with_tools_in_order() {
        let messages = json!([
            {"id":"u1","role":"user","content":"run it","is_compact_boundary":false},
            {"id":"a1","role":"assistant","content":"Done.","thinking":"plan",
             "tool_calls":[
                {"id":"bash-1","name":"Bash","input":{"command":"echo hi"},"result":"{\"exit_code\":0,\"stdout\":\"hi\\n\",\"stderr\":\"\"}","status":"done"},
                {"id":"w-1","name":"Write","input":{"file_path":"a"},"result":null,"status":"running"}
             ]},
            {"id":"c1","role":"user","content":"summary","is_compact_boundary":true},
            {"id":"u2","role":"user","content":[{"type":"text","text":"again"},{"type":"image"}]}
        ]);
        let updates = history_updates(messages.as_array().unwrap());
        let kinds: Vec<_> = updates
            .iter()
            .map(|u| u["sessionUpdate"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "user_message_chunk",
                "agent_thought_chunk",
                "tool_call",
                "tool_call_update",
                "tool_call",
                "tool_call_update",
                "agent_message_chunk",
                "user_message_chunk"
            ]
        );
        assert_eq!(updates[0]["content"]["text"], "run it");
        assert_eq!(updates[2]["toolCallId"], "bash-1");
        assert_eq!(updates[2]["title"], "Bash: echo hi");
        assert_eq!(updates[3]["status"], "completed");
        assert_eq!(updates[3]["content"][0]["content"]["text"], "hi\n");
        assert_eq!(updates[5]["status"], "failed");
        assert_eq!(updates[6]["content"]["text"], "Done.");
        assert_eq!(updates[7]["content"]["text"], "again");
    }
}
