use super::*;
use crate::agent_port::*;
use crate::hub::ImHub;
use axum::{
    http::{HeaderMap, Uri},
    routing::post,
    Json, Router,
};
use futures::stream::{self, BoxStream};
use std::path::Path;

const PROMPT: &str = "请描述这张图";
const FIRST: &str = "**图注**：\"海岸线\"。\n";
const LAST: &str = "- 第二段包含🌊和`代码`。";

struct ReplyAgent;

#[async_trait]
impl AgentPort for ReplyAgent {
    async fn create_session(&self, _: Option<&str>, _: Option<&Path>) -> ImResult<SessionSummary> {
        Ok(SessionSummary {
            session_id: "test-session".into(),
            title: "Lark".into(),
            workspace_path: None,
            updated_at: Utc::now(),
            archived: false,
        })
    }
    async fn prompt(
        &self,
        session: &str,
        input: PromptInput,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        assert_eq!(session, "test-session");
        if input.text == "fail" {
            return Ok(Box::pin(stream::iter([AgentTurnEvent::TurnFailed {
                error: "test".into(),
            }])));
        }
        assert_eq!(input.text, PROMPT);
        Ok(Box::pin(stream::iter([
            AgentTurnEvent::TextDelta(FIRST.into()),
            AgentTurnEvent::TextDelta(LAST.into()),
            AgentTurnEvent::TurnCompleted {
                full_text: String::new(),
                stop_reason: None,
            },
        ])))
    }
    async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> {
        Ok(vec![])
    }
    async fn session_exists(&self, id: &str) -> ImResult<bool> {
        Ok(id == "test-session")
    }
    async fn list_sessions(&self, _: Option<&Path>) -> ImResult<Vec<SessionSummary>> {
        unreachable!()
    }
    async fn list_models(&self, _: Option<&str>) -> ImResult<ModelCatalog> {
        unreachable!()
    }
    async fn select_model(&self, _: &str, _: ModelSelection) -> ImResult<ModelSelection> {
        unreachable!()
    }
    async fn cancel(&self, _: &str) -> ImResult<()> {
        unreachable!()
    }
    async fn compact(&self, _: &str) -> ImResult<String> {
        unreachable!()
    }
    async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> {
        unreachable!()
    }
    async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> {
        unreachable!()
    }
}

#[tokio::test]
async fn lark_private_chat_receives_markdown_replies() {
    check_replies("lark").await;
}

#[tokio::test]
async fn feishu_private_chat_receives_markdown_replies() {
    check_replies("feishu").await;
}

async fn check_replies(id: &'static str) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let app = Router::new()
        .route("/auth/v3/tenant_access_token/internal", post(|Json(body): Json<Value>| async move {
            Json(json!({"code":0, "tenant_access_token":format!("test-token-{}", body["app_id"].as_str().unwrap())}))
        }))
        .route("/im/v1/messages", post(move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(uri.query(), Some("receive_id_type=chat_id"));
            assert_eq!(headers["authorization"], "Bearer test-token-cli_target");
            assert_eq!(body["receive_id"], "oc_original");
            let content: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
            tx.send((body["msg_type"].clone(), content)).unwrap();
            Json(json!({"code":0, "data":{"message_id":"om_sent"}}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    let channel = Arc::new(
        FeishuChannel::new(id, id, &base, state.clone())
            .unwrap()
            .with_long_connection(),
    );
    for id in ["cli_other", "cli_target"] {
        channel
            .login(
                FeishuAccount {
                    app_id: id.into(),
                    app_secret: "test-secret".into(),
                    verification_token: None,
                },
                None,
            )
            .await
            .unwrap();
    }
    let hub = ImHub::new(
        Arc::new(ReplyAgent),
        state.clone(),
        dir.path().join("media"),
    );
    hub.register_channel(channel.clone()).await;
    let expected = format!("{FIRST}{LAST}");
    for limit in [100, 8] {
        state
            .update(|s| s.settings.max_reply_chars = limit)
            .await
            .unwrap();
        let event = json!({"event": {"sender":{"sender_id":{"open_id":"ou_sender"}}, "message":{
            "chat_id":"oc_original", "message_id":format!("om_{limit}"), "chat_type":"p2p",
            "message_type":"text", "content":json!({"text":PROMPT}).to_string()
        }}});
        let inbound = channel.parse_webhook_event("cli_target", &event).unwrap();
        let target = inbound.target.clone();
        hub.inject_event(InboundEvent::Message(inbound))
            .await
            .unwrap();
        let mut actual = String::new();
        while actual.len() < expected.len() {
            let (kind, card) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .expect("no model reply")
                .unwrap();
            assert_eq!(kind, "interactive");
            assert_eq!(card["schema"], "2.0");
            let elements = card["body"]["elements"].as_array().unwrap();
            assert_eq!(elements.len(), 1);
            assert_eq!(elements[0]["tag"], "markdown");
            let chunk = elements[0]["content"].as_str().unwrap();
            assert!(!chunk.is_empty() && chunk.chars().count() <= limit);
            if limit == 100 {
                assert_eq!(chunk, expected);
            }
            actual.push_str(chunk);
        }
        assert_eq!(actual, expected);
        if limit == 8 {
            let file = dir.path().join("note.txt");
            std::fs::write(&file, "fixture attachment").unwrap();
            let caption = "随附说明";
            assert!(hub
                .notify(&target, caption.into(), Some(file))
                .await
                .unwrap());
            assert_eq!(
                rx.try_recv().unwrap(),
                (json!("text"), json!({"text": caption}))
            );
        }
    }
    state
        .update(|s| s.settings.max_reply_chars = 4000)
        .await
        .unwrap();
    for prompt in ["/help", "fail"] {
        let event = json!({"event": {"message": {"message_id": prompt, "chat_id": "oc_original",
            "chat_type": "p2p", "content": json!({"text": prompt}).to_string()}}});
        hub.inject_event(InboundEvent::Message(
            channel.parse_webhook_event("cli_target", &event).unwrap(),
        ))
        .await
        .unwrap();
        let (kind, content) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("no command/error reply")
            .unwrap();
        assert_eq!(kind, "text");
        assert!(content["text"]
            .as_str()
            .unwrap()
            .contains(if prompt == "fail" { "test" } else { "/help" }));
    }
    server.abort();
}

#[test]
fn long_code_is_wrapped_with_its_language_on_each_card() {
    let line = "    🌊x\n";
    let code = line.repeat(12);
    let text = format!("开头\n```rs\n{code}```\n结尾");
    let parts = markdown::split_reply(&text, 25);
    assert_eq!(parts.first().unwrap().text, "开头\n");
    assert_eq!(parts.last().unwrap().text, "结尾");
    let body: String = parts[1..parts.len() - 1]
        .iter()
        .map(|p| {
            assert!(p.markdown && p.text.chars().count() <= 25);
            p.text
                .strip_prefix("```rs\n")
                .unwrap()
                .strip_suffix("```")
                .unwrap()
        })
        .collect();
    assert_eq!(body, code);
    let tiny = markdown::split_reply(&text, 3);
    assert_eq!(
        tiny.iter().map(|p| p.text.as_str()).collect::<String>(),
        text
    );
    assert!(tiny.iter().any(|p| !p.markdown));
}

#[test]
fn short_fence_stays_on_one_card_and_unicode_respects_the_wire_limit() {
    let text = "12345678\n```js\n1\n```\n尾";
    let parts = markdown::split_reply(text, 15);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1].text, "```js\n1\n```\n尾");
    let text = "🌊\u{1}".repeat(16_000);
    let parts = markdown::split_reply(&text, 30_000);
    assert_eq!(
        parts.iter().map(|p| p.text.as_str()).collect::<String>(),
        text
    );
    assert!(parts
        .iter()
        .all(|p| p.markdown && serde_json::to_vec(&p.text).unwrap().len() < 29_000));
}
