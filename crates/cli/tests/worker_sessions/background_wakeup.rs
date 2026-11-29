//! A one-shot `-p` or SDK run keeps its process alive while managed background
//! work is still running: the completion notification wakes the next turn, so
//! neither frontend exits early nor waits with a foreground `sleep`.
use axum::{extract::State, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    /// Start a managed shell, then read its output after the notification.
    Wake,
    /// Start an unmanaged service that must not keep the process alive.
    Detach,
}

#[derive(Clone)]
struct Fixture {
    requests: Arc<Mutex<Vec<Value>>>,
    script: Script,
}

fn between(text: &str, open: &str, close: &str) -> Option<String> {
    let start = text.find(open)? + open.len();
    let end = text[start..].find(close)? + start;
    Some(text[start..end].to_owned())
}

fn chat_stream(delta: Value, finish: &str) -> axum::response::Response {
    let start = json!({"id":"fixture","model":"fixture-model","choices":[{"index":0,"delta":delta,"finish_reason":null}]});
    let end = json!({"id":"fixture","model":"fixture-model","choices":[{"index":0,"delta":{},"finish_reason":finish}],"usage":{"prompt_tokens":12,"completion_tokens":8}});
    (
        [("content-type", "text/event-stream")],
        format!("data: {start}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
    )
        .into_response()
}

async fn respond(State(fixture): State<Fixture>, Json(body): Json<Value>) -> axum::response::Response {
    fixture.requests.lock().unwrap().push(body.clone());
    if body["stream"] != true {
        return Json(json!({"id":"summary","object":"chat.completion","created":0,
            "model":"fixture-model","choices":[{"index":0,"message":{"role":"assistant","content":"unused"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":1,"completion_tokens":1}}))
        .into_response();
    }
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last = messages.last().cloned().unwrap_or_default();
    let last_role = last["role"].as_str().unwrap_or("");
    let last_content = last["content"].to_string();
    let notification = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .find(|text| text.contains("<task-notification>"));

    if fixture.script == Script::Detach {
        if last_role == "tool" {
            return chat_stream(json!({"content":"detached started"}), "stop");
        }
        let input = json!({
            "command":"echo detached",
            "description":"detached fixture",
            "detach":true,
        });
        return tool_call("call-detach", "Bash", input);
    }

    if last_role == "tool" && last_content.contains("NOTIFY_READY") {
        return chat_stream(json!({"content":"read NOTIFY_READY"}), "stop");
    }
    if last_role == "tool" {
        // Let the managed shell finish first: the wake-up path (or its
        // suppression under --max-turns) then sees a ready completion.
        tokio::time::sleep(Duration::from_millis(700)).await;
        return chat_stream(json!({"content":"background started"}), "stop");
    }
    if let Some(notification) = notification {
        let output = between(notification, "<output-file>", "</output-file>")
            .expect("the completion notification names its output file");
        return tool_call("call-read", "Read", json!({"file_path":output}));
    }
    let shell = if cfg!(windows) { "bash" } else { "sh" };
    tool_call(
        "call-bash",
        "Bash",
        json!({
            "command":"sleep 0.4; echo NOTIFY_READY",
            "description":"wake fixture",
            "run_in_background":true,
            "shell":shell,
        }),
    )
}

fn tool_call(id: &str, name: &str, input: Value) -> axum::response::Response {
    chat_stream(
        json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":input.to_string()}}]}),
        "tool_calls",
    )
}

async fn server(script: Script) -> (String, Fixture, tokio::task::JoinHandle<()>) {
    let fixture = Fixture {
        requests: Arc::new(Mutex::new(vec![])),
        script,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(respond))
        .with_state(fixture.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, fixture, task)
}

fn command(data: &Path, project: &Path, url: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dcl"));
    command.args([
        "--data-dir",
        data.to_str().unwrap(),
        "--path",
        project.to_str().unwrap(),
        "--model",
        "fixture-model",
        "--api-format",
        "openai",
        "--base-url",
        url,
        "--api-key-env",
        "CLAUDE_FIXTURE_KEY",
        "--permission-mode",
        "bypass",
        "--allow-dangerously-skip-permissions",
    ]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("CLAUDE_FIXTURE_KEY", "fixture-only");
    for key in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "DEEPSEEK_API_KEY",
        "API_BASE_URL",
        "OPENAI_BASE_URL",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_MODEL",
        "RUST_LOG",
    ] {
        command.env_remove(key);
    }
    // A parent shell may carry host-private settings; the fixture owns its data.
    for key in std::env::vars().map(|(key, _)| key) {
        if key.starts_with("DEEPSEEK_CODE_") {
            command.env_remove(key);
        }
    }
    command
}

fn results(stdout: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|frame| frame["type"] == "result")
        .collect()
}

fn write_settings(data: &Path) {
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/settings.json"),
        r#"{"disableAllHooks":true}"#,
    )
    .unwrap();
}

#[tokio::test]
async fn print_mode_waits_for_a_managed_shell_and_reads_its_output_after_waking() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    std::fs::create_dir_all(data.join("config")).unwrap();
    let (url, fixture, task) = server(Script::Wake).await;
    write_settings(&data);
    let mut cli = command(&data, temp.path(), &url);
    cli.args([
        "--print",
        "--output-format",
        "stream-json",
        "start the background job",
    ]);
    let output = tokio::time::timeout(Duration::from_secs(30), cli.output())
        .await
        .expect("print mode did not exit")
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let results = results(&output.stdout);
    assert_eq!(results.len(), 2, "{}", String::from_utf8_lossy(&output.stdout));
    assert_eq!(results[0]["result"], "background started");
    assert_eq!(results[1]["result"], "read NOTIFY_READY");

    let requests = fixture.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 4, "{requests:?}");
    let notification = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .find(|text| text.contains("<task-notification>"))
        .expect("the wake request carries the notification");
    assert!(notification.contains("<output-file>"), "{notification}");
    // The notification names the task and its log; it never carries the log.
    assert!(!notification.contains("NOTIFY_READY"), "{notification}");
    task.abort();
}

#[tokio::test]
async fn print_json_defers_the_document_until_the_wakeup_turn_finishes() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    std::fs::create_dir_all(data.join("config")).unwrap();
    let (url, fixture, task) = server(Script::Wake).await;
    write_settings(&data);
    let mut cli = command(&data, temp.path(), &url);
    cli.args([
        "--print",
        "--output-format",
        "json",
        "start the background job",
    ]);
    let output = tokio::time::timeout(Duration::from_secs(30), cli.output())
        .await
        .expect("json print mode did not exit")
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Unlike stream-json, json output is one document: the first turn's result
    // must be withheld until no notification can start another turn.
    let document: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout must be one JSON document: {error}\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(document["type"], "result");
    assert_eq!(document["result"], "read NOTIFY_READY");
    assert_eq!(fixture.requests.lock().unwrap().len(), 4);
    task.abort();
}

#[tokio::test]
async fn max_turns_stops_without_spending_a_notification_request() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    std::fs::create_dir_all(data.join("config")).unwrap();
    let (url, fixture, task) = server(Script::Wake).await;
    write_settings(&data);
    let mut cli = command(&data, temp.path(), &url);
    cli.args([
        "--print",
        "--output-format",
        "stream-json",
        "--max-turns",
        "2",
        "start the background job",
    ]);
    let output = tokio::time::timeout(Duration::from_secs(20), cli.output())
        .await
        .expect("print mode did not exit")
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The first turn spent both requests; the finished shell must not start a
    // third request as a notification wake-up.
    let results = results(&output.stdout);
    assert_eq!(
        results.len(),
        1,
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(results[0]["result"], "background started");
    assert_eq!(fixture.requests.lock().unwrap().len(), 2);
    task.abort();
}

#[tokio::test]
async fn sdk_keeps_the_stream_open_across_stdin_eof_and_wakes_for_the_notification() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    std::fs::create_dir_all(data.join("config")).unwrap();
    let (url, fixture, task) = server(Script::Wake).await;
    write_settings(&data);
    let mut cli = command(&data, temp.path(), &url);
    cli.args([
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--print",
    ])
    .stdin(Stdio::piped());
    let mut child = cli.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let frame = json!({"type":"user","message":{"role":"user","content":"start the background job"}});
    stdin.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();

    let first = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let line = stdout.next_line().await.unwrap().expect("SDK ended early");
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["type"] == "result" {
                return frame;
            }
        }
    })
    .await
    .expect("the first SDK result did not arrive");
    assert_eq!(first["result"], "background started");
    // steer_run.py closes stdin at the first result; managed work must keep the
    // stream alive and its completion must produce a second result.
    drop(stdin);

    let rest = tokio::time::timeout(Duration::from_secs(20), async {
        let mut results = Vec::new();
        while let Some(line) = stdout.next_line().await.unwrap() {
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["type"] == "result" {
                results.push(frame);
            }
        }
        results
    })
    .await
    .expect("the SDK did not exit after the notification turn");
    assert_eq!(rest.len(), 1, "{rest:?}");
    assert_eq!(rest[0]["result"], "read NOTIFY_READY");
    let status = child.wait().await.unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(fixture.requests.lock().unwrap().len(), 4);
    task.abort();
}

#[tokio::test]
async fn an_unmanaged_detached_service_does_not_hold_print_mode_open() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    std::fs::create_dir_all(data.join("config")).unwrap();
    let (url, fixture, task) = server(Script::Detach).await;
    write_settings(&data);
    let mut cli = command(&data, temp.path(), &url);
    cli.args([
        "--print",
        "--output-format",
        "stream-json",
        "start a detached service",
    ]);
    let output = tokio::time::timeout(Duration::from_secs(20), cli.output())
        .await
        .expect("a detached service must not keep print mode alive")
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let results = results(&output.stdout);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["result"], "detached started");
    // Detached services are not tasks or owned jobs, so they never queue a
    // completion notification or start another turn.
    assert_eq!(fixture.requests.lock().unwrap().len(), 2);
    task.abort();
}
