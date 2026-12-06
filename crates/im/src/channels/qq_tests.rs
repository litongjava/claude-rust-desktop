use super::*;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};

fn encrypt(secret: &str, key_b64: &str) -> String {
    let engine = base64::engine::general_purpose::STANDARD;
    let key = engine.decode(key_b64).unwrap();
    let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
    let nonce = [7u8; 12];
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(Nonce::from_slice(&nonce), secret.as_bytes())
            .unwrap(),
    );
    engine.encode(out)
}

#[test]
fn bind_secret_decrypts_with_the_task_key() {
    let key = base64::engine::general_purpose::STANDARD.encode([3u8; 32]);
    assert_eq!(
        decrypt_bind_secret(&encrypt("s3cret", &key), &key).unwrap(),
        "s3cret"
    );
    let other = base64::engine::general_purpose::STANDARD.encode([4u8; 32]);
    assert!(decrypt_bind_secret(&encrypt("s3cret", &key), &other).is_err());
    assert!(decrypt_bind_secret("AAAA", &key).is_err());
}

#[test]
fn gateway_dispatches_become_messages() {
    let c2c = parse_dispatch(
        "C2C_MESSAGE_CREATE",
        &json!({"id": "m1", "author": {"user_openid": "U1"}, "content": " hi "}),
        "app",
    )
    .unwrap();
    assert_eq!(
        (c2c.target.chat_id.as_str(), c2c.text.as_str(), c2c.is_group),
        ("user:U1", "hi", false)
    );
    let group = parse_dispatch(
        "GROUP_AT_MESSAGE_CREATE",
        &json!({"id": "m2", "group_openid": "G1", "author": {"member_openid": "M1"}, "content": " /help"}),
        "app",
    )
    .unwrap();
    assert_eq!(
        (group.target.chat_id.as_str(), group.sender_id.as_str()),
        ("group:G1", "M1")
    );
    assert!(group.is_group && group.mentioned_bot);
    assert!(parse_dispatch("GUILD_CREATE", &json!({"id": "x"}), "app").is_none());
    assert!(parse_dispatch(
        "C2C_MESSAGE_CREATE",
        &json!({"id": "m3", "author": {"user_openid": "U1"}, "content": "  "}),
        "app"
    )
    .is_none());
    assert_eq!(parse_chat_id("group:G1"), (Scope::Group, "G1"));
    assert_eq!(parse_chat_id("user:U1"), (Scope::User, "U1"));
    assert_eq!(parse_chat_id("U1"), (Scope::User, "U1"));
}

#[derive(Clone, Default)]
struct Mock {
    socket: String,
    bind_key: Arc<std::sync::Mutex<Option<String>>>,
    polls: Arc<std::sync::Mutex<u32>>,
    sent: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
}

async fn token(Json(body): Json<Value>) -> Json<Value> {
    if body["clientSecret"] == "bound-secret" {
        Json(json!({"access_token": "tok", "expires_in": "7200"}))
    } else {
        Json(json!({"code": 100016, "message": "invalid appsecret"}))
    }
}

async fn gateway(State(mock): State<Mock>, headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["authorization"], "QQBot tok");
    Json(json!({"url": mock.socket}))
}

async fn create_task(State(mock): State<Mock>, Json(body): Json<Value>) -> Json<Value> {
    *mock.bind_key.lock().unwrap() = body["key"].as_str().map(str::to_string);
    Json(json!({"retcode": 0, "data": {"task_id": "t1"}}))
}

async fn poll(State(mock): State<Mock>, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body["task_id"], "t1");
    let mut polls = mock.polls.lock().unwrap();
    *polls += 1;
    if *polls < 2 {
        return Json(json!({"retcode": 0, "data": {"status": 1}}));
    }
    let key = mock.bind_key.lock().unwrap().clone().unwrap();
    Json(json!({"retcode": 0, "data": {
        "status": 2,
        "bot_appid": 102030,
        "bot_encrypt_secret": encrypt("bound-secret", &key),
        "user_openid": "OWNER",
    }}))
}

async fn user_message(
    State(mock): State<Mock>,
    Path(openid): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    mock.sent.lock().unwrap().push((openid, body.clone()));
    if body.get("msg_id").is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"code": 40034028, "message": "active quota used up"})),
        );
    }
    if body["msg_type"] == 2 && body.pointer("/markdown/content").and_then(Value::as_str) == Some("no markdown here") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"code": 40034090, "message": "markdown not allowed"})),
        );
    }
    (
        StatusCode::OK,
        Json(json!({"id": format!("r{}", body["msg_seq"])})),
    )
}

#[tokio::test]
async fn qr_bind_gateway_and_passive_replies_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());

    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket = format!("ws://{}/ws", ws_listener.local_addr().unwrap());
    let (identify_tx, identify_rx) = tokio::sync::oneshot::channel::<Value>();
    tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        ws.send(Message::Text(
            json!({"op": 10, "d": {"heartbeat_interval": 60000}}).to_string(),
        ))
        .await
        .unwrap();
        let Some(Ok(Message::Text(identify))) = ws.next().await else {
            panic!("no identify")
        };
        let _ = identify_tx.send(serde_json::from_str(&identify).unwrap());
        ws.send(Message::Text(
            json!({"op": 0, "s": 1, "t": "READY", "d": {"session_id": "s"}}).to_string(),
        ))
        .await
        .unwrap();
        let message = json!({"op": 0, "s": 2, "t": "C2C_MESSAGE_CREATE", "d": {
            "id": "in-1", "author": {"user_openid": "OWNER"}, "content": "hello",
        }});
        ws.send(Message::Text(message.to_string())).await.unwrap();
        while ws.next().await.is_some() {}
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mock = Mock {
        socket,
        ..Default::default()
    };
    let router = Router::new()
        .route("/token", post(token))
        .route("/api/gateway", get(gateway))
        .route("/api/v2/users/{openid}/messages", post(user_message))
        .route("/bind/lite/create_bind_task", post(create_task))
        .route("/bind/lite/poll_bind_result", post(poll))
        .with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let channel = Arc::new(
        QqChannel::with_endpoints(
            state.clone(),
            format!("{base}/api"),
            format!("{base}/token"),
            format!("{base}/bind"),
        )
        .unwrap(),
    );
    let refused = channel.login("102030", "wrong", None).await.unwrap_err();
    assert!(matches!(refused, ImError::AuthRequired(_)), "{refused}");
    assert!(state.list_channel_accounts("qq").await.is_empty());

    let mut login = channel.start_login().await.unwrap();
    let mut saw_qr = false;
    let connected = tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(event) = login.events.recv().await {
            match event {
                AuthState::QrReady { qr_content, qr_svg } => {
                    assert!(qr_content.ends_with(
                        "/bind/qqbot/openclaw/connect.html?task_id=t1&source=deepseek-code&_wv=2"
                    ));
                    assert!(qr_svg.is_some());
                    saw_qr = true;
                }
                AuthState::Connected { account_id, .. } => return account_id,
                other => panic!("unexpected {other:?}"),
            }
        }
        panic!("login ended");
    })
    .await
    .unwrap();
    assert!(saw_qr);
    assert_eq!(connected, "102030");
    let saved: QqAccount =
        serde_json::from_value(state.get_account("qq", "102030").await.unwrap().data).unwrap();
    assert_eq!(
        (saved.app_secret.as_str(), saved.owner_openid.as_deref()),
        ("bound-secret", Some("OWNER"))
    );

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
    .unwrap();
    let identify = identify_rx.await.unwrap();
    assert_eq!(identify["op"], 2);
    assert_eq!(identify["d"]["token"], "QQBot tok");
    assert_eq!(identify["d"]["intents"], json!(1u64 << 25));
    assert_eq!(
        (message.text.as_str(), message.target.chat_id.as_str()),
        ("hello", "user:OWNER")
    );

    let texts = ["**part 1**", "no markdown here", "part 3", "part 4"];
    for (index, text) in texts.iter().enumerate() {
        let receipt = channel.send(&message.target, OutboundMessage::text(*text)).await.unwrap();
        assert_eq!(receipt.message_id, format!("r{}", index + 1));
    }
    // A private message takes four replies; the rest waits for the next message.
    let queued = channel.send(&message.target, OutboundMessage::text("part 5")).await.unwrap();
    assert!(queued.message_id.starts_with("queued-"));
    let pending = state.drain_pending_for(&message.target).await.unwrap();
    assert_eq!(pending.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["part 5"]);
    // A proactive message without a reply to quote meets the active quota.
    let proactive = OutboundMessage { proactive: true, ..OutboundMessage::text("notify") };
    let closed = channel.send(&message.target, proactive).await.unwrap_err();
    assert!(matches!(closed, ImError::ReplyWindowClosed(_)), "{closed}");
    cancel.cancel();

    let sent = mock.sent.lock().unwrap();
    let bodies: Vec<&Value> = sent.iter().map(|(openid, body)| {
        assert_eq!(openid, "OWNER");
        body
    }).collect();
    assert_eq!(bodies.len(), 6, "4 replies, one Markdown refusal retried as text, one proactive try");
    assert_eq!((bodies[0]["msg_type"].as_i64(), bodies[0]["markdown"]["content"].as_str()), (Some(2), Some("**part 1**")));
    assert_eq!((bodies[1]["msg_type"].as_i64(), bodies[1]["msg_seq"].as_u64()), (Some(2), Some(2)));
    assert_eq!((bodies[2]["msg_type"].as_i64(), bodies[2]["content"].as_str(), bodies[2]["msg_seq"].as_u64()), (Some(0), Some("no markdown here"), Some(2)));
    assert!(bodies[2].get("markdown").is_none());
    for body in &bodies[..5] {
        assert_eq!(body["msg_id"], "in-1");
    }
    assert_eq!(bodies[4]["msg_seq"], 4);
    assert!(bodies[5].get("msg_id").is_none());
}
