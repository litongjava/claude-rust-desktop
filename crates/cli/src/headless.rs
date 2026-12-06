//! Headless turns and saved-session reads shared by the stdio protocol
//! servers (`dcl acp`, `dcl app-server`).
//!
//! Each session keeps one `dcl -p` child in SDK stream-json mode across its
//! turns, so the real engine, tools, permissions and persisted session are
//! shared with `dcl` and Desktop, and startup (MCP servers included) is paid
//! once rather than on every turn. The child's frames become [`TurnEvent`]s;
//! the caller answers tool approvals and may steer or cancel the turn through
//! [`Control`].
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, Mutex},
    time::Instant,
};

/// How long an interrupted turn may take to record its cancellation, and an
/// idle child to exit after its input closes.
const GRACE: Duration = Duration::from_secs(10);
/// How long a stop requested before the turn started may wait for it.
const START_GRACE: Duration = Duration::from_secs(60);
/// An unused child is closed after this long, so idle sessions do not keep
/// their MCP servers running.
const IDLE: Duration = Duration::from_secs(10 * 60);

pub struct TurnRequest {
    pub data_dir: PathBuf,
    pub cwd: PathBuf,
    pub session_id: String,
    /// Resume the saved conversation instead of creating it.
    pub resume: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    /// A sandbox mode passed as `--sandbox`; none leaves the child's settings.
    pub sandbox: Option<String>,
    /// SDK user message content: a string or text/`image_url` blocks.
    pub content: Value,
}

pub enum TurnEvent {
    Text(String),
    Thinking(String),
    ToolStart {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        failed: bool,
        output: String,
    },
    /// A tool waits for approval. The reply closes when the turn ends
    /// without an answer.
    Permission {
        id: String,
        name: String,
        input: Value,
        reply: oneshot::Sender<Verdict>,
    },
}

/// A client's answer to a tool approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Deny,
    /// Allow this call only.
    Once,
    /// Allow this call, and calls like it for the rest of the session.
    Session,
}

pub enum Control {
    /// Interrupt the turn so it is recorded as cancelled.
    Cancel,
    /// Add a user message to the running turn.
    Steer(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    EndTurn,
    MaxTokens,
    Cancelled,
}

/// The settings a child is started with; a turn with other settings gets a
/// new child.
#[derive(Clone, PartialEq, Eq)]
struct Launch {
    data_dir: PathBuf,
    cwd: PathBuf,
    session_id: String,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<String>,
    sandbox: Option<String>,
}

struct Process {
    launch: Launch,
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    idle_since: Instant,
}

impl Process {
    fn spawn(launch: Launch, resume: bool) -> Result<Self> {
        let exe = std::env::current_exe().context("locate dcl executable")?;
        let mut command = Command::new(exe);
        command
            .arg("--data-dir")
            .arg(&launch.data_dir)
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .args(["--permission-prompt-tool", "stdio", "-C"])
            .arg(&launch.cwd);
        if let Some(mode) = &launch.sandbox {
            command.args(["--sandbox", mode]);
        }
        if let Some(mode) = &launch.permission_mode {
            command.args(["--permission-mode", mode]);
        }
        if let Some(model) = &launch.model {
            command.args(["-m", model]);
        }
        if let Some(effort) = &launch.effort {
            command.args(["--effort", effort]);
        }
        command.args([
            if resume { "--resume" } else { "--session-id" },
            &launch.session_id,
        ]);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = command.spawn().context("spawn dcl")?;
        let stdin = child.stdin.take().context("child stdin")?;
        let lines = BufReader::new(child.stdout.take().context("child stdout")?).lines();
        Ok(Self {
            launch,
            child,
            stdin,
            lines,
            idle_since: Instant::now(),
        })
    }

    /// Closes the child's input so it finishes by itself; one that does not
    /// is killed.
    async fn close(self) {
        let Self {
            mut child,
            stdin,
            lines,
            ..
        } = self;
        // Dropping is what closes the pipe; `shutdown` on a child's stdin does
        // not. Nothing reads further output, so the child must not block on a
        // full pipe either.
        drop(stdin);
        drop(lines);
        if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
    }
}

/// One session's `dcl` child, kept between its turns. Clones share it.
#[derive(Clone, Default)]
pub struct Worker(Arc<Mutex<Option<Process>>>);

impl Worker {
    /// Runs one turn to its end, reusing the session's child when its
    /// settings still match. Events stop when this returns; a closed control
    /// channel does not cancel the turn.
    pub async fn run(
        &self,
        request: TurnRequest,
        events: mpsc::UnboundedSender<TurnEvent>,
        control: mpsc::UnboundedReceiver<Control>,
    ) -> Result<Stop> {
        let mut slot = self.0.lock().await;
        let launch = Launch {
            data_dir: request.data_dir,
            cwd: request.cwd,
            session_id: request.session_id,
            model: request.model,
            effort: request.effort,
            permission_mode: request.permission_mode,
            sandbox: request.sandbox,
        };
        let reusable = match slot.as_mut() {
            Some(process) => process.launch == launch && process.child.try_wait()?.is_none(),
            None => false,
        };
        if !reusable {
            if let Some(old) = slot.take() {
                old.close().await;
            }
            *slot = Some(Process::spawn(launch, request.resume)?);
        }
        let process = slot.as_mut().expect("child started above");
        let outcome = turn(process, request.content, events, control).await;
        match &outcome {
            // The child keeps serving the session; close it once it idles.
            Ok(_) | Err(TurnError::Failed(_)) => {
                process.idle_since = Instant::now();
                self.close_when_idle();
            }
            Err(TurnError::Broken(_)) => {
                if let Some(old) = slot.take() {
                    old.close().await;
                }
            }
        }
        outcome.map_err(TurnError::into_inner)
    }

    fn close_when_idle(&self) {
        let worker = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            tokio::time::sleep(IDLE).await;
            let Some(worker) = worker.upgrade() else {
                return;
            };
            // A running turn holds the lock and arranges its own check.
            let Ok(mut slot) = worker.try_lock() else {
                return;
            };
            if slot
                .as_ref()
                .is_some_and(|p| p.idle_since.elapsed() >= IDLE)
            {
                if let Some(process) = slot.take() {
                    process.close().await;
                }
            }
        });
    }
}

enum TurnError {
    /// The turn failed; the child is fine for the next one.
    Failed(anyhow::Error),
    /// The child can no longer be used.
    Broken(anyhow::Error),
}

impl TurnError {
    fn into_inner(self) -> anyhow::Error {
        match self {
            Self::Failed(error) | Self::Broken(error) => error,
        }
    }
}

fn broken(error: impl Into<anyhow::Error>) -> TurnError {
    TurnError::Broken(error.into())
}

async fn turn(
    process: &mut Process,
    content: Value,
    events: mpsc::UnboundedSender<TurnEvent>,
    mut control: mpsc::UnboundedReceiver<Control>,
) -> Result<Stop, TurnError> {
    let Process { stdin, lines, .. } = process;
    write_frame(stdin, &user_frame(content))
        .await
        .map_err(broken)?;

    // Approvals are answered while the turn keeps streaming and stays cancellable.
    let (answers_tx, mut answers) = mpsc::unbounded_channel::<(Value, Value, Verdict)>();
    let mut control_open = true;
    // dcl drops a message it has not started yet, unsaved; a stop asked for
    // before then waits for the turn to start, so the message is recorded
    // with the interrupted turn.
    let mut started = false;
    let mut cancel_asked: Option<Instant> = None;
    let mut interrupted: Option<Instant> = None;
    loop {
        let deadline = interrupted
            .map(|at| at + GRACE)
            .or(cancel_asked.map(|at| at + START_GRACE));
        tokio::select! {
            command = control.recv(), if control_open && cancel_asked.is_none() => match command {
                Some(Control::Cancel) => {
                    cancel_asked = Some(Instant::now());
                    if started {
                        interrupt(stdin).await.map_err(broken)?;
                        interrupted = cancel_asked;
                    }
                }
                Some(Control::Steer(content)) => write_frame(stdin, &user_frame(content)).await.map_err(broken)?,
                None => control_open = false,
            },
            // An interrupted turn that does not end in time takes its child with it.
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                return Err(broken(anyhow::anyhow!("dcl did not stop the turn in time")));
            }
            Some((request_id, request, verdict)) = answers.recv() => {
                let behavior = permission_response(&request, verdict);
                write_frame(stdin, &json!({"type":"control_response","response":{
                    "subtype":"success","request_id":request_id,"response":behavior}})).await.map_err(broken)?;
            }
            line = lines.next_line() => {
                let Some(line) = line.map_err(broken)? else {
                    return Err(broken(anyhow::anyhow!("dcl exited before finishing the turn")));
                };
                let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue };
                match frame["type"].as_str().unwrap_or("") {
                    "turn_timing" if frame["turn"]["status"] == "running" => {
                        started = true;
                        if cancel_asked.is_some() && interrupted.is_none() {
                            interrupt(stdin).await.map_err(broken)?;
                            interrupted = Some(Instant::now());
                        }
                    }
                    "text" => {
                        if let Some(delta) = frame["delta"].as_str().filter(|d| !d.is_empty()) {
                            let _ = events.send(TurnEvent::Text(delta.to_owned()));
                        }
                    }
                    "thinking" => {
                        let delta = frame["delta"].as_str().or_else(|| frame["thinking"].as_str());
                        if let Some(delta) = delta.filter(|d| !d.is_empty()) {
                            let _ = events.send(TurnEvent::Thinking(delta.to_owned()));
                        }
                    }
                    "tool_start" => {
                        let _ = events.send(TurnEvent::ToolStart {
                            id: frame["id"].as_str().unwrap_or("").to_owned(),
                            name: frame["name"].as_str().unwrap_or("tool").to_owned(),
                            input: frame["input"].clone(),
                        });
                    }
                    "tool_result" => {
                        let _ = events.send(TurnEvent::ToolResult {
                            id: frame["id"].as_str().unwrap_or("").to_owned(),
                            failed: frame["is_error"].as_bool().unwrap_or(false),
                            output: frame["output"].as_str().unwrap_or("").to_owned(),
                        });
                    }
                    "control_request" if frame["request"]["subtype"] == "can_use_tool" => {
                        let request = &frame["request"];
                        let (reply, verdict) = oneshot::channel();
                        let _ = events.send(TurnEvent::Permission {
                            id: request["tool_use_id"].as_str().unwrap_or("").to_owned(),
                            name: request["tool_name"].as_str().unwrap_or("tool").to_owned(),
                            input: request["input"].clone(),
                            reply,
                        });
                        let answers = answers_tx.clone();
                        let request_id = frame["request_id"].clone();
                        let request = request.clone();
                        tokio::spawn(async move {
                            tokio::select! {
                                // A dropped reply counts as a rejection.
                                verdict = verdict => {
                                    let _ = answers.send((request_id, request, verdict.unwrap_or(Verdict::Deny)));
                                }
                                // The turn ended first; dropping `verdict` tells the caller.
                                _ = answers.closed() => {}
                            }
                        });
                    }
                    "result" => {
                        if cancel_asked.is_some() {
                            return Ok(Stop::Cancelled);
                        }
                        if frame["is_error"].as_bool().unwrap_or(false) {
                            let message = frame["error"].as_str().unwrap_or("The turn failed");
                            return Err(TurnError::Failed(anyhow::anyhow!("{message}")));
                        }
                        return Ok(if frame["stop_reason"] == "max_tokens" {
                            Stop::MaxTokens
                        } else {
                            Stop::EndTurn
                        });
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The SDK answer to a `can_use_tool` request. A session-wide allow adds a
/// session-only rule, so the same site, command or tool is not asked about
/// again until the session ends.
fn permission_response(request: &Value, verdict: Verdict) -> Value {
    let tool = request["tool_name"].as_str().unwrap_or("");
    let input = &request["input"];
    if verdict == Verdict::Deny {
        return json!({"behavior":"deny","message":"The user rejected this tool call."});
    }
    // Local and intranet fetches take an explicit scope instead of a rule.
    if tool == "WebFetchHttp" {
        let scope = if verdict == Verdict::Session {
            "http_session"
        } else {
            "http_once"
        };
        return json!({"behavior":"allow","httpScope":scope});
    }
    let mut response = json!({"behavior":"allow","updatedInput":input});
    if verdict == Verdict::Session {
        if let Some(rule) = session_rule(tool, input) {
            response["updatedPermissions"] = json!([{
                "type":"addRules","destination":"session","behavior":"allow","rules":[rule]
            }]);
        }
    }
    response
}

/// The rule a session-wide allow adds: the site for WebFetch, the exact
/// command for shells, otherwise the tool. Calls that a rule cannot describe
/// exactly, Python and file edits are allowed once.
fn session_rule(tool: &str, input: &Value) -> Option<Value> {
    match tool {
        "WebFetch" => {
            let url = input["url"].as_str()?;
            let rest = url.split_once("://")?.1;
            let authority = rest.split(['/', '?', '#']).next()?;
            let host = authority.rsplit('@').next()?;
            let host = host.split(':').next()?.to_ascii_lowercase();
            (!host.is_empty())
                .then(|| json!({"toolName":"WebFetch","ruleContent":format!("domain:{host}")}))
        }
        // dcl matches shell allow rules only against simple commands (no
        // pipes, redirects, substitutions or several commands), and `*` and
        // backslashes have pattern meanings, so other commands are allowed once.
        "Bash" | "PowerShell" | "Monitor" => {
            let command = input["command"].as_str()?.trim();
            let complex = command.chars().any(|c| {
                matches!(
                    c,
                    ';' | '&' | '|' | '`' | '$' | '<' | '>' | '\n' | '\r' | '(' | ')' | '*' | '\\'
                )
            });
            (!command.is_empty() && !complex)
                .then(|| json!({"toolName":tool,"ruleContent":command}))
        }
        // Allowing Python for the session would allow any code. An allow
        // rule for a file tool would also cover protected paths (`.git`,
        // shell profiles), which must keep asking; ordinary edits do not ask
        // in auto mode anyway.
        "Python" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "ApplyPatch" | "" => None,
        _ if tool.contains(['(', ')']) => None,
        _ => Some(json!({"toolName":tool})),
    }
}

async fn interrupt(stdin: &mut ChildStdin) -> Result<()> {
    let request = json!({"type":"control_request","request_id":"headless-cancel","request":{"subtype":"interrupt"}});
    write_frame(stdin, &request).await
}

fn user_frame(content: Value) -> Value {
    json!({"type":"user","message":{"role":"user","content":content}})
}

async fn write_frame(stdin: &mut ChildStdin, frame: &Value) -> Result<()> {
    stdin.write_all(format!("{frame}\n").as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

/// Whether the conversation is already saved, so the next turn resumes it
/// instead of creating it.
pub async fn saved(paths: &deepseek_code_core::runtime::RuntimePaths, id: &str) -> bool {
    let paths = paths.clone();
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        paths
            .open_stores()
            .and_then(|stores| stores.global().conversation(&id))
            .is_ok_and(|row| row.is_some())
    })
    .await
    .unwrap_or(false)
}

/// The model `dcl -p` uses without `-m`, in `provider::model` form when it
/// comes from a configured provider.
pub fn configured_default(paths: &deepseek_code_core::runtime::RuntimePaths) -> Option<String> {
    use clap::Parser;
    let cli = crate::args::Cli::try_parse_from(["dcl"]).ok()?;
    let selection = crate::config::select(&cli, paths, None, None).ok()?;
    Some(qualified(Some(&selection.provider_id), selection.model))
}

/// `provider::model`, except for the temporary provider `dcl` builds from
/// flags or environment, which `-m` cannot name.
pub fn qualified(provider: Option<&str>, model: String) -> String {
    match provider {
        Some(provider) if !provider.is_empty() && provider != "cli-runtime" => {
            format!("{provider}::{model}")
        }
        _ => model,
    }
}

/// Every enabled text model of every enabled provider: `provider::model` id and display name.
pub fn model_catalog(
    providers: &[deepseek_code_core::native_engine::provider_manager::Provider],
) -> Vec<(String, String)> {
    providers
        .iter()
        .filter(|provider| provider.enabled)
        .flat_map(|provider| {
            provider
                .models
                .iter()
                .filter(|model| model.enabled && model.supports_text)
                .map(move |model| {
                    let name = if model.name.is_empty() {
                        &model.id
                    } else {
                        &model.name
                    };
                    (
                        format!("{}::{}", provider.id, model.id),
                        format!("{name} ({})", provider.name),
                    )
                })
        })
        .collect()
}

/// Plain text of stored content: a string or the text blocks of an array.
pub fn content_text(content: &Value) -> String {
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

/// Shell results arrive as a JSON document; show their stdout/stderr like a terminal.
pub fn tool_output(output: &str) -> String {
    match shell_result(output) {
        Some((text, _)) => text,
        None => output.to_owned(),
    }
}

/// Terminal text and exit code of a shell result document.
pub fn shell_result(output: &str) -> Option<(String, Option<i64>)> {
    let value = serde_json::from_str::<Value>(output).ok()?;
    value.get("exit_code")?;
    let stdout = value["stdout"].as_str().unwrap_or("");
    let stderr = value["stderr"].as_str().unwrap_or("");
    Some((format!("{stdout}{stderr}"), value["exit_code"].as_i64()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_results_show_terminal_output() {
        let shell = r#"{"exit_code":2,"stdout":"hi\n","stderr":"oops\n"}"#;
        assert_eq!(tool_output(shell), "hi\noops\n");
        assert_eq!(
            shell_result(shell),
            Some(("hi\noops\n".to_owned(), Some(2)))
        );
        assert_eq!(tool_output("plain"), "plain");
        assert_eq!(shell_result(r#"{"other":1}"#), None);
    }

    #[test]
    fn temporary_providers_are_not_named_in_model_ids() {
        assert_eq!(qualified(Some("ds"), "flash".into()), "ds::flash");
        assert_eq!(
            qualified(Some("cli-runtime"), "deepseek-flash".into()),
            "deepseek-flash"
        );
        assert_eq!(qualified(None, "sonnet".into()), "sonnet");
    }

    #[test]
    fn stored_content_text_joins_text_blocks() {
        assert_eq!(content_text(&json!("plain")), "plain");
        assert_eq!(
            content_text(
                &json!([{"type":"text","text":"a"},{"type":"image_url"},{"type":"text","text":"b"}])
            ),
            "a\n\nb"
        );
        assert_eq!(content_text(&json!(null)), "");
    }

    #[test]
    fn session_allows_add_a_session_rule_for_the_same_kind_of_call() {
        let request = |tool: &str, input: Value| json!({"tool_name":tool,"input":input});
        let rules = |response: Value| response["updatedPermissions"][0]["rules"][0].clone();
        let fetch = request(
            "WebFetch",
            json!({"url":"https://user@Docs.Example.com:8443/a?b#c","prompt":"p"}),
        );
        let session = permission_response(&fetch, Verdict::Session);
        assert_eq!(session["behavior"], "allow");
        assert_eq!(session["updatedInput"], fetch["input"]);
        assert_eq!(session["updatedPermissions"][0]["destination"], "session");
        assert_eq!(
            rules(session),
            json!({"toolName":"WebFetch","ruleContent":"domain:docs.example.com"})
        );
        // A one-time allow adds nothing; a denial denies.
        assert!(permission_response(&fetch, Verdict::Once)
            .get("updatedPermissions")
            .is_none());
        assert_eq!(
            permission_response(&fetch, Verdict::Deny)["behavior"],
            "deny"
        );

        let bash = request("Bash", json!({"command":"cargo test -p x"}));
        assert_eq!(
            rules(permission_response(&bash, Verdict::Session)),
            json!({"toolName":"Bash","ruleContent":"cargo test -p x"})
        );
        // Commands a rule would not match or would widen, and Python, are
        // allowed once only.
        for input in [
            request("Bash", json!({"command":"rm -rf build/*"})),
            request("Bash", json!({"command":"echo a\\b"})),
            request("Bash", json!({"command":"echo ran >> log.txt"})),
            request("Bash", json!({"command":"ls | wc -l"})),
            request("Python", json!({"code":"print(1)"})),
        ] {
            let response = permission_response(&input, Verdict::Session);
            assert_eq!(response["behavior"], "allow");
            assert!(response.get("updatedPermissions").is_none(), "{response}");
        }
        let write = request("Write", json!({"file_path":"a.txt","content":"x"}));
        assert!(permission_response(&write, Verdict::Session)
            .get("updatedPermissions")
            .is_none());
        let mcp = request("mcp__db__query", json!({"sql":"select 1"}));
        assert_eq!(
            rules(permission_response(&mcp, Verdict::Session)),
            json!({"toolName":"mcp__db__query"})
        );

        // Local fetches carry an explicit scope and nothing else.
        let local = request("WebFetchHttp", json!({"url":"http://127.0.0.1/"}));
        assert_eq!(
            permission_response(&local, Verdict::Once),
            json!({"behavior":"allow","httpScope":"http_once"})
        );
        assert_eq!(
            permission_response(&local, Verdict::Session),
            json!({"behavior":"allow","httpScope":"http_session"})
        );
    }
}
