use axum::{extract::State, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    process::Stdio,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::process::Command;

#[derive(Clone)]
struct Fixture {
    requests: Arc<AtomicUsize>,
    anthropic: bool,
    known: bool,
}
async fn respond(
    State(state): State<Fixture>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    if body["stream"] != true {
        return Json(json!({})).into_response();
    }
    let i = state.requests.fetch_add(1, Ordering::SeqCst);
    let (input, output) = match i {
        0 => (11, 2),
        1 => (17, 3),
        2 => (23, 5),
        _ => (7, 1),
    };
    let tool = i < 2;
    let mut frames = Vec::new();
    if state.anthropic {
        let mut start = json!({"id":format!("response-{i}"),"type":"message","role":"assistant","model":"fixture-model","content":[]});
        if state.known {
            start["usage"] =
                json!({"input_tokens":input,"output_tokens":0,"cache_read_input_tokens":4});
        }
        frames.push(json!({"type":"message_start","message":start}));
        if tool {
            frames.push(json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":format!("tool-{i}"),"name":"Bash","input":{}}}));
            frames.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"echo fixture\"}"}}));
        } else {
            frames.push(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}));
            frames.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done"}}));
        }
        frames.push(json!({"type":"content_block_stop","index":0}));
        let mut end = json!({"type":"message_delta","delta":{"stop_reason":if tool {"tool_use"} else {"end_turn"}}});
        if state.known {
            end["usage"] = json!({"output_tokens":output});
        }
        frames.push(end.clone());
        frames.push(end); // Cumulative reports for one HTTP request.
        if state.known {
            frames.push(json!({"type":"message_delta","delta":{},"usage":{"input_tokens":null,"output_tokens":null}}));
        }
        frames.push(json!({"type":"message_stop"}));
    } else {
        let delta = if tool {
            json!({"tool_calls":[{"index":0,"id":format!("tool-{i}"),"type":"function","function":{"name":"Bash","arguments":"{\"command\":\"echo fixture\"}"}}]})
        } else {
            json!({"content":"done"})
        };
        frames.push(json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}));
        if state.known {
            frames.push(json!({"choices":[],"usage":{"prompt_tokens":input,"completion_tokens":1,"total_tokens":input+1}}));
        }
        frames.push(json!({"choices":[{"index":0,"delta":{},"finish_reason":if tool {"tool_calls"} else {"stop"}}]}));
        if state.known {
            let usage = json!({"choices":[],"usage":{"prompt_tokens":input,"completion_tokens":output,"total_tokens":input+output,"prompt_tokens_details":{"cached_tokens":4}}});
            frames.push(usage.clone());
            frames.push(usage);
            frames.push(
                json!({"choices":[],"usage":{"prompt_tokens":null,"completion_tokens":null,
                "prompt_tokens_details":{"cached_tokens":null}}}),
            );
        }
    }
    let mut stream: String = frames
        .into_iter()
        .map(|f| format!("data: {f}\n\n"))
        .collect();
    if !state.anthropic {
        stream.push_str("data: [DONE]\n\n");
    }
    ([("content-type", "text/event-stream")], stream).into_response()
}

async fn run_turn(root: &std::path::Path, id: &str, model: &str, followup: bool) -> Value {
    let mut cmd = Command::new(
        std::env::var_os("CLAUDE_SDK_TEST_EXE").unwrap_or_else(|| env!("CARGO_BIN_EXE_dcl").into()),
    );
    cmd.args(["--print", "--output-format", "stream-json", "--data-dir"])
        .arg(root.join("data"))
        .arg("--path")
        .arg(root)
        .args([
            "--provider",
            "fixture",
            "--model",
            model,
            "--disallowed-tools",
            "Bash",
            if followup { "--resume" } else { "--session-id" },
            id,
            "fixture task",
        ])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (key, _) in std::env::vars() {
        if key.starts_with("DEEPSEEK_CODE") {
            cmd.env_remove(key);
        }
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| l.starts_with('{'))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let results: Vec<_> = events.iter().filter(|e| e["type"] == "result").collect();
    assert_eq!(results.len(), 1);
    results[0].clone()
}

#[tokio::test]
async fn distinct_requests_accumulate_once_without_compaction_and_new_turns_start_empty() {
    for (anthropic, known) in [(false, true), (true, true), (false, false)] {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let fixture = Fixture {
            requests: Arc::default(),
            anthropic,
            known,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                if anthropic {
                    "/v1/messages"
                } else {
                    "/v1/chat/completions"
                },
                post(respond),
            )
            .with_state(fixture.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"),json!([{"id":"fixture","name":"Fixture","base_url":base,"api_key":"fixture-only","api_format":if anthropic {"anthropic"} else {"openai"},"enabled":true,
            "models":[{"id":"fixture-model","name":"Fixture","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false,"supports_vision":false}]}]).to_string()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        for followup in [false, true] {
            let result = run_turn(root.path(), &id, "fixture-model", followup).await;
            let usage = &result["usage"];
            if !followup {
                let paths = deepseek_code_core::runtime::RuntimePaths::new(data.clone()).unwrap();
                let stores = paths.open_database().unwrap();
                let (session, input, output) = stores
                    .open_session(&id)
                    .unwrap()
                    .repository()
                    .usage_totals(&[])
                    .unwrap();
                assert_eq!(session["requests"], 3);
                if known {
                    let expected = json!({"input_uncached": if anthropic {51} else {39},
                        "cache_read":12, "cache_write":null, "output":10,
                        "input_including_cache":if anthropic {63} else {51},
                        "reasoning": null, "content": null});
                    for (key, value) in expected.as_object().unwrap() {
                        assert_eq!(usage.get(key), Some(value), "{key}: {result}");
                        assert_eq!(session.get(key), Some(value), "{key}: {session}");
                    }
                } else {
                    assert_eq!(usage, &json!({}));
                    assert_eq!(session.get("input_including_cache"), Some(&Value::Null));
                }
                assert_eq!(
                    input,
                    if !known {
                        0
                    } else if anthropic {
                        63
                    } else {
                        51
                    }
                );
                assert_eq!(output, if known { 10 } else { 0 });
            }
            if known {
                assert_eq!(
                    usage[if anthropic {
                        "input_tokens"
                    } else {
                        "prompt_tokens"
                    }],
                    if followup { 7 } else { 51 },
                    "{result}"
                );
                assert_eq!(
                    usage[if anthropic {
                        "output_tokens"
                    } else {
                        "completion_tokens"
                    }],
                    if followup { 1 } else { 10 },
                    "{result}"
                );
                if !anthropic {
                    assert_eq!(usage["total_tokens"], if followup { 8 } else { 61 });
                }
                assert_eq!(
                    if anthropic {
                        &usage["cache_read_input_tokens"]
                    } else {
                        &usage["prompt_tokens_details"]["cached_tokens"]
                    },
                    if followup { 4 } else { 12 }
                );
            } else {
                assert_eq!(usage, &json!({}), "unknown usage must remain unreported");
            }
            assert_eq!(result["num_turns"], if followup { 1 } else { 3 });
            assert_eq!(
                result["permission_denials"].as_array().unwrap().len(),
                if followup { 0 } else { 2 }
            );
        }
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 4);
        server.abort();
    }
}

fn event_stream(frames: &[Value]) -> axum::response::Response {
    let sse: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    ([("content-type", "text/event-stream")], sse).into_response()
}

async fn serve_usage_fixture(
    root: &std::path::Path,
    router: Router,
    format: &str,
    catalog: Option<(&str, &str)>,
) -> tokio::task::JoinHandle<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut provider = json!({"id":"fixture","name":"Fixture","enabled":true,"api_format":format,"api_key":"fixture",
        "base_url":format!("http://{}",listener.local_addr().unwrap()), "models":[{"id":"gpt-fixture","name":"fixture",
        "context_window":128000,"max_tokens":4096,"enabled":true,"supports_vision":false,"supports_web_search":false}]});
    if let Some((builtin, api)) = catalog {
        provider["builtin_id"] = json!(builtin);
        provider["models"][0]["api"] = json!(api);
    }
    deepseek_code_core::data_layout::write_config_file(
        root.join("data/config/providers.json"),
        json!([provider]).to_string(),
    )
    .unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

#[tokio::test]
async fn recovery_results_keep_the_main_catalog_format_and_all_compaction_details() {
    for (builtin, api) in [
        ("anthropic", "anthropic-messages"),
        ("openai", "openai-responses"),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let router = Router::new().fallback(post(move |uri: axum::http::Uri, State(calls): State<Arc<AtomicUsize>>| async move {
            let usage = json!({"input_tokens":100,"output_tokens":10,"input_tokens_details":{"cached_tokens":75,"cache_write_tokens":5},
                "output_tokens_details":{"reasoning_tokens":7}});
            if uri.path().ends_with("/compact") {
                return Json(json!({"object":"response.compaction","output":[{"type":"compaction","encrypted_content":"opaque"}],"usage":usage})).into_response();
            }
            if calls.fetch_add(1,Ordering::SeqCst) == 1 {
                return (axum::http::StatusCode::BAD_REQUEST,Json(json!({"error":{"type":"invalid_request_error","code":"context_length_exceeded","message":"prompt is too long"}}))).into_response();
            }
            if builtin == "anthropic" {
                event_stream(&[
                    json!({"type":"message_start","message":{"id":"r","model":"gpt-fixture","usage":{"input_tokens":20,"output_tokens":0,"cache_read_input_tokens":75,"cache_creation_input_tokens":5,"server_tool_use":{"web_search_requests":2}}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"ok"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":null,"output_tokens":10}}),
                    json!({"type":"message_stop"})])
            } else {
                event_stream(&[json!({"type":"response.output_text.delta","delta":"ok"}),json!({"type":"response.completed","response":{"id":"r","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],"usage":usage}})])
            }
        })).with_state(calls);
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let server = serve_usage_fixture(root.path(), router, "openai", Some((builtin, api))).await;
        let seed = run_turn(root.path(), &id, "gpt-fixture", false).await;
        assert_eq!(seed["usage"]["input_uncached"], 20);
        let result = run_turn(root.path(), &id, "gpt-fixture", true).await;
        let usage = &result["usage"];
        assert_eq!(usage["prompt_tokens"], 200, "{api}: {result}");
        assert_eq!(usage["completion_tokens"], 20);
        assert_eq!(usage["prompt_tokens_details"]["cache_write_tokens"], 10);
        if builtin == "openai" {
            assert_eq!(usage["completion_tokens_details"]["reasoning_tokens"], 14);
            assert_eq!(usage["output_tokens_details"]["reasoning_tokens"], 14);
            assert_eq!(usage["input_tokens_details"]["cache_write_tokens"], 10);
            let shard = rusqlite::Connection::open(
                root.path()
                    .join("data/data/sessions")
                    .join(&id)
                    .join("session.db"),
            )
            .unwrap();
            let detail: (i64,i64) = shard.query_row("SELECT reasoning_tokens,content_tokens FROM deepseek_code_model_requests JOIN deepseek_code_request_metadata ON request_id=id WHERE json_extract(value,'$.kind')='compaction'",[],|r| Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(detail, (7, 3));
        } else {
            assert!(usage.get("input_tokens").is_none(), "{usage}");
            assert!(usage.get("server_tool_use").is_none(), "{usage}");
        }
        server.abort();
    }
}

#[tokio::test]
async fn provider_fields_survive_ordinary_and_recovered_sdk_results() {
    for format in ["openai", "anthropic"] {
        let calls = Arc::new(AtomicUsize::new(0));
        let router = Router::new().fallback(post(move |State(calls): State<Arc<AtomicUsize>>, Json(body): Json<Value>| async move {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            if call == 1 {
                return (axum::http::StatusCode::BAD_REQUEST, Json(json!({"error":{
                    "type":"invalid_request_error","code":"context_length_exceeded","message":"prompt is too long"}}))).into_response();
            }
            let mut raw = if format == "anthropic" {
                json!({"input_tokens":20,"output_tokens":10,"server_tool_use":{"web_search_requests":2}})
            } else {
                json!({"prompt_tokens":100,"completion_tokens":10,"cached_tokens":75,
                    "prompt_tokens_details":{"cached_tokens":75,"fixture_count":5}})
            };
            raw["details"] = json!({"cached_tokens":4,"label":format!("call-{call}")});
            if format == "anthropic" {
                let message = json!({"id":"r","type":"message","role":"assistant","model":"gpt-fixture",
                    "content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":raw});
                if body["stream"] != true { return Json(message).into_response(); }
                event_stream(&[
                    json!({"type":"message_start","message":message}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":10}}),
                    json!({"type":"message_stop"})])
            } else if body["stream"] == true {
                event_stream(&[json!({"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],"usage":raw})])
            } else {
                Json(json!({"id":"r","object":"chat.completion","created":0,"model":"gpt-fixture",
                    "choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":raw})).into_response()
            }
        })).with_state(calls.clone());
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let server = serve_usage_fixture(root.path(), router, format, None).await;
        for (followup, count, last) in [(false, 1, 0), (true, 2, 3)] {
            let result = run_turn(root.path(), &id, "gpt-fixture", followup).await;
            let usage = &result["usage"];
            assert_eq!(
                usage["details"]["cached_tokens"],
                4 * count,
                "{format}: {result}"
            );
            assert_eq!(usage["details"]["label"], format!("call-{last}"));
            if format == "anthropic" {
                assert_eq!(usage["server_tool_use"]["web_search_requests"], 2 * count);
            } else {
                assert_eq!(usage["cached_tokens"], 75 * count);
                assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 75 * count);
                assert_eq!(usage["prompt_tokens_details"]["fixture_count"], 5 * count);
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        server.abort();
    }
}

#[tokio::test]
async fn distinct_requests_with_cache_only_input_agree_in_result_local_usage_and_projection() {
    let router = Router::new().fallback(post(|State(calls):State<Arc<AtomicUsize>>| async move {
        let frame = if calls.fetch_add(1,Ordering::SeqCst) == 0 {
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"tool-1","type":"function","function":{"name":"Bash","arguments":"{\"command\":\"echo fixture\"}"}}]},"finish_reason":"tool_calls"}],
                "usage":{"prompt_tokens_details":{"cached_tokens":75},"completion_tokens":3}})
        } else {
            json!({"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":25,"completion_tokens":10,"prompt_tokens_details":{"cache_write_tokens":5}}})
        };
        event_stream(&[frame])
    })).with_state(Arc::new(AtomicUsize::new(0)));
    let root = tempfile::tempdir().unwrap();
    let server = serve_usage_fixture(root.path(), router, "openai", None).await;
    let id = uuid::Uuid::new_v4().to_string();
    let result = run_turn(root.path(), &id, "gpt-fixture", false).await;
    let paths = deepseek_code_core::runtime::RuntimePaths::new(root.path().join("data")).unwrap();
    let session = paths.open_database().unwrap().open_session(&id).unwrap();
    let local = session.repository().usage_totals(&[]).unwrap().0;
    let global = rusqlite::Connection::open(paths.data_dir.join("global.db")).unwrap();
    let summary: (i64, i64, i64) = global
        .query_row(
            "SELECT input_tokens,output_tokens,total_tokens FROM deepseek_code_conversations WHERE id=?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(summary, (100, 13, 113));
    assert_eq!(result["usage"]["prompt_tokens"], 100);
    assert_eq!(local["input_including_cache"], 100);
    assert_eq!(local["total"], 113);
    server.abort();
}
