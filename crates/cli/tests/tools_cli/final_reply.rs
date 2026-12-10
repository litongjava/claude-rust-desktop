//! The result event reports the final reply, not the narration that came
//! before earlier tool calls. Background reports read that field, so a
//! preamble such as "I'll start by exploring" must not lead them.
use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

async fn respond(
    State(requests): State<Arc<Mutex<Vec<Value>>>>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let count = {
        let mut requests = requests.lock().unwrap();
        requests.push(body);
        requests.len()
    };
    let chunks = if count == 1 {
        vec![
            json!({"choices":[{"index":0,"delta":{"content":"I'll start by listing the files."},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"Bash","arguments":json!({"command":"ls"}).to_string()}}]},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
        ]
    } else {
        vec![
            json!({"choices":[{"index":0,"delta":{"content":"The workspace holds file.txt."},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        ]
    };
    let mut body: String = chunks
        .into_iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    body.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], body)
}

#[tokio::test]
async fn the_result_is_the_reply_after_the_last_tool_call() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let data = temp.path().join("data");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(workspace.join("file.txt"), "fixture\n").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(respond))
        .with_state(requests.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    command
        .current_dir(&workspace)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "--base-url",
            &endpoint,
            "--api-format",
            "openai",
            "--api-key-env",
            "FINAL_REPLY_FIXTURE_KEY",
            "--model",
            "fixture",
            "--print",
            "--output-format",
            "json",
            "--permission-mode",
            "bypass",
            "--no-interactive",
            "--",
            "List the files",
        ])
        .env("FINAL_REPLY_FIXTURE_KEY", "fixture-only")
        .env("NO_PROXY", "127.0.0.1");
    for (key, _) in std::env::vars() {
        if key.starts_with("DEEPSEEK_CODE") {
            command.env_remove(key);
        }
    }
    let output = tokio::time::timeout(Duration::from_secs(90), command.output())
        .await
        .expect("the CLI did not exit within 90s")
        .expect("spawning the CLI");
    server.abort();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.lock().unwrap().len(), 2);
    let result: Value = serde_json::from_str(stdout.trim()).expect("one JSON result");
    assert_eq!(result["result"], "The workspace holds file.txt.");
}
