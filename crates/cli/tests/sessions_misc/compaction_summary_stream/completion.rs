//! Compare a committed notice with requests and frames observed outside dcl.
use super::*;
use axum::{
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use deepseek_code_core::{
    db::session_store::settings::{Preferences, PREFERENCES},
    native_engine::request_context::ContextUsage,
};

const SCHEMA: &str = r#"{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false}"#;
const SUMMARY_TEXT: &str = "Resume the implementation using the saved findings.";
const FOLLOW: &str = "Continue from the boundary.";
const OVERFLOW: &str = "Retry this specific input after compaction.";

type Requests = Arc<Mutex<Vec<(String, Value)>>>;

fn prompt_schema(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| {
            matches!(row["role"].as_str(), Some("system" | "developer"))
                && row["content"].to_string().contains("<json_schema>")
        })
}

async fn reply(
    State(requests): State<Requests>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let kind = headers["x-dcl-request-kind"].to_str().unwrap();
    let mut requests = requests.lock().unwrap();
    let reject = kind == "turn"
        && body.to_string().contains(OVERFLOW)
        && !requests
            .iter()
            .any(|(_, prior)| prior.to_string().contains(OVERFLOW));
    requests.push((kind.to_string(), body.clone()));
    if reject {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":{
                "message":"This model's maximum context length is 32000 tokens",
                "code":"context_length_exceeded"
            }})),
        )
            .into_response();
    }
    if uri.path().ends_with("/responses/compact") {
        return Json(json!({"object":"response.compaction","output":[{
            "type":"compaction","id":"cmp","encrypted_content":"opaque"
        }],"usage":{"input_tokens":31000,"output_tokens":24000}}))
        .into_response();
    }
    let answer = if prompt_schema(&body) || body["response_format"]["type"] == "json_schema" {
        r#"{"ok":true}"#
    } else if kind == "compaction" {
        SUMMARY_TEXT
    } else {
        "Finished."
    };
    let events = if uri.path().ends_with("/responses") {
        let delta = json!({"type":"response.output_text.delta","delta":answer});
        let done = json!({"type":"response.completed","response":{"id":"r","status":"completed","output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":answer}]}
        ],"usage":{"input_tokens":2000,"output_tokens":5}}});
        format!("data: {delta}\n\ndata: {done}\n\n")
    } else {
        frame(json!({"content":answer}), Value::Null)
            + &frame(json!({}), json!("stop"))
            + "data: [DONE]\n\n"
    };
    ([("content-type", "text/event-stream")], events).into_response()
}

struct Gateway {
    root: tempfile::TempDir,
    paths: RuntimePaths,
    store: SessionStore,
    id: String,
    requests: Requests,
    server: tokio::task::JoinHandle<()>,
}

impl Gateway {
    async fn open(api: &str, base_path: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}{base_path}", listener.local_addr().unwrap());
        let requests = Requests::default();
        let app = Router::new()
            .fallback(post(reply))
            .with_state(requests.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let model = if api == "openai-responses" {
            "gpt-known"
        } else {
            "chat"
        };
        let provider = json!([{"id":"local","name":"Local","builtin_id":"openai","api_format":"openai",
        "enabled":true,"base_url":url,"api_key":"fixture","models":[
            {"id":model,"name":model,"api":api,"enabled":true,"context_window":128000,"max_tokens":2048,"supports_web_search":false}
        ]}]);
        deepseek_code_core::data_layout::write_config_file(
            paths.data_dir.join("config/providers.json"),
            provider.to_string(),
        )
        .unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(root.path(), model, "local").unwrap();
        Self {
            root,
            paths,
            store,
            id,
            requests,
            server,
        }
    }

    async fn print(&self, prompt: &str, schema: bool) {
        let mut cli = resumed_command(&self.paths, self.root.path(), &self.id);
        if schema {
            cli.args(["--json-schema", SCHEMA]);
        }
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            cli.args(["--print", prompt]).stdin(Stdio::null()).output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn boundary(&self) -> deepseek_code_core::services::compaction::CompactionResult {
        let shard = self.store.db.open_session(&self.id).unwrap();
        let rows = shard.repository().messages().unwrap();
        let saved: Vec<_> = rows.iter().filter(|row| row.is_compact_boundary).collect();
        assert_eq!(saved.len(), 1);
        shard
            .read(|r| r.compaction_notice(&saved[0].id))
            .unwrap()
            .unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn schema_turn_compacts_as_free_text_and_retains_the_headless_chat_window() {
    for (path, embedded) in [("/v1", false), ("/deepseek.com/v1", true)] {
        let gateway = Gateway::open("openai-completions", path).await;
        gateway.print("Report status.", true).await;
        gateway.print("/compact", false).await;
        let report = gateway.boundary();
        gateway.print(FOLLOW, true).await;
        let calls = gateway.requests.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|(kind, _)| kind.as_str())
                .collect::<Vec<_>>(),
            ["turn", "compaction", "turn"]
        );
        let summary = &calls[1].1;
        assert!(!prompt_schema(summary) && summary.get("response_format").is_none());
        for request in [&calls[0].1, &calls[2].1] {
            assert_eq!(prompt_schema(request), embedded);
            assert_eq!(
                request["response_format"]["type"] == "json_schema",
                !embedded
            );
        }
        let mut next = calls[2].1.clone();
        let new_user = next["messages"].as_array_mut().unwrap().pop().unwrap();
        assert_eq!(new_user["role"], "user");
        assert!(new_user["content"].to_string().contains(FOLLOW));
        assert!(next["messages"].to_string().contains(SUMMARY_TEXT));
        let retained = ContextUsage::from_body("openai-completions", &next, None, 0)
            .estimated_input_tokens
            .unwrap();
        assert_eq!(report.context_tokens_after, Some(retained));
    }
}

#[tokio::test]
async fn headless_native_retained_window_matches_next_request_without_new_input() {
    let gateway = Gateway::open("openai-responses", "/v1").await;
    gateway.print("Seed a completed turn.", false).await;
    gateway.print("/compact", false).await;
    let report = gateway.boundary();
    gateway.print(FOLLOW, false).await;
    let calls = gateway.requests.lock().unwrap();
    assert_eq!(calls.len(), 3);
    let mut next = calls[2].1.clone();
    let input = next["input"].as_array_mut().unwrap();
    let user = input.pop().unwrap();
    assert_eq!(user["role"], "user");
    assert!(user["content"].to_string().contains(FOLLOW));
    let item = input
        .iter()
        .position(|row| row["type"] == "compaction")
        .unwrap();
    assert_eq!(input.remove(item)["encrypted_content"], "opaque");
    let extra = ContextUsage::from_body("openai-responses", &next, None, 0)
        .estimated_input_tokens
        .unwrap();
    assert_eq!(report.context_tokens_after, Some(24_000 + extra));
}

async fn sdk_auto_compaction(threshold: bool) {
    let gateway = Gateway::open("openai-completions", "/v1").await;
    let prompt = if threshold {
        gateway.print(&"threshold seed ".repeat(3400), false).await;
        gateway
            .store
            .db
            .open_session(&gateway.id)
            .unwrap()
            .write(|w| {
                w.set_setting(
                    PREFERENCES,
                    &Preferences {
                        autocompact_percent: Some(10.try_into().unwrap()),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        FOLLOW
    } else {
        gateway.print("Seed a completed turn.", false).await;
        OVERFLOW
    };
    let run = sdk_prompt(&gateway.paths, gateway.root.path(), &gateway.id, prompt).await;
    let stderr = String::from_utf8(run.stderr).unwrap();
    assert!(run.status.success(), "{stderr}");
    let frames: Vec<Value> = std::str::from_utf8(&run.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let result = frames.last().unwrap();
    assert_eq!(
        (&result["type"], &result["is_error"]),
        (&json!("result"), &json!(false))
    );
    let report = gateway.boundary();
    let resets: Vec<_> = frames
        .iter()
        .filter(|f| f["type"] == "context_reset")
        .collect();
    assert_eq!(resets.len(), 1);
    assert_eq!(resets[0]["reason"], "auto_compact");
    assert_eq!(resets[0]["session_id"], gateway.id);
    assert_eq!(resets[0]["boundary_id"], report.message_id);
    let completions: Vec<_> = frames
        .iter()
        .filter(|f| f["type"] == "compaction_notice")
        .filter_map(|f| f["message"].as_str())
        .filter(|text| text.contains("messages summarized"))
        .collect();
    assert_eq!(completions, [report.notice().join("\n")]);
    assert!(!stderr.contains("messages summarized"));
    let calls = gateway.requests.lock().unwrap();
    let kinds: Vec<_> = calls.iter().map(|(kind, _)| kind.as_str()).collect();
    if threshold {
        assert_eq!(kinds, ["turn", "compaction", "turn"]);
    } else {
        assert_eq!(kinds, ["turn", "turn", "compaction", "turn"]);
        assert!(!calls[2].1.to_string().contains(OVERFLOW));
        assert!(calls[3].1.to_string().contains(OVERFLOW));
    }
}

#[tokio::test]
async fn sdk_saved_threshold_emits_one_completion_and_reset() {
    sdk_auto_compaction(true).await;
}

#[tokio::test]
async fn sdk_rejected_turn_emits_one_completion_and_reset_before_retry() {
    sdk_auto_compaction(false).await;
}
