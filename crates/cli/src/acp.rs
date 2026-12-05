//! `dcl acp`: an Agent Client Protocol (ACP) server over stdio.
//!
//! ACP clients (Zed, ds-harness-remote, ...) speak JSON-RPC 2.0 on stdin/stdout.
//! Every prompt runs one headless `dcl` turn in SDK stream-json mode, so the real
//! engine, tools, permissions, and persisted session are shared with `dcl` and
//! Desktop. The first turn of an ACP session creates the conversation with
//! `--session-id`; later turns resume it with `--resume`.
//!
//! Supported: `initialize`, `authenticate`, `session/new`, `session/prompt`,
//! `session/cancel`, `session/set_model`. Agent output is streamed through
//! `session/update` (`agent_message_chunk`, `agent_thought_chunk`, `tool_call`,
//! `tool_call_update`); tool approvals go through `session/request_permission`
//! (single-use allow/reject).
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot, Mutex},
};

const PROTOCOL_VERSION: i64 = 1;

struct Session {
    cwd: PathBuf,
    model: Mutex<Option<String>>,
    /// Set after the first turn has created the persisted conversation.
    started: Mutex<bool>,
    /// Cancels the running turn, if any.
    cancel: Mutex<Option<oneshot::Sender<()>>>,
}

struct Server {
    out: mpsc::UnboundedSender<Value>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Responses to requests this agent sent to the client (permission prompts).
    pending: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    next_id: AtomicI64,
}

pub async fn run() -> Result<()> {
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
            "authenticate" => Ok(Value::Null),
            "session/new" => self.new_session(&params).await,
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
                "loadSession": false,
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true},
                "mcpCapabilities": {"http": false, "sse": false}
            },
            "agentInfo": {"name": "deepseek-code", "title": "DeepSeek Code", "version": env!("CARGO_PKG_VERSION")},
            "authMethods": []
        })
    }

    async fn new_session(&self, params: &Value) -> Result<Value, (i64, String)> {
        let cwd = params["cwd"]
            .as_str()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_dir())
            .ok_or((-32602, "cwd must be an existing absolute directory".to_owned()))?;
        let id = uuid::Uuid::new_v4().to_string();
        self.sessions.lock().await.insert(
            id.clone(),
            Arc::new(Session {
                cwd,
                model: Mutex::new(std::env::var("DCL_ACP_MODEL").ok().filter(|m| !m.is_empty())),
                started: Mutex::new(false),
                cancel: Mutex::new(None),
            }),
        );
        Ok(json!({"sessionId": id}))
    }

    async fn session(&self, params: &Value) -> Result<(String, Arc<Session>), (i64, String)> {
        let id = params["sessionId"].as_str().unwrap_or("").to_owned();
        let session = self.sessions.lock().await.get(&id).cloned();
        session
            .map(|session| (id, session))
            .ok_or((-32602, "Unknown sessionId".to_owned()))
    }

    async fn set_model(&self, params: &Value) -> Result<Value, (i64, String)> {
        let (_, session) = self.session(params).await?;
        let model = params["modelId"].as_str().filter(|m| !m.is_empty());
        *session.model.lock().await = model.map(str::to_owned);
        Ok(json!({}))
    }

    async fn cancel(&self, params: &Value) {
        if let Ok((_, session)) = self.session(params).await {
            if let Some(cancel) = session.cancel.lock().await.take() {
                let _ = cancel.send(());
            }
        }
    }

    async fn prompt(self: &Arc<Self>, params: &Value) -> Result<Value, (i64, String)> {
        let (id, session) = self.session(params).await?;
        let text = prompt_text(&params["prompt"]);
        if text.trim().is_empty() {
            return Err((-32602, "prompt has no text content".to_owned()));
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
            Err(error) => Err((-32603, format!("{error:#}"))),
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
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json"])
            .args(["--permission-prompt-tool", "stdio", "-C"])
            .arg(&session.cwd);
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

        let mut tools: HashMap<String, (String, Value)> = HashMap::new();
        let mut announced: HashSet<String> = HashSet::new();
        let mut stop = "end_turn";
        loop {
            let line = tokio::select! {
                _ = &mut cancel => {
                    let _ = child.kill().await;
                    *started = true;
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
                        self.notify(id, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":delta}}));
                    }
                }
                "thinking" => {
                    let delta = frame["delta"].as_str().or_else(|| frame["thinking"].as_str());
                    if let Some(delta) = delta.filter(|d| !d.is_empty()) {
                        self.notify(id, json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":delta}}));
                    }
                }
                "tool_start" => {
                    let call = frame["id"].as_str().unwrap_or("").to_owned();
                    let name = frame["name"].as_str().unwrap_or("tool").to_owned();
                    tools.insert(call.clone(), (name.clone(), frame["input"].clone()));
                    if announced.insert(call.clone()) {
                        self.notify(id, tool_call(&call, &name, &frame["input"]));
                    }
                }
                "tool_result" => {
                    let call = frame["id"].as_str().unwrap_or("");
                    let failed = frame["is_error"].as_bool().unwrap_or(false);
                    let output = tool_output(frame["output"].as_str().unwrap_or(""));
                    self.notify(id, json!({
                        "sessionUpdate":"tool_call_update","toolCallId":call,
                        "status": if failed {"failed"} else {"completed"},
                        "content": [{"type":"content","content":{"type":"text","text":output}}]
                    }));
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
                            let _ = child.kill().await;
                            *started = true;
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
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => "edit",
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
}
