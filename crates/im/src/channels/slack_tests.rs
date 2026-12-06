use super::*;
use crate::channel::ActionButton;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::{routing::post, Json, Router};

fn envelope(event: Value) -> Value {
    json!({
        "type": "events_api",
        "envelope_id": "env-1",
        "payload": { "type": "event_callback", "event_id": "Ev1", "event": event },
    })
}

#[test]
fn direct_messages_and_mentions_become_messages() {
    let dm = parse_envelope(
        &envelope(
            json!({"type":"message","channel_type":"im","channel":"D1","user":"U2","ts":"1.1","text":"hello"}),
        ),
        "UBOT",
    );
    let Some(InboundEvent::Message(dm)) = dm else {
        panic!("direct message dropped")
    };
    assert_eq!(
        (dm.target.chat_id.as_str(), dm.target.thread_id.as_deref()),
        ("D1", None)
    );
    assert!(!dm.is_group && dm.mentioned_bot);
    assert_eq!(dm.message_id, "Ev1");

    let mention = parse_envelope(
        &envelope(
            json!({"type":"app_mention","channel":"C1","user":"U2","ts":"2.2","text":"<@UBOT> run tests"}),
        ),
        "UBOT",
    );
    let Some(InboundEvent::Message(mention)) = mention else {
        panic!("mention dropped")
    };
    assert_eq!(mention.text, "run tests");
    assert_eq!(
        mention.target.thread_id.as_deref(),
        Some("2.2"),
        "a mention starts a thread"
    );
    assert!(mention.is_group && mention.mentioned_bot);

    let in_thread = parse_envelope(
        &envelope(
            json!({"type":"app_mention","channel":"C1","user":"U2","ts":"3.3","thread_ts":"2.2","text":"<@UBOT> more"}),
        ),
        "UBOT",
    );
    let Some(InboundEvent::Message(in_thread)) = in_thread else {
        panic!()
    };
    assert_eq!(in_thread.target.thread_id.as_deref(), Some("2.2"));
}

#[test]
fn slack_markup_is_turned_back_into_typed_text() {
    assert_eq!(
        plain_text("run `curl -sI <https://example.com> | head -1` &amp;&amp; echo &lt;ok&gt;"),
        "run `curl -sI https://example.com | head -1` && echo <ok>"
    );
    assert_eq!(plain_text("see <https://a.b/c?x=1&amp;y=2|docs> in <#C1|general>"), "see https://a.b/c?x=1&y=2 in #general");
    assert_eq!(plain_text("mail <mailto:a@b.c|a@b.c>, ping <@U2> or <!here>"), "mail a@b.c, ping @U2 or @here");
    assert_eq!(plain_text("1 < 2 without markup"), "1 < 2 without markup");
    let Some(InboundEvent::Message(message)) = parse_envelope(
        &envelope(json!({"type":"message","channel_type":"im","channel":"D1","user":"U2","ts":"1","text":"fetch <https://example.com> &amp; done"})),
        "UBOT",
    ) else { panic!() };
    assert_eq!(message.text, "fetch https://example.com & done");
}

#[test]
fn channel_traffic_edits_bots_and_self_are_dropped() {
    for event in [
        json!({"type":"message","channel_type":"channel","channel":"C1","user":"U2","ts":"1","text":"chatter"}),
        json!({"type":"message","channel_type":"im","subtype":"message_changed","channel":"D1","user":"U2","ts":"1","text":"x"}),
        json!({"type":"message","channel_type":"im","bot_id":"B1","channel":"D1","user":"U2","ts":"1","text":"x"}),
        json!({"type":"message","channel_type":"im","channel":"D1","user":"UBOT","ts":"1","text":"echo"}),
        json!({"type":"app_mention","channel":"C1","user":"U2","ts":"1","text":"<@UBOT>"}),
    ] {
        assert!(
            parse_envelope(&envelope(event.clone()), "UBOT").is_none(),
            "{event}"
        );
    }
}

#[test]
fn button_clicks_become_card_actions() {
    let click = json!({
        "type": "interactive",
        "envelope_id": "env-2",
        "payload": {
            "type": "block_actions",
            "user": {"id": "U2"},
            "channel": {"id": "C1"},
            "message": {"ts": "9.9", "thread_ts": "2.2"},
            "actions": [{"action_id": "dcl_0", "value": "approve:abc"}],
        },
    });
    let Some(InboundEvent::CardAction(action)) = parse_envelope(&click, "UBOT") else {
        panic!()
    };
    assert_eq!(action.callback_data, "approve:abc");
    assert_eq!(action.sender_id, "U2");
    assert_eq!(action.target.thread_id.as_deref(), Some("2.2"));
    assert_eq!(action.message_id.as_deref(), Some("9.9"));
}

#[test]
fn manifest_enables_socket_mode_and_interactivity() {
    for needle in [
        "socket_mode_enabled: true",
        "is_enabled: true",
        "app_mention",
        "message.im",
        "chat:write",
    ] {
        assert!(SLACK_APP_MANIFEST.contains(needle), "{needle}");
    }
}

type Calls = Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;

async fn slack_api(
    State((calls, socket)): State<(Calls, String)>,
    Path(method): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let auth = headers["authorization"].to_str().unwrap().to_string();
    calls
        .lock()
        .unwrap()
        .push((method.clone(), auth.clone(), body));
    Json(match method.as_str() {
        "auth.test" if auth == "Bearer xoxb-fixture-bot" => {
            json!({"ok": true, "user_id": "UBOT", "user": "dcl", "team": "Acme", "team_id": "T1"})
        }
        "apps.connections.open" if auth == "Bearer xapp-fixture-app" => {
            json!({"ok": true, "url": socket})
        }
        "chat.postMessage" => json!({"ok": true, "ts": "100.1"}),
        "chat.update" => json!({"ok": true}),
        _ => json!({"ok": false, "error": "invalid_auth"}),
    })
}

#[tokio::test]
async fn login_socket_mode_and_replies_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());

    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket_url = format!("ws://{}/socket", ws_listener.local_addr().unwrap());
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<Value>();
    tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        ws.send(Message::Text(json!({"type": "hello"}).to_string()))
            .await
            .unwrap();
        let event = envelope(
            json!({"type":"message","channel_type":"im","channel":"D1","user":"U2","ts":"1.1","text":"hi bot"}),
        );
        ws.send(Message::Text(event.to_string())).await.unwrap();
        while let Some(Ok(frame)) = ws.next().await {
            if let Message::Text(text) = frame {
                let _ = ack_tx.send(serde_json::from_str(&text).unwrap());
                break;
            }
        }
        // Keep the socket open until the test ends.
        while ws.next().await.is_some() {}
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api", listener.local_addr().unwrap());
    let calls: Calls = Arc::default();
    let router = Router::new()
        .route("/api/{method}", post(slack_api))
        .with_state((calls.clone(), socket_url));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let channel = Arc::new(SlackChannel::with_api_base(state.clone(), &api).unwrap());
    let refused = channel
        .login("xoxp-user", "xapp-fixture-app", None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("xoxb-"));
    let refused = channel
        .login("xoxb-wrong", "xapp-fixture-app", None)
        .await
        .unwrap_err();
    assert!(matches!(refused, ImError::AuthRequired(_)), "{refused}");
    assert!(state.list_channel_accounts("slack").await.is_empty());

    let record = channel
        .login("xoxb-fixture-bot", "xapp-fixture-app", None)
        .await
        .unwrap();
    assert_eq!(record.account_id, "UBOT");
    assert_eq!(record.display_name.as_deref(), Some("dcl @ Acme"));

    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let runner = channel.clone();
    let run_cancel = cancel.clone();
    tokio::spawn(async move { runner.start(tx, run_cancel).await });

    let message = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(InboundEvent::Message(message)) = rx.recv().await {
                return message;
            }
        }
    })
    .await
    .expect("inbound message");
    assert_eq!(
        (message.text.as_str(), message.target.chat_id.as_str()),
        ("hi bot", "D1")
    );
    let ack = tokio::time::timeout(Duration::from_secs(5), ack_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ack, json!({"envelope_id": "env-1"}));

    let target = ChatTarget {
        thread_id: Some("2.2".into()),
        ..message.target.clone()
    };
    let mut prompt = OutboundMessage::text("Allow **Bash**?");
    prompt.buttons = vec![
        ActionButton {
            label: "Allow".into(),
            callback_data: "a".into(),
            primary: true,
            danger: false,
        },
        ActionButton {
            label: "Deny".into(),
            callback_data: "d".into(),
            primary: false,
            danger: true,
        },
    ];
    let receipt = channel.send(&target, prompt).await.unwrap();
    assert_eq!(receipt.message_id, "100.1");
    channel
        .edit(&target, &receipt, OutboundMessage::text("done"))
        .await
        .unwrap();
    cancel.cancel();

    let calls = calls.lock().unwrap();
    let posted = &calls.iter().find(|c| c.0 == "chat.postMessage").unwrap();
    assert_eq!(posted.1, "Bearer xoxb-fixture-bot");
    assert_eq!(posted.2["thread_ts"], "2.2");
    assert_eq!(posted.2["blocks"][1]["elements"][1]["value"], "d");
    assert_eq!(posted.2["blocks"][1]["elements"][1]["style"], "danger");
    let updated = &calls.iter().find(|c| c.0 == "chat.update").unwrap();
    assert_eq!(
        (
            updated.2["ts"].as_str(),
            updated.2["markdown_text"].as_str()
        ),
        (Some("100.1"), Some("done"))
    );
}
