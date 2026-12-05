use super::*;
use axum::{routing::post, Json, Router};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{accept_async, WebSocketStream};

async fn frame(ws: &mut WebSocketStream<TcpStream>) -> Frame {
    let Message::Binary(data) = ws.next().await.unwrap().unwrap() else {
        panic!("expected binary frame")
    };
    Frame::decode(&*data).unwrap()
}

async fn peer(listener: &TcpListener) -> WebSocketStream<TcpStream> {
    let mut ws = accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    // SDK's exact protobuf bytes: required zero seq/log/method, service 7, type=ping.
    assert_eq!(
        ws.next().await.unwrap().unwrap().into_data(),
        b"\x08\x00\x10\x00\x18\x07\x20\x00\x2a\x0c\x0a\x04type\x12\x04ping"
    );
    ws
}

async fn event(ws: &mut WebSocketStream<TcpStream>, app: &str, sender_type: &str, text: &str) {
    let payload = serde_json::to_vec(&json!({
        "schema":"2.0", "header":{"app_id":app,"event_type":"im.message.receive_v1"},
        "event":{"sender":{"sender_type":sender_type,"sender_id":{"open_id":"sender"}},"message":{"chat_id":"chat","message_id":"msg","content":json!({"text":text}).to_string()}}
    })).unwrap();
    // Both accounts use the same message_id; send the second half first.
    for (seq, part) in [(1, &payload[9..]), (0, &payload[..9])] {
        let out = Frame {
            seq_id: 99,
            log_id: u64::MAX,
            service: 7,
            method: 1,
            headers: vec![
                Header::new("type", "event"),
                Header::new("sum", 2),
                Header::new("seq", seq),
                Header::new("message_id", "same"),
            ],
            payload: Some(part.to_vec()),
            ..Default::default()
        };
        ws.send(Message::Binary(out.encode_to_vec())).await.unwrap();
    }
    let ack = frame(ws).await;
    assert_eq!(
        (ack.seq_id, ack.log_id, ack.method, ack.service),
        (99, u64::MAX, 1, 7)
    );
    assert_eq!(ack.header("seq"), Some("0"));
    assert!(ack.header("biz_rt").is_some());
    assert_eq!(ack.payload.as_deref(), Some(br#"{"code":200}"#.as_slice()));
}

#[tokio::test]
async fn discovers_per_account_forwards_acknowledges_reconnects_and_cancels() {
    timeout(Duration::from_secs(12), exercise_two_accounts())
        .await
        .expect("mock long connection stalled");
}

async fn exercise_two_accounts() {
    let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addrs = [a.local_addr().unwrap(), b.local_addr().unwrap()];
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_base = format!("http://{}/open-apis", http.local_addr().unwrap());
    let router = Router::new().route("/callback/ws/endpoint", post(move |Json(body): Json<Value>| async move {
            let app = body["AppID"].as_str().unwrap();
            assert_eq!(body["AppSecret"], format!("test-{app}"));
            let addr = match app { "a" => addrs[0], "b" => addrs[1], _ => panic!() };
            Json(json!({"code":0,"data":{"URL":format!("ws://{addr}/socket?service_id=7"),"ClientConfig":{"PingInterval":120,"ReconnectInterval":1}}}))
        }));
    let server = tokio::spawn(async move { axum::serve(http, router).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("im.json")).unwrap());
    for app in ["a", "b"] {
        state
            .save_account(AccountRecord {
                channel_id: "lark".into(),
                account_id: format!("saved-{app}"),
                display_name: None,
                data: json!({"app_id":app,"app_secret":format!("test-{app}")}),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();
    }
    let channel = Arc::new(
        FeishuChannel::new("lark", "Lark", &api_base, state)
            .unwrap()
            .with_long_connection(),
    );
    let (tx, mut rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let runner = tokio::spawn({
        let c = channel.clone();
        let token = cancel.clone();
        async move { c.start(tx, token).await }
    });
    let (mut ws_a, mut ws_b) = tokio::join!(peer(&a), peer(&b));
    event(&mut ws_a, "b", "user", "wrong-account").await;
    event(&mut ws_a, "a", "app", "bot echo").await;
    tokio::join!(
        event(&mut ws_a, "a", "user", "first"),
        event(&mut ws_b, "b", "user", "second")
    );
    let bad_json = Frame {
        method: 1,
        headers: vec![Header::new("type", "event")],
        payload: Some(b"not-json".to_vec()),
        ..Default::default()
    };
    ws_a.send(Message::Binary(bad_json.encode_to_vec()))
        .await
        .unwrap();
    assert_eq!(
        frame(&mut ws_a).await.payload.as_deref(),
        Some(br#"{"code":500}"#.as_slice())
    );
    // Shorten the heartbeat using a real control pong, then leave the socket silent.
    let pong = Frame {
        service: 7,
        headers: vec![Header::new("type", "pong")],
        payload: Some(br#"{"PingInterval":1,"ReconnectInterval":1}"#.to_vec()),
        ..Default::default()
    };
    ws_a.send(Message::Binary(pong.encode_to_vec()))
        .await
        .unwrap();
    assert_eq!(frame(&mut ws_a).await.header("type"), Some("ping"));
    let mut ws_a = peer(&a).await;
    event(&mut ws_a, "a", "user", "after reconnect").await;
    cancel.cancel();
    runner.await.unwrap().unwrap();
    assert!(!channel.status().await.connected);
    let mut messages = Vec::new();
    while let Some(e) = rx.recv().await {
        if let InboundEvent::Message(m) = e {
            assert_eq!(m.target.channel_id, "lark");
            assert_eq!(m.sender_id, "sender");
            messages.push((m.target.account_id, m.text));
        }
    }
    messages.sort();
    assert_eq!(
        messages,
        [
            ("saved-a".into(), "after reconnect".into()),
            ("saved-a".into(), "first".into()),
            ("saved-b".into(), "second".into())
        ]
    );
    server.abort();
}
