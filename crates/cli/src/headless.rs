//! Headless turns and saved-session reads shared by the stdio protocol
//! servers (`dcl acp`, `dcl app-server`).
//!
//! Every turn runs one `dcl -p` child in SDK stream-json mode, so the real
//! engine, tools, permissions and persisted session are shared with `dcl`
//! and Desktop. The child's frames become [`TurnEvent`]s; the caller answers
//! tool approvals and may steer or cancel the turn through [`Control`].
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
};

/// How long an interrupted turn may take to record its cancellation.
const INTERRUPT_GRACE: Duration = Duration::from_secs(10);

pub struct TurnRequest {
    pub data_dir: PathBuf,
    pub cwd: PathBuf,
    pub session_id: String,
    /// Resume the saved conversation instead of creating it.
    pub resume: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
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
    /// A tool waits for approval; send `true` to allow it. The reply closes
    /// when the turn ends without an answer.
    Permission {
        id: String,
        name: String,
        input: Value,
        reply: oneshot::Sender<bool>,
    },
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

/// Runs one turn to its end. Events stop when this returns; a closed
/// control channel does not cancel the turn.
pub async fn run(
    request: TurnRequest,
    events: mpsc::UnboundedSender<TurnEvent>,
    mut control: mpsc::UnboundedReceiver<Control>,
) -> Result<Stop> {
    let exe = std::env::current_exe().context("locate dcl executable")?;
    let mut command = Command::new(exe);
    command
        .arg("--data-dir")
        .arg(&request.data_dir)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ])
        .args(["--permission-prompt-tool", "stdio", "-C"])
        .arg(&request.cwd);
    if let Some(mode) = &request.permission_mode {
        command.args(["--permission-mode", mode]);
    }
    if let Some(model) = &request.model {
        command.args(["-m", model]);
    }
    if let Some(effort) = &request.effort {
        command.args(["--effort", effort]);
    }
    command.args([
        if request.resume {
            "--resume"
        } else {
            "--session-id"
        },
        &request.session_id,
    ]);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let mut child = command.spawn().context("spawn dcl turn")?;
    let mut stdin = child.stdin.take().context("child stdin")?;
    let mut lines = BufReader::new(child.stdout.take().context("child stdout")?).lines();
    write_frame(&mut stdin, &user_frame(request.content)).await?;

    // Approvals are answered while the turn keeps streaming and stays cancellable.
    let (answers_tx, mut answers) = mpsc::unbounded_channel::<(Value, Value, bool)>();
    let mut control_open = true;
    let mut stop = Stop::EndTurn;
    loop {
        tokio::select! {
            command = control.recv(), if control_open => match command {
                Some(Control::Cancel) => {
                    interrupt(&mut child, stdin, &mut lines).await;
                    return Ok(Stop::Cancelled);
                }
                Some(Control::Steer(content)) => write_frame(&mut stdin, &user_frame(content)).await?,
                None => control_open = false,
            },
            Some((request_id, input, allowed)) = answers.recv() => {
                let behavior = if allowed {
                    json!({"behavior":"allow","updatedInput":input})
                } else {
                    json!({"behavior":"deny","message":"The user rejected this tool call."})
                };
                write_frame(&mut stdin, &json!({"type":"control_response","response":{
                    "subtype":"success","request_id":request_id,"response":behavior}})).await?;
            }
            line = lines.next_line() => {
                let Some(line) = line? else {
                    anyhow::bail!("dcl exited before finishing the turn");
                };
                let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue };
                match frame["type"].as_str().unwrap_or("") {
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
                        let input = request["input"].clone();
                        tokio::spawn(async move {
                            tokio::select! {
                                // A dropped reply counts as a rejection.
                                verdict = verdict => {
                                    let _ = answers.send((request_id, input, verdict.unwrap_or(false)));
                                }
                                // The turn ended first; dropping `verdict` tells the caller.
                                _ = answers.closed() => {}
                            }
                        });
                    }
                    "result" => {
                        if frame["is_error"].as_bool().unwrap_or(false) {
                            let message = frame["error"].as_str().unwrap_or("The turn failed");
                            anyhow::bail!("{message}");
                        }
                        if frame["stop_reason"] == "max_tokens" {
                            stop = Stop::MaxTokens;
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    // Nothing reads further output, so a child that keeps writing must not
    // block on a full pipe while it is awaited.
    drop(lines);
    drop(stdin);
    let _ = child.wait().await;
    Ok(stop)
}

fn user_frame(content: Value) -> Value {
    json!({"type":"user","message":{"role":"user","content":content}})
}

async fn write_frame(stdin: &mut ChildStdin, frame: &Value) -> Result<()> {
    stdin.write_all(format!("{frame}\n").as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

/// Asks the turn to stop so it records the cancellation, then waits for its
/// result; a turn that does not finish in time is killed.
async fn interrupt(
    child: &mut Child,
    mut stdin: ChildStdin,
    lines: &mut Lines<BufReader<ChildStdout>>,
) {
    let request = json!({"type":"control_request","request_id":"headless-cancel","request":{"subtype":"interrupt"}});
    let finished = write_frame(&mut stdin, &request).await.is_ok()
        && tokio::time::timeout(INTERRUPT_GRACE, async {
            while let Ok(Some(line)) = lines.next_line().await {
                if serde_json::from_str::<Value>(&line).is_ok_and(|frame| frame["type"] == "result")
                {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
    if finished {
        // Closing stdin lets the finished process exit by itself. Dropping
        // is what closes the pipe; `shutdown` on a child's stdin does not.
        drop(stdin);
        if tokio::time::timeout(INTERRUPT_GRACE, child.wait())
            .await
            .is_ok()
        {
            return;
        }
    }
    let _ = child.kill().await;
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
}
