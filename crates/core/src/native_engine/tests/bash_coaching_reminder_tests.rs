// Host notices reach the model as their own reminder after the tool results,
// never inside a tool result, on both wire protocols: Bash coaching and the
// skill reminder that comes with loading `cua_js`.

use super::*;
use crate::permissions::PermissionMode;
use axum::{response::IntoResponse, routing::post, Json, Router};

/// Commands the scripted model runs, one per turn: a redundant `cd` first,
/// then read-only commands until the serial notice is due. The test binary
/// has no brush role, so they run in `bash`.
const COMMANDS: [&str; 3] = ["cd . && ls", "ls", "ls"];

fn stream(format: &str, index: usize) -> String {
    let call = COMMANDS.get(index).map(|command| {
        (
            format!("bash-{index}"),
            "Bash",
            json!({"command": command, "shell": "bash"}).to_string(),
        )
    });
    scripted(format, call)
}

/// One streamed model turn: a single tool call, or the final `COMPLETE` text.
fn scripted(format: &str, call: Option<(String, &str, String)>) -> String {
    let events = if format == "openai" {
        vec![match &call {
            Some((id, name, input)) => {
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":input}}]},"finish_reason":"tool_calls"}]})
            }
            None => {
                json!({"choices":[{"index":0,"delta":{"content":"COMPLETE"},"finish_reason":"stop"}]})
            }
        }]
    } else {
        let mut events = vec![
            json!({"type":"message_start","message":{"id":"m","model":"fixture","usage":{"input_tokens":1}}}),
        ];
        match &call {
            Some((id, name, input)) => events.extend([
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input}}),
                json!({"type":"content_block_stop","index":0}),
            ]),
            None => events.extend([
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"COMPLETE"}}),
                json!({"type":"content_block_stop","index":0}),
            ]),
        }
        events.extend([
            json!({"type":"message_delta","delta":{"stop_reason":if call.is_some(){"tool_use"}else{"end_turn"}},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ]);
        events
    };
    let mut stream = events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>();
    if format == "openai" {
        stream.push_str("data: [DONE]\n\n");
    }
    stream
}

/// The texts of the request's tool results and of the host messages that
/// follow them, in order.
fn tool_results_and_reminders(format: &str, body: &Value) -> (Vec<String>, Vec<String>) {
    let mut results = Vec::new();
    let mut reminders = Vec::new();
    for message in body["messages"].as_array().unwrap() {
        if format == "openai" {
            match message["role"].as_str() {
                Some("tool") => results.push(message["content"].as_str().unwrap().to_owned()),
                Some("user") => {
                    if let Some(text) = message["content"].as_str() {
                        if text.starts_with("<system-reminder>") {
                            reminders.push(text.to_owned());
                        }
                    }
                }
                _ => {}
            }
        } else if message["role"] == "user" {
            for block in message["content"].as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("tool_result") => results.push(match &block["content"] {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    }),
                    Some("text") => {
                        let text = block["text"].as_str().unwrap();
                        if text.starts_with("<system-reminder>") {
                            reminders.push(text.to_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    (results, reminders)
}

/// Runs one turn against a local mock of `format`, answering request `n` with
/// `respond(format, n)`, and returns every request body the model received.
async fn run_turn(
    format: &'static str,
    prompt: &str,
    respond: fn(&str, usize) -> String,
) -> Vec<Value> {
    let root = tempfile::tempdir().unwrap();
    let context = crate::services::session_messages::context(&root.path().join("data")).unwrap();
    let sessions = crate::runtime::SessionStore::new(context.db.clone());
    let session = sessions.create(root.path(), "fixture", "fixture").unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let received = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        if format == "openai" {
            "/v1/chat/completions"
        } else {
            "/v1/messages"
        },
        post(move |Json(body): Json<Value>| {
            let received = received.clone();
            async move {
                let mut requests = received.lock().await;
                let index = requests.len();
                requests.push(body);
                (
                    [("content-type", "text/event-stream")],
                    respond(format, index),
                )
                    .into_response()
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let provider = ResolvedProvider {
        provider: serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":endpoint,"api_key":"fixture-only","api_format":format,"models":[],"enabled":true})).unwrap(),
        model: serde_json::from_value(json!({"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false})).unwrap(),
    };
    let manager = crate::runtime::default_permissions();
    manager.set_mode(PermissionMode::BypassPermissions);
    let (tx, mut events) = mpsc::channel(128);
    let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });
    let mut executor = ToolLoopExecutor::new(
        provider,
        vec![json!({"role":"user","content":prompt})],
        None,
        512,
        tx,
        root.path().to_string_lossy().into_owned(),
        ReasoningMode::Standard,
    )
    .with_conv_id(session)
    .with_search_config_path(root.path().join("data/config.json"))
    .with_permission_manager(manager);
    let output = tokio::time::timeout(Duration::from_secs(60), executor.execute())
        .await
        .unwrap()
        .unwrap()
        .0;
    assert!(output.contains("COMPLETE"), "{format}: {output}");
    drop(executor);
    drain.await.unwrap();
    server.abort();
    let requests = requests.lock().await.clone();
    requests
}

#[tokio::test]
async fn bash_coaching_is_a_separate_reminder_on_both_protocols() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    for format in ["openai", "anthropic"] {
        let requests = run_turn(format, "List the files", stream).await;
        assert_eq!(requests.len(), COMMANDS.len() + 1, "{format}");
        let (results, reminders) = tool_results_and_reminders(format, &requests[COMMANDS.len()]);
        assert_eq!(results.len(), COMMANDS.len(), "{format}: {results:?}");
        for result in &results {
            for host_text in [
                "Metadata:",
                "duration_ms",
                "note",
                "Avoid serial",
                "ALREADY",
            ] {
                assert!(!result.contains(host_text), "{format}: {result}");
            }
        }
        // First turn: the redundant `cd`; third turn: three read-only turns in
        // a row. The second turn's lone read-only notice depends on which
        // read alternatives this executor offers, so it is not pinned here.
        let first = &tool_results_and_reminders(format, &requests[1]).1;
        assert_eq!(first.len(), 1, "{format}: {first:?}");
        assert!(
            first[0].contains("Your foreground Bash shell is ALREADY in"),
            "{format}: {first:?}"
        );
        let last = reminders.last().unwrap();
        assert!(
            last.contains("Several read-only shell commands ran one per turn."),
            "{format}: {reminders:?}"
        );
        assert!(!last.contains("ALREADY"), "{format}: {last}");
    }
}

#[tokio::test]
async fn cua_js_skill_reminder_follows_the_tool_load_result_on_both_protocols() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    fn respond(format: &str, index: usize) -> String {
        let call = (index == 0).then(|| {
            (
                "load-cua".to_owned(),
                "ToolLoad",
                json!({"names": ["cua_js"]}).to_string(),
            )
        });
        scripted(format, call)
    }
    for format in ["openai", "anthropic"] {
        let requests = run_turn(format, "Inspect the desktop", respond).await;
        assert_eq!(requests.len(), 2, "{format}");
        let (results, reminders) = tool_results_and_reminders(format, &requests[1]);
        assert_eq!(results.len(), 1, "{format}: {results:?}");
        assert!(
            results[0].contains("Loaded cua_js, cua_js_reset."),
            "{format}: {results:?}"
        );
        assert!(
            !results[0].contains("computer-use"),
            "{format}: {results:?}"
        );
        let skill = reminders
            .iter()
            .filter(|text| text.contains(r#"Skill({"skill": "computer-use"})"#))
            .count();
        assert_eq!(skill, 1, "{format}: {reminders:?}");
    }
}
