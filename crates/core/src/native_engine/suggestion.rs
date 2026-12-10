//! A single-use copy of the last wire request of one main turn. Nothing from
//! the follow-up passes through the tool loop, turn accounting or transcript.
use super::{
    followup::WireRequest, provider_manager::ResolvedProvider, request_identity::TurnIdentity,
    request_options::RequestOptions, request_trace::RequestTrace,
};
use crate::session_files::suggestion::SuggestionGuard;
use anyhow::{Context, Result};
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TTL: Duration = super::request_options::PROMPT_CACHE_TTL;
/// Hard limit for one suggestion request; request recording reports it by name.
pub(super) const SUGGESTION_TIMEOUT: Duration = Duration::from_secs(45);

/// Reads the reasoning effort that is actually on the wire, whatever the
/// protocol calls it. The configured effort can differ from it.
fn wire_effort(body: &Value) -> Option<&str> {
    [
        &body["reasoning"]["effort"],
        &body["reasoning_effort"],
        &body["output_config"]["effort"],
    ]
    .into_iter()
    .find_map(Value::as_str)
}
/// Skip background prompt suggestions when context is already large so we do
/// not burn a slow, timeout-prone side request on heavy sessions.
const MAX_SUGGESTION_INPUT_TOKENS: u64 = 64_000;
const INSTRUCTION: &str = "Write the next message this user is likely to type, using their language and style. Return only 2–12 words. Leave the reply empty if their next step is unclear. Omit evaluations, questions, assistant narration, and ideas the user hasn't raised.";

// The transport records the final JSON after protocol-specific changes. Only
// the completion of that very request can make it eligible for a follow-up.
#[derive(Clone, Default)]
pub struct SuggestionCapture(Arc<Mutex<CaptureState>>);

#[derive(Default)]
struct CaptureState {
    body: Option<WireRequest>,
    automatic_cache: bool,
    completed: Option<CompletedRequest>,
}

struct CompletedRequest {
    provider: ResolvedProvider,
    options: RequestOptions,
    finished: Instant,
    /// The text the model answered with. The captured body is the request,
    /// so without it the suggestion would not see the turn's final answer.
    reply: String,
}

impl SuggestionCapture {
    pub(super) fn record(
        &self,
        protocol: &str,
        body: &Value,
        builtin_vision: Option<bool>,
        url: &str,
        model: &str,
    ) {
        *self.0.lock().unwrap() = CaptureState {
            body: Some(WireRequest {
                api: protocol.to_owned(),
                body: body.clone(),
                builtin_vision,
            }),
            automatic_cache: automatic_cache(url, model),
            completed: None,
        };
    }

    pub(super) fn finish(
        &self,
        snapshot: &Value,
        provider: &ResolvedProvider,
        options: &RequestOptions,
    ) {
        let mut capture = self.0.lock().unwrap();
        let is_max_effort = snapshot["effort"]
            .as_str()
            .is_some_and(|effort| effort.eq_ignore_ascii_case("max"));
        let input_tokens = snapshot["inputTokens"].as_u64().unwrap_or_default();
        let high_context = input_tokens >= MAX_SUGGESTION_INPUT_TOKENS
            || snapshot["contextWindow"]
                .as_u64()
                .filter(|&w| w > 0)
                .is_some_and(|w| input_tokens.saturating_mul(100) / w >= 40);
        let cache_read = snapshot["cacheReadTokens"].as_u64().unwrap_or_default() > 0;
        if snapshot["status"] == "completed"
            && !is_max_effort
            && !high_context
            && (cache_read || capture.automatic_cache)
        {
            capture.completed = Some(CompletedRequest {
                provider: provider.clone(),
                options: options.clone().with_purpose("suggestion"),
                finished: Instant::now(),
                reply: reply_text(snapshot),
            });
        } else {
            *capture = CaptureState::default();
        }
    }

    pub async fn generate(self, guard: Arc<SuggestionGuard>) -> Result<Option<String>> {
        let capture = std::mem::take(&mut *self.0.lock().unwrap());
        let (
            Some(mut request),
            Some(CompletedRequest {
                provider,
                mut options,
                finished,
                reply,
            }),
        ) = (capture.body, capture.completed)
        else {
            return Ok(None);
        };
        if finished.elapsed() > TTL || !guard.is_current()? {
            return Ok(None);
        }
        // A max-effort side request is too slow for the time limit and burns quota.
        if wire_effort(&request.body).is_some_and(|e| e.eq_ignore_ascii_case("max")) {
            return Ok(None);
        }
        options.suggestion_guard = Some((guard.clone(), finished + TTL));
        if !reply.trim().is_empty() {
            request.append_assistant_text(&reply)?;
        }
        request.append_instruction(INSTRUCTION)?;
        let identity = TurnIdentity::new(options.session_id.clone(), None);
        let operation = async {
            let direct_anthropic = request.direct_anthropic();
            let mut stream = request.stream(&provider, options).await?;
            let mut response = String::new();
            while let Some(chunk) = stream.next().await {
                response.push_str(&chunk?);
                if response.len() > 256 * 1024 {
                    return Ok(None);
                }
            }
            response.push_str("\n\n");
            let mut trace = RequestTrace::new(json!({}));
            for payload in crate::streaming::sse_parser::consume_sse_payloads(&response).payloads {
                if payload == "[DONE]" {
                    trace.mark_completed();
                    continue;
                }
                let event = serde_json::from_str(&payload)?;
                if direct_anthropic {
                    trace.observe_anthropic(&event);
                } else {
                    trace.observe_openai(&event);
                }
            }
            let snapshot = trace.finish("completed", None);
            let blocks = snapshot["responseBlocks"]
                .as_array()
                .context("Missing response blocks")?;
            if snapshot["status"] != "completed"
                || blocks.iter().any(|b| b["type"] == "tool_call")
                || matches!(
                    snapshot["finishReason"].as_str(),
                    Some("tool_calls" | "tool_use")
                )
            {
                return Ok(None);
            }
            Ok(Some(
                blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect(),
            ))
        };
        let invalidated = async {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if finished.elapsed() > TTL || !guard.is_current()? {
                    return Ok(None);
                }
            }
        };
        tokio::select! {
            result = invalidated => result,
            result = identity.scope(tokio::time::timeout(SUGGESTION_TIMEOUT, operation)) => result
                .map_err(|_| anyhow::anyhow!("suggestion timeout {}s", SUGGESTION_TIMEOUT.as_secs()))?,
        }
    }
}

/// The text blocks of a finished response, in order.
fn reply_text(snapshot: &Value) -> String {
    snapshot["responseBlocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect()
}

// Groq documents automatic prompt caching only for these model families.
// Every other Groq model must show a cache read like any custom endpoint.
const GROQ_CACHED_MODEL_PREFIXES: &[&str] = &[
    "openai/gpt-oss-20b",
    "openai/gpt-oss-120b",
    "openai/gpt-oss-safeguard-20b",
];

// These services document automatic prefix caching. Match the final model URL,
// including catalog defaults and regional endpoints. A protocol ID, a cache
// price, or support for explicit cache markers says nothing about a proxy.
fn automatic_cache(url: &str, model: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    if host == "api.groq.com" {
        return GROQ_CACHED_MODEL_PREFIXES
            .iter()
            .any(|prefix| model.starts_with(prefix));
    }
    matches!(
        host,
        "api.deepseek.com"
            | "api.openai.com"
            | "chatgpt.com"
            | "api.x.ai"
            | "generativelanguage.googleapis.com"
            | "aiplatform.googleapis.com"
    ) || host.ends_with("-aiplatform.googleapis.com")
        || [
            ".openai.azure.com",
            ".openai.azure.us",
            ".openai.azure.cn",
            ".services.ai.azure.com",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_engine::provider_manager::Provider;

    #[test]
    fn wire_effort_reads_every_protocol_field_and_timeout_is_45s() {
        assert_eq!(SUGGESTION_TIMEOUT, Duration::from_secs(45));
        assert_eq!(wire_effort(&json!({"reasoning":{"effort":"max"}})), Some("max"));
        assert_eq!(wire_effort(&json!({"reasoning_effort":"high"})), Some("high"));
        assert_eq!(wire_effort(&json!({"output_config":{"effort":"max"}})), Some("max"));
        assert_eq!(wire_effort(&json!({"input":[]})), None);
    }

    #[test]
    fn automatic_cache_depends_on_the_service_host_and_model() {
        for host in [
            "api.deepseek.com",
            "API.OPENAI.COM",
            "chatgpt.com",
            "west.openai.azure.com",
            "svc.openai.azure.us",
            "svc.openai.azure.cn",
            "review.services.ai.azure.com",
            "api.x.ai",
            "generativelanguage.googleapis.com",
            "aiplatform.googleapis.com",
            "us-central1-aiplatform.googleapis.com",
        ] {
            assert!(
                automatic_cache(&format!("http://{host}:1234/v1"), "any-model"),
                "{host}"
            );
        }
        for model in [
            "openai/gpt-oss-120b",
            "openai/gpt-oss-20b",
            "openai/gpt-oss-safeguard-20b",
        ] {
            assert!(
                automatic_cache("https://api.groq.com/openai/v1/chat/completions", model),
                "{model}"
            );
        }
        for model in [
            "llama-3.1-8b-instant",
            "llama-3.3-70b-versatile",
            "qwen/qwen3.6-27b",
        ] {
            assert!(
                !automatic_cache("https://api.groq.com/openai/v1/chat/completions", model),
                "{model}"
            );
        }
        for (url, model) in [
            ("http://127.0.0.1/openai", "any-model"),
            ("https://api.openai.com.evil.example", "any-model"),
            ("https://api.groq.com.evil.example", "openai/gpt-oss-120b"),
            ("https://services.ai.azure.com.evil.example", "gpt-4.1"),
            ("https://api.groq.com@proxy.example", "openai/gpt-oss-120b"),
            ("https://notopenai.azure.com", "any-model"),
            ("https://api.x.ai.example", "any-model"),
            (
                "https://us-east1-aiplatform.googleapis.com.example",
                "any-model",
            ),
            ("invalid", "any-model"),
        ] {
            assert!(!automatic_cache(url, model), "{url}");
        }
    }

    #[tokio::test]
    async fn expired_main_request_and_cold_custom_provider_send_nothing() {
        let endpoint = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config: Provider = serde_json::from_value(json!({
            "id":"mock","name":"fixture","base_url":format!("http://{}",endpoint.local_addr().unwrap()),
            "api_key":"mock","api_format":"openai","enabled":true,
            "models":[{"id":"mock","name":"fixture","enabled":true,"supports_web_search":false}]
        })).unwrap();
        let provider = ResolvedProvider {
            model: config.models[0].clone(),
            provider: config,
        };
        use crate::{
            db::turn_repo::{TurnStatus, TurnTimer},
            runtime::{RuntimePaths, SessionStore},
            session_files::suggestion::SuggestionTurn,
        };
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let session = store.create(root.path(), "mock", "mock").unwrap();
        let mut turn = store.db.start_turn_timer(&session).unwrap();
        let origin = SuggestionTurn::begin(
            store.db.clone(),
            &session,
            &turn.record().turn_id,
            "mock",
            "mock",
        )
        .unwrap()
        .unwrap();
        let assistant = turn.ensure_segment().unwrap();
        turn.finish(TurnStatus::Completed).unwrap();
        let guard = Arc::new(origin.complete(&assistant).unwrap().unwrap());
        assert!(guard.is_current().unwrap());
        for (cached, expired) in [(0, false), (32, true)] {
            let capture = SuggestionCapture::default();
            capture.record(
                "openai-completions",
                &json!({"messages":[]}),
                None,
                &provider.provider.base_url,
                &provider.model.id,
            );
            capture.finish(
                &json!({"status":"completed","cacheReadTokens":cached}),
                &provider,
                &RequestOptions::for_session(Some("session")),
            );
            if expired {
                capture
                    .0
                    .lock()
                    .unwrap()
                    .completed
                    .as_mut()
                    .unwrap()
                    .finished -= TTL + Duration::from_secs(1);
            }
            assert!(capture.generate(guard.clone()).await.unwrap().is_none());
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(30), endpoint.accept())
                .await
                .is_err()
        );
    }

    async fn groq_fixture() -> (
        String,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<Mutex<Vec<Value>>>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = requests.clone();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                // Read the headers, then the whole body by its length.
                loop {
                    let Ok(n) = stream.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let Some(end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if raw.len() >= end + 4 + length {
                        if let Ok(body) = serde_json::from_slice(&raw[end + 4..end + 4 + length]) {
                            seen.lock().unwrap().push(body);
                        }
                        break;
                    }
                }
                let events = concat!(
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"run the checks\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{events}",
                    events.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (url, requests, bodies, task)
    }

    #[tokio::test]
    async fn groq_llama_cold_turn_sends_no_suggestion() {
        use crate::{
            db::turn_repo::{TurnStatus, TurnTimer},
            runtime::{RuntimePaths, SessionStore},
            session_files::suggestion::SuggestionTurn,
        };
        for (model, expected) in [
            ("llama-3.1-8b-instant", None),
            ("openai/gpt-oss-120b", Some("run the checks")),
        ] {
            let (base_url, requests, bodies, server) = groq_fixture().await;
            let config: Provider = serde_json::from_value(json!({
                "id":"groq-fixture","name":"fixture","base_url":base_url,
                "api_key":"mock","api_format":"openai","enabled":true,
                "models":[{"id":model,"name":"fixture","enabled":true,"supports_web_search":false}]
            }))
            .unwrap();
            let provider = ResolvedProvider {
                model: config.models[0].clone(),
                provider: config,
            };
            let root = tempfile::tempdir().unwrap();
            let paths = RuntimePaths::new(root.path().join("data")).unwrap();
            let store = SessionStore::new(paths.open_database().unwrap());
            let session = store.create(root.path(), model, "groq-fixture").unwrap();
            let mut turn = store.db.start_turn_timer(&session).unwrap();
            let origin = SuggestionTurn::begin(
                store.db.clone(),
                &session,
                &turn.record().turn_id,
                model,
                "groq-fixture",
            )
            .unwrap()
            .unwrap();
            let assistant = turn.ensure_segment().unwrap();
            turn.finish(TurnStatus::Completed).unwrap();
            let guard = Arc::new(origin.complete(&assistant).unwrap().unwrap());

            let capture = SuggestionCapture::default();
            capture.record(
                "openai-completions",
                &json!({"messages":[{"role":"user","content":"fix it"}]}),
                None,
                "https://api.groq.com/openai/v1/chat/completions",
                model,
            );
            capture.finish(
                &json!({"status":"completed","cacheReadTokens":0,"responseBlocks":[
                    {"type":"text","text":"Fixed. "},
                    {"type":"text","text":"Run the checks?"}
                ]}),
                &provider,
                &RequestOptions::for_session(Some("session")),
            );
            assert_eq!(
                capture.generate(guard).await.unwrap().as_deref(),
                expected,
                "{model}"
            );
            assert_eq!(
                requests.load(std::sync::atomic::Ordering::SeqCst),
                usize::from(expected.is_some()),
                "{model}"
            );
            if expected.is_some() {
                // The turn's final answer comes before the instruction, after
                // the unchanged request it answered.
                let bodies = bodies.lock().unwrap();
                let messages = bodies[0]["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 3, "{messages:?}");
                assert_eq!(messages[0], json!({"role":"user","content":"fix it"}));
                assert_eq!(
                    messages[1],
                    json!({"role":"assistant","content":"Fixed. Run the checks?"})
                );
                assert_eq!(messages[2]["role"], "user");
                assert!(messages[2].to_string().contains("likely to type"));
            }
            server.abort();
        }
    }

    #[test]
    fn append_the_reply_and_one_user_message_in_each_wire_format() {
        for (api, key) in [
            ("openai-completions", "messages"),
            ("openai-responses", "input"),
            ("anthropic-messages", "messages"),
            ("google-generative-ai", "contents"),
            ("bedrock-converse-stream", "messages"),
        ] {
            let mut original = json!({key:[{"role":"user","content":"first"}],"tools":[{"name":"z"},{"name":"a"}]});
            if api.starts_with("openai") {
                original["tool_choice"] = json!("required");
            }
            let mut request = WireRequest {
                api: api.into(),
                body: original.clone(),
                builtin_vision: None,
            };
            request.append_assistant_text("done").unwrap();
            request.append_instruction(INSTRUCTION).unwrap();
            let mut body = request.body;
            let added = body[key].as_array_mut().unwrap().pop().unwrap();
            let reply = body[key].as_array_mut().unwrap().pop().unwrap();
            let role = if api == "google-generative-ai" {
                "model"
            } else {
                "assistant"
            };
            assert_eq!(reply["role"], role, "{api}");
            assert!(reply.to_string().contains("\"done\""), "{api}");
            assert_eq!(added["role"], "user");
            assert!(added.to_string().contains(INSTRUCTION));
            assert!(!added.to_string().contains("cache_control"));
            assert_eq!(body, original);
        }
    }
}
