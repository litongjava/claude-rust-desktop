use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::{
    auth::is_authenticated,
    state::{AppState, FollowPush},
};

/// `GET /api/remote.mux` WebSocket multiplexer matching `dsh_client/lib/src/mux.dart`.
pub async fn mux_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !is_authenticated(&headers, &state) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    ws.on_upgrade(move |socket| handle_mux_socket(socket, state))
}

async fn handle_mux_socket(socket: WebSocket, state: AppState) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();

    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if let Ok(text) = serde_json::to_string(&frame) {
                if ws_tx.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let active_streams: Arc<Mutex<HashMap<String, JoinHandle<()>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(text) => {
                let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let msg_type = frame.get("type").and_then(Value::as_str).unwrap_or("");
                let stream_id = frame
                    .get("streamId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if stream_id.is_empty() {
                    continue;
                }

                match msg_type {
                    "open" => {
                        let endpoint = frame
                            .get("endpoint")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let args = frame
                            .get("payload")
                            .and_then(|p| p.get("args"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));

                        let handle = spawn_stream(
                            state.clone(),
                            out_tx.clone(),
                            stream_id.clone(),
                            endpoint,
                            args,
                        );
                        if let Some(prev) = active_streams.lock().await.insert(stream_id, handle) {
                            prev.abort();
                        }
                    }
                    "cancel" | "end" => {
                        if let Some(h) = active_streams.lock().await.remove(&stream_id) {
                            h.abort();
                        }
                    }
                    _ => {}
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    for (_, handle) in active_streams.lock().await.drain() {
        handle.abort();
    }
    writer.abort();
}

fn spawn_stream(
    state: AppState,
    out_tx: mpsc::UnboundedSender<Value>,
    stream_id: String,
    endpoint: String,
    args: Value,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        match endpoint.as_str() {
            "$events" => {
                let client_id = format!("client-{}", Uuid::new_v4());
                let mut host_rx = state.host_tx.subscribe();
                let _ = out_tx.send(json!({
                    "type": "item",
                    "streamId": stream_id,
                    "value": {
                        "type": "ready",
                        "clientId": client_id,
                        "host": {
                            "home": state.home_dir.to_string_lossy(),
                        }
                    }
                }));

                while let Ok(push) = host_rx.recv().await {
                    if out_tx
                        .send(json!({
                            "type": "item",
                            "streamId": stream_id,
                            "value": push.payload,
                        }))
                        .is_err()
                    {
                        break;
                    }
                }
            }
            "session/follow" => {
                let req = args.get("request").unwrap_or(&args);
                let session_id = req
                    .get("address")
                    .and_then(|a| a.get("sessionId"))
                    .and_then(Value::as_str)
                    .or_else(|| req.get("sessionId").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();

                let sess_arc = state.sessions.lock().await.get(&session_id).cloned();
                let Some(sess_arc) = sess_arc else {
                    let _ = out_tx.send(json!({
                        "type": "error",
                        "streamId": stream_id,
                        "error": {
                            "code": "session/not-found",
                            "message": format!("session `{session_id}` not found"),
                            "details": {},
                        }
                    }));
                    return;
                };

                // Subscribe BEFORE taking snapshot so no events are missed between snapshot & live stream
                let (mut follow_rx, snapshot_val) = {
                    let sess = sess_arc.lock().await;
                    let rx = sess.follow_tx.subscribe();
                    let records: Vec<Value> = sess
                        .events
                        .iter()
                        .map(|ev| json!({ "event": ev }))
                        .collect();
                    let snap = json!({
                        "type": "snapshot",
                        "header": sess.header_json(),
                        "cursor": sess.last_seq(),
                        "records": records,
                        "hasMore": false,
                        "projections": sess.projections_json(),
                        "assistantStream": {
                            "revision": sess.current_stream_revision(),
                        }
                    });
                    (rx, snap)
                };

                if out_tx
                    .send(json!({
                        "type": "item",
                        "streamId": stream_id,
                        "value": snapshot_val,
                    }))
                    .is_err()
                {
                    return;
                }

                while let Ok(push) = follow_rx.recv().await {
                    let item_val = match push {
                        FollowPush::Event(ev) => json!({
                            "type": "event",
                            "event": ev,
                        }),
                        FollowPush::AssistantStream(frame) => json!({
                            "type": "assistant-stream",
                            "frame": frame,
                        }),
                    };
                    if out_tx
                        .send(json!({
                            "type": "item",
                            "streamId": stream_id,
                            "value": item_val,
                        }))
                        .is_err()
                    {
                        break;
                    }
                }
            }
            "account/watch" => {
                let mut rx = state.account.subscribe();
                let initial = state.account.get_state().await;
                if out_tx
                    .send(json!({
                        "type": "item",
                        "streamId": stream_id,
                        "value": initial,
                    }))
                    .is_err()
                {
                    return;
                }
                while let Ok(view) = rx.recv().await {
                    if out_tx
                        .send(json!({
                            "type": "item",
                            "streamId": stream_id,
                            "value": view,
                        }))
                        .is_err()
                    {
                        break;
                    }
                }
            }
            "session/control" => {
                let sessions = state.sessions.lock().await;
                let mut map = serde_json::Map::new();
                for (id, sess_arc) in sessions.iter() {
                    let proj = sess_arc.lock().await.projections_json();
                    map.insert(id.clone(), proj);
                }
                drop(sessions);
                let _ = out_tx.send(json!({
                    "type": "item",
                    "streamId": stream_id,
                    "value": {
                        "type": "baseline",
                        "projections": Value::Object(map),
                    }
                }));
                std::future::pending::<()>().await;
            }
            other => {
                let _ = out_tx.send(json!({
                    "type": "error",
                    "streamId": stream_id,
                    "error": {
                        "code": "gateway/not-found",
                        "message": format!("stream endpoint `{other}` is not supported by ds-go"),
                        "details": {},
                    }
                }));
            }
        }
    })
}
