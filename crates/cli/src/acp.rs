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
use anyhow::{Context, Result};
use clap::Parser;
use deepseek_code_core::runtime::RuntimePaths;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, Mutex},
};

const PROTOCOL_VERSION: i64 = 1;
/// Sessions per `session/list` page.
const LIST_PAGE: usize = 100;
/// How long an interrupted turn may take to record its cancellation.
const INTERRUPT_GRACE: Duration = Duration::from_secs(10);

struct Session {
    cwd: PathBuf,
    /// Model chosen with `session/set_model` (or `DCL_ACP_MODEL`), passed as `-m`.
    model: Mutex<Option<String>>,
    /// The model a turn uses when none was chosen: the configured default for
    /// a new session, the saved model for a loaded one.
    default_model: Option<String>,
    /// Set after the first turn has created the persisted conversation.
    started: Mutex<bool>,
    /// Cancels the running turn, if any.
    cancel: Mutex<Option<oneshot::Sender<()>>>,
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
        if let Some(cancel) = session.cancel.lock().await.take() {
            let _ = cancel.send(());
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

    async fn register(&self, id: String, cwd: PathBuf, default_model: Option<String>, started: bool) -> RpcResult {
        let (catalog, configured) = self.models().await;
        let session = Arc::new(Session {
            cwd,
            model: Mutex::new(std::env::var("DCL_ACP_MODEL").ok().filter(|m| !m.is_empty())),
            default_model: default_model.or(configured),
            started: Mutex::new(started),
            cancel: Mutex::new(None),
        });
        let current = session.model.lock().await.clone().or_else(|| session.default_model.clone());
        self.sessions.lock().await.insert(id.clone(), session);
        let mut result = json!({"sessionId": id});
        if let Some(models) = models_state(&catalog, current.as_deref()) {
            result["models"] = models;
        }
        Ok(result)
    }

    async fn new_session(&self, params: &Value) -> RpcResult {
        let cwd = directory(params)?;
        self.register(uuid::Uuid::new_v4().to_string(), cwd, None, false).await
    }

    async fn load_session(&self, params: &Value) -> RpcResult {
        let cwd = directory(params)?;
        let id = params["sessionId"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| invalid("sessionId is required"))?.to_owned();
        if let Some(live) = self.sessions.lock().await.get(&id) {
            if live.cancel.lock().await.is_some() {
                return Err((-32000, "A prompt is running in this session".to_owned()));
            }
        }
        let paths = self.paths.clone();
        let lookup = id.clone();
        let (row, messages) = tokio::task::spawn_blocking(move || paths.open_stores()?.conversation_detail(&lookup))
            .await
            .map_err(internal)?
            .map_err(|error| internal(format!("{error:#}")))?;
        let row = row.ok_or_else(|| invalid("Unknown sessionId"))?;
        // The saved conversation must be replayed before the response.
        for update in history_updates(&messages) {
            self.notify(&id, update);
        }
        let saved = row.model.filter(|model| !model.is_empty()).map(|model| qualified(row.provider.as_deref(), model));
        let mut result = self.register(id, cwd, saved, true).await?;
        result.as_object_mut().map(|fields| fields.remove("sessionId"));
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
            Some(cursor) => cursor.parse::<usize>().map_err(|_| invalid("Invalid cursor"))?,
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
                let path = row.workspace_path.as_deref().map(Path::new).filter(|path| path.is_absolute())?;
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
        session.map(|session| (id, session)).ok_or_else(|| invalid("Unknown sessionId"))
    }

    async fn set_model(&self, params: &Value) -> RpcResult {
        let (_, session) = self.session(params).await?;
        let model = params["modelId"].as_str().filter(|m| !m.is_empty()).ok_or_else(|| invalid("modelId is required"))?;
        *session.model.lock().await = Some(model.to_owned());
        Ok(json!({}))
    }

    async fn cancel(&self, params: &Value) {
        if let Ok((_, session)) = self.session(params).await {
            if let Some(cancel) = session.cancel.lock().await.take() {
                let _ = cancel.send(());
            }
        }
    }

    async fn prompt(self: &Arc<Self>, params: &Value) -> RpcResult {
        let (id, session) = self.session(params).await?;
        let text = prompt_text(&params["prompt"]);
        if text.trim().is_empty() {
            return Err(invalid("prompt has no text content"));
        }
        let (cancel_tx, cancel_rx) = oneshot::channel();
        {
            let mut slot = session.cancel.lock().await;
            if slot.is_some() {
                return Err((-32000, "A prompt is already running for this session".to_owned()));
            }
            *slot = Some(cancel_tx);
        }
        let outcome = self.run_turn(&id, &session, &text, cancel_rx).await;
        session.cancel.lock().await.take();
        match outcome {
            Ok(stop) => Ok(json!({"stopReason": stop})),
            Err(error) => Err(internal(format!("{error:#}"))),
        }
    }

    async fn run_turn(
        self: &Arc<Self>,
        id: &str,
        session: &Arc<Session>,
        text: &str,
        mut cancel: oneshot::Receiver<()>,
    ) -> Result<&'static str> {
        let exe = std::env::current_exe().context("locate dcl executable")?;
        let mut command = Command::new(exe);
        command
            .arg("--data-dir")
            .arg(&self.paths.data_dir)
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json"])
            .args(["--permission-prompt-tool", "stdio", "-C"])
            .arg(&session.cwd);
        if let Some(mode) = &self.permission_mode {
            command.args(["--permission-mode", mode]);
        }
        if let Some(model) = session.model.lock().await.as_deref() {
            command.args(["-m", model]);
        }
        let mut started = session.started.lock().await;
        command.args([if *started { "--resume" } else { "--session-id" }, id]);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = command.spawn().context("spawn dcl turn")?;
        let mut stdin = child.stdin.take().context("child stdin")?;
        let mut lines = BufReader::new(child.stdout.take().context("child stdout")?).lines();
        let user = json!({"type":"user","message":{"role":"user","content":text}});
        stdin.write_all(format!("{user}\n").as_bytes()).await?;
        stdin.flush().await?;

        let mut announced: HashSet<String> = HashSet::new();
        let mut stop = "end_turn";
        loop {
            let line = tokio::select! {
                _ = &mut cancel => {
                    *started = true;
                    interrupt(&mut child, &mut stdin, &mut lines).await;
                    return Ok("cancelled");
                }
                line = lines.next_line() => line?,
            };
            let Some(line) = line else {
                anyhow::bail!("dcl exited before finishing the turn");
            };
            let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue };
            match frame["type"].as_str().unwrap_or("") {
                "text" => {
                    if let Some(delta) = frame["delta"].as_str().filter(|d| !d.is_empty()) {
                        self.notify(id, text_update("agent_message_chunk", delta));
                    }
                }
                "thinking" => {
                    let delta = frame["delta"].as_str().or_else(|| frame["thinking"].as_str());
                    if let Some(delta) = delta.filter(|d| !d.is_empty()) {
                        self.notify(id, text_update("agent_thought_chunk", delta));
                    }
                }
                "tool_start" => {
                    let call = frame["id"].as_str().unwrap_or("").to_owned();
                    let name = frame["name"].as_str().unwrap_or("tool");
                    if announced.insert(call.clone()) {
                        self.notify(id, tool_call(&call, name, &frame["input"]));
                    }
                }
                "tool_result" => {
                    let call = frame["id"].as_str().unwrap_or("");
                    let failed = frame["is_error"].as_bool().unwrap_or(false);
                    self.notify(id, tool_result(call, failed, frame["output"].as_str().unwrap_or("")));
                }
                "control_request" if frame["request"]["subtype"] == "can_use_tool" => {
                    let request = &frame["request"];
                    let call = request["tool_use_id"].as_str().unwrap_or("").to_owned();
                    let name = request["tool_name"].as_str().unwrap_or("tool");
                    if announced.insert(call.clone()) {
                        self.notify(id, tool_call(&call, name, &request["input"]));
                    }
                    let verdict = tokio::select! {
                        _ = &mut cancel => {
                            *started = true;
                            interrupt(&mut child, &mut stdin, &mut lines).await;
                            return Ok("cancelled");
                        }
                        verdict = self.ask_permission(id, &call, name, &request["input"]) => verdict,
                    };
                    let behavior = if verdict {
                        json!({"behavior":"allow","updatedInput":request["input"]})
                    } else {
                        json!({"behavior":"deny","message":"The user rejected this tool call."})
                    };
                    let reply = json!({"type":"control_response","response":{
                        "subtype":"success","request_id":frame["request_id"],"response":behavior}});
                    stdin.write_all(format!("{reply}\n").as_bytes()).await?;
                    stdin.flush().await?;
                }
                "result" => {
                    *started = true;
                    if frame["is_error"].as_bool().unwrap_or(false) {
                        let message = frame["error"].as_str().unwrap_or("The turn failed");
                        anyhow::bail!("{message}");
                    }
                    if frame["stop_reason"] == "max_tokens" {
                        stop = "max_tokens";
                    }
                    break;
                }
                _ => {}
            }
        }
        drop(stdin);
        let _ = child.wait().await;
        Ok(stop)
    }

    /// Asks the client to approve one tool call; any failure counts as a rejection.
    async fn ask_permission(&self, session_id: &str, call: &str, name: &str, input: &Value) -> bool {
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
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
                    {"optionId":"reject_once","name":"Reject","kind":"reject_once"}
                ]
            }
        }));
        let Ok(response) = rx.await else { return false };
        let outcome = &response["result"]["outcome"];
        outcome["outcome"] == "selected" && outcome["optionId"] == "allow_once"
    }
}

/// Asks the turn to stop so it records the cancellation, then waits for its
/// result; a turn that does not finish in time is killed.
async fn interrupt(child: &mut Child, stdin: &mut ChildStdin, lines: &mut Lines<BufReader<ChildStdout>>) {
    let request = json!({"type":"control_request","request_id":"acp-cancel","request":{"subtype":"interrupt"}});
    let sent = stdin.write_all(format!("{request}\n").as_bytes()).await.is_ok() && stdin.flush().await.is_ok();
    let finished = sent
        && tokio::time::timeout(INTERRUPT_GRACE, async {
            while let Ok(Some(line)) = lines.next_line().await {
                if serde_json::from_str::<Value>(&line).is_ok_and(|frame| frame["type"] == "result") {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
    if finished {
        // Closing stdin lets the finished process exit by itself.
        let _ = stdin.shutdown().await;
        if tokio::time::timeout(INTERRUPT_GRACE, child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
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

/// The model `dcl -p` uses without `-m`, in `provider::model` form when it
/// comes from a configured provider.
fn configured_default(paths: &RuntimePaths) -> Option<String> {
    let cli = crate::args::Cli::try_parse_from(["dcl"]).ok()?;
    let selection = crate::config::select(&cli, paths, None, None).ok()?;
    Some(qualified(Some(&selection.provider_id), selection.model))
}

/// `provider::model`, except for the temporary provider `dcl` builds from
/// flags or environment, which `-m` cannot name.
fn qualified(provider: Option<&str>, model: String) -> String {
    match provider {
        Some(provider) if !provider.is_empty() && provider != "cli-runtime" => format!("{provider}::{model}"),
        _ => model,
    }
}

/// Every enabled text model of every enabled provider, as `provider::model` ids.
fn model_catalog(providers: &[deepseek_code_core::native_engine::provider_manager::Provider]) -> Vec<(String, String)> {
    providers
        .iter()
        .filter(|provider| provider.enabled)
        .flat_map(|provider| {
            provider
                .models
                .iter()
                .filter(|model| model.enabled && model.supports_text)
                .map(move |model| {
                    let name = if model.name.is_empty() { &model.id } else { &model.name };
                    (format!("{}::{}", provider.id, model.id), format!("{name} ({})", provider.name))
                })
        })
        .collect()
}

/// The ACP `models` state; the current model is listed even when it is not
/// a catalog entry (an alias or a temporary provider).
fn models_state(catalog: &[(String, String)], current: Option<&str>) -> Option<Value> {
    let current = current.map(str::to_owned).or_else(|| catalog.first().map(|(id, _)| id.clone()))?;
    let mut available: Vec<Value> = catalog.iter().map(|(id, name)| json!({"modelId": id, "name": name})).collect();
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
    let time = |entry: &SessionEntry| chrono::DateTime::parse_from_rfc3339(&entry.updated_at).map(|t| t.timestamp_millis()).unwrap_or(0);
    entries.sort_by(|a, b| time(b).cmp(&time(a)).then_with(|| a.id.cmp(&b.id)));
    let total = entries.len();
    let sessions: Vec<Value> = entries
        .into_iter()
        .skip(offset)
        .take(LIST_PAGE)
        .map(|entry| {
            let mut session = json!({"sessionId": entry.id, "cwd": entry.cwd, "updatedAt": entry.updated_at});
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
                if let Some(thinking) = message["thinking"].as_str().filter(|t| !t.trim().is_empty()) {
                    updates.push(text_update("agent_thought_chunk", thinking));
                }
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    // The same id the live turn streamed, so a client can match them.
                    let id = call["id"].as_str().unwrap_or("");
                    let name = call["name"].as_str().unwrap_or("tool");
                    updates.push(tool_call(id, name, &call["input"]));
                    // A call without a result never finished.
                    let failed = call["status"] != "done";
                    updates.push(tool_result(id, failed, call["result"].as_str().unwrap_or("")));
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

/// Plain text of stored content: a string or the text blocks of an array.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn text_update(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate":kind,"content":{"type":"text","text":text}})
}

fn prompt_text(blocks: &Value) -> String {
    let mut parts = Vec::new();
    for block in blocks.as_array().into_iter().flatten() {
        match block["type"].as_str().unwrap_or("") {
            "text" => parts.extend(block["text"].as_str().map(str::to_owned)),
            "resource_link" => {
                parts.extend(block["uri"].as_str().map(|uri| format!("@{}", uri.trim_start_matches("file://"))))
            }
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
    let detail = ["command", "file_path", "path", "pattern", "url", "query", "description"]
        .iter()
        .find_map(|key| input[*key].as_str())
        .map(|value| value.lines().next().unwrap_or("").chars().take(120).collect::<String>());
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

/// Shell results arrive as a JSON document; show their stdout/stderr like a terminal.
fn tool_output(output: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(output) {
        if value.get("exit_code").is_some() {
            let stdout = value["stdout"].as_str().unwrap_or("");
            let stderr = value["stderr"].as_str().unwrap_or("");
            return format!("{stdout}{stderr}");
        }
    }
    output.to_owned()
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
        assert_eq!(tool_title("Bash", &json!({"command":"echo hi\nmore"})), "Bash: echo hi");
        assert_eq!(tool_title("Task", &json!({})), "Task");
    }

    #[test]
    fn shell_results_show_terminal_output() {
        let shell = r#"{"exit_code":0,"stdout":"hi\n","stderr":""}"#;
        assert_eq!(tool_output(shell), "hi\n");
        assert_eq!(tool_output("plain"), "plain");
    }

    fn provider(id: &str, enabled: bool, models: Value) -> deepseek_code_core::native_engine::provider_manager::Provider {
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
            provider("ds", true, json!([model("flash", true, true), model("off", false, true), model("image", true, false)])),
            provider("gone", false, json!([model("pro", true, true)])),
        ];
        assert_eq!(model_catalog(&providers), vec![("ds::flash".to_owned(), "flash name (DS)".to_owned())]);
    }

    #[test]
    fn models_state_keeps_the_current_model_listed() {
        let catalog = vec![("ds::flash".to_owned(), "Flash".to_owned())];
        let state = models_state(&catalog, Some("ds::flash")).unwrap();
        assert_eq!(state["currentModelId"], "ds::flash");
        assert_eq!(state["availableModels"].as_array().unwrap().len(), 1);
        let alias = models_state(&catalog, Some("sonnet")).unwrap();
        assert_eq!(alias["availableModels"][0], json!({"modelId":"sonnet","name":"sonnet"}));
        assert_eq!(models_state(&catalog, None).unwrap()["currentModelId"], "ds::flash");
        assert!(models_state(&[], None).is_none());
    }

    #[test]
    fn temporary_providers_are_not_named_in_model_ids() {
        assert_eq!(qualified(Some("ds"), "flash".into()), "ds::flash");
        assert_eq!(qualified(Some("cli-runtime"), "deepseek-flash".into()), "deepseek-flash");
        assert_eq!(qualified(None, "sonnet".into()), "sonnet");
    }

    fn entry(id: &str, cwd: &str, updated: &str) -> SessionEntry {
        SessionEntry { id: id.into(), cwd: cwd.into(), title: Some(format!("title {id}")), updated_at: updated.into() }
    }

    #[test]
    fn session_pages_are_newest_first_and_filtered_by_directory() {
        let entries = vec![
            entry("old", "/a", "2026-12-01T00:00:00+00:00"),
            entry("new", "/a", "2026-12-03T00:00:00+00:00"),
            entry("other", "/b", "2026-12-02T00:00:00+00:00"),
        ];
        let page = session_page(entries, Some(Path::new("/a")), 0);
        let ids: Vec<_> = page["sessions"].as_array().unwrap().iter().map(|s| s["sessionId"].as_str().unwrap()).collect();
        assert_eq!(ids, ["new", "old"]);
        assert_eq!(page["sessions"][0]["cwd"], "/a");
        assert_eq!(page["sessions"][0]["title"], "title new");
        assert!(page["nextCursor"].is_null());
    }

    #[test]
    fn session_pages_continue_with_a_cursor() {
        let entries: Vec<_> = (0..LIST_PAGE + 5)
            .map(|i| entry(&format!("s{i:03}"), "/a", &format!("2026-12-01T00:{:02}:{:02}+00:00", i / 60, i % 60)))
            .collect();
        let first = session_page(entries, None, 0);
        assert_eq!(first["sessions"].as_array().unwrap().len(), LIST_PAGE);
        assert_eq!(first["nextCursor"], LIST_PAGE.to_string());
        let entries: Vec<_> = (0..LIST_PAGE + 5)
            .map(|i| entry(&format!("s{i:03}"), "/a", &format!("2026-12-01T00:{:02}:{:02}+00:00", i / 60, i % 60)))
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
        let kinds: Vec<_> = updates.iter().map(|u| u["sessionUpdate"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            ["user_message_chunk", "agent_thought_chunk", "tool_call", "tool_call_update", "tool_call", "tool_call_update", "agent_message_chunk", "user_message_chunk"]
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
