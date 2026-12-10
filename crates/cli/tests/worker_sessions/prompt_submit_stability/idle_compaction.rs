//! A waiting prompt compacts its conversation before the prompt cache expires.
use super::*;
use deepseek_code_core::db::session_store::Stores;
use std::sync::atomic::AtomicBool;

#[path = "../../../../core/tests/support/session_sql.rs"]
mod fixture_sql;
use fixture_sql::FixtureSql;

#[derive(Clone, Default)]
struct Model {
    summaries: Arc<AtomicUsize>,
    release: Arc<Notify>,
    hold_first_turn: Arc<AtomicBool>,
    first_turn_started: Arc<Notify>,
}

async fn reply(State(model): State<Model>, Json(body): Json<Value>) -> axum::response::Response {
    let summary = body["messages"]
        .as_array()
        .and_then(|rows| rows.last())
        .is_some_and(|row| row["content"].to_string().contains("Summarize"));
    // Session titles are side requests; hold the first real turn.
    let title = body["messages"][0]["content"]
        .as_str()
        .is_some_and(|text| text.starts_with("Name the topic"));
    if !summary && !title && model.hold_first_turn.swap(false, Ordering::SeqCst) {
        model.first_turn_started.notify_one();
        std::future::pending::<()>().await;
    }
    let text = if summary {
        model.summaries.fetch_add(1, Ordering::SeqCst);
        model.release.notified().await;
        "IDLE_SUMMARY: continue from the first reply."
    } else {
        "FIRST_REPLY_OK"
    };
    let stream = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":1000,"completion_tokens":5,"total_tokens":1005,
            "prompt_tokens_details":{"cached_tokens":900}}}),
    );
    ([("content-type", "text/event-stream")], stream).into_response()
}

/// Starts dcl, completes one turn and makes its request look `age` old.
async fn idle_after_turn(enabled: bool, age: Duration) -> (Model, PtySession, tempfile::TempDir) {
    let model = Model::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(reply))
        .with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let (workspace, data) = (root.path().join("workspace"), root.path().join("data"));
    std::fs::create_dir_all(&workspace).unwrap();
    write_fixture_config(&data, &workspace, &endpoint);
    deepseek_code_core::data_layout::write_config_file(
        deepseek_code_core::data_layout::DataLayout::from_root(&data).config_file("settings.json"),
        json!({"promptSuggestionEnabled": false, "idleCompaction": enabled}).to_string(),
    )
    .unwrap();
    let mut pty = PtySession::spawn(
        &workspace,
        &data,
        &[("DEEPSEEK_CODE_IDLE_COMPACT_MIN_TOKENS", "1")],
    );
    let prompt_row = |rows: &[String]| {
        rows.iter()
            .rposition(|row| row.contains('❯'))
            .filter(|&idx| idx > 0 && is_horizontal_rule(&rows[idx - 1]))
    };
    let idle = |rows: &[String]| prompt_row(rows).is_some();
    pty.wait_for(Duration::from_secs(20), "idle prompt", idle, |_| {})
        .await;
    pty.send(b"hello");
    pty.wait_for(
        Duration::from_secs(5),
        "draft",
        |rows| prompt_row(rows).is_some_and(|idx| rows[idx].contains("hello")),
        |_| {},
    )
    .await;
    pty.send(b"\r");
    pty.wait_for(
        Duration::from_secs(30),
        "finished turn",
        |rows| {
            idle(rows)
                && rows.iter().any(|row| row.contains("FIRST_REPLY_OK"))
                && !rows.iter().any(|row| row.contains("… ("))
        },
        |_| {},
    )
    .await;
    let stores = Stores::open(&data).unwrap();
    let id = deepseek_code_core::runtime::RuntimePaths::new(data.clone())
        .unwrap()
        .list_published_sessions()
        .unwrap()[0]
        .id
        .clone();
    // The turn's last usage update may still be on its way to the store.
    let deadline = Instant::now() + Duration::from_secs(10);
    while stores
        .shard_sql(&id, |db| {
            db.execute(
                "UPDATE deepseek_code_model_requests SET started_at_ms=started_at_ms-?1
                 WHERE status='completed' AND cache_read_tokens=900",
                [age.as_millis() as i64],
            )
        })
        .unwrap()
        .unwrap()
        == 0
    {
        assert!(Instant::now() < deadline, "no completed request was stored");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (model, pty, root)
}

async fn pump_for(pty: &mut PtySession, time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end {
        pty.pump_with(|_| {});
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_waiting_prompt_compacts_once_and_keeps_text_typed_meanwhile() {
    let (model, mut pty, _root) = idle_after_turn(true, Duration::from_secs(240)).await;
    let deadline = Instant::now() + Duration::from_secs(25);
    while model.summaries.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "no idle compaction:\n{}",
            format_screen(&pty.screen_rows())
        );
        pump_for(&mut pty, Duration::from_millis(50)).await;
    }
    pty.send(b"next step");
    pump_for(&mut pty, Duration::from_millis(500)).await;
    model.release.notify_one();
    pty.wait_for(
        Duration::from_secs(20),
        "compaction notice and the kept draft",
        |rows| {
            let screen = rows
                .iter()
                .map(|row| row.trim())
                .collect::<Vec<_>>()
                .join(" ");
            screen.contains("Idle conversation compacted")
                && screen.contains("● Compacted while idle, before the prompt cache expired")
                && screen.contains("\"idleCompaction\": false in")
                && rows.iter().any(|row| row.contains("IDLE_SUMMARY"))
                && rows.iter().any(|row| row.contains('❯') && row.contains("next step"))
        },
        |_| {},
    )
    .await;
    pump_for(&mut pty, Duration::from_secs(7)).await;
    assert_eq!(model.summaries.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn idle_compaction_succeeds_after_ctrl_c_advances_foreground_scope() {
    let model = Model {
        hold_first_turn: Arc::new(AtomicBool::new(true)),
        ..Model::default()
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(reply))
        .with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let (workspace, data) = (root.path().join("workspace"), root.path().join("data"));
    std::fs::create_dir_all(&workspace).unwrap();
    write_fixture_config(&data, &workspace, &endpoint);
    deepseek_code_core::data_layout::write_config_file(
        deepseek_code_core::data_layout::DataLayout::from_root(&data).config_file("settings.json"),
        json!({"promptSuggestionEnabled": false, "idleCompaction": true}).to_string(),
    )
    .unwrap();
    let mut pty = PtySession::spawn(
        &workspace,
        &data,
        &[("DEEPSEEK_CODE_IDLE_COMPACT_MIN_TOKENS", "1")],
    );
    let prompt_row = |rows: &[String]| {
        rows.iter()
            .rposition(|row| row.contains('❯'))
            .filter(|&idx| idx > 0 && is_horizontal_rule(&rows[idx - 1]))
    };
    let idle = |rows: &[String]| prompt_row(rows).is_some();
    pty.wait_for(Duration::from_secs(20), "idle prompt", idle, |_| {})
        .await;

    // Start a turn and interrupt it with Ctrl+C so the next explicit turn
    // advances the foreground admission scope above 0.
    pty.send(b"interrupt me");
    pty.wait_for(
        Duration::from_secs(5),
        "interrupt draft",
        |rows| prompt_row(rows).is_some_and(|idx| rows[idx].contains("interrupt me")),
        |_| {},
    )
    .await;
    pty.send(b"\r");
    tokio::time::timeout(Duration::from_secs(15), model.first_turn_started.notified())
        .await
        .expect("first turn never reached mock provider");
    pty.send(b"\x03");
    pty.wait_for(
        Duration::from_secs(20),
        "idle prompt after Ctrl+C",
        |rows| idle(rows) && !rows.iter().any(|row| row.contains("… (")),
        |_| {},
    )
    .await;

    // Submit a new explicit turn under the incremented foreground scope.
    pty.send(b"hello");
    pty.wait_for(
        Duration::from_secs(5),
        "second draft",
        |rows| prompt_row(rows).is_some_and(|idx| rows[idx].contains("hello")),
        |_| {},
    )
    .await;
    pty.send(b"\r");
    pty.wait_for(
        Duration::from_secs(30),
        "finished second turn",
        |rows| {
            idle(rows)
                && rows.iter().any(|row| row.contains("FIRST_REPLY_OK"))
                && !rows.iter().any(|row| row.contains("… ("))
        },
        |_| {},
    )
    .await;

    let stores = Stores::open(&data).unwrap();
    let id = deepseek_code_core::runtime::RuntimePaths::new(data.clone())
        .unwrap()
        .list_published_sessions()
        .unwrap()[0]
        .id
        .clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    while stores
        .shard_sql(&id, |db| {
            db.execute(
                "UPDATE deepseek_code_model_requests SET started_at_ms=started_at_ms-?1
                 WHERE status='completed' AND cache_read_tokens=900",
                [Duration::from_secs(240).as_millis() as i64],
            )
        })
        .unwrap()
        .unwrap()
        == 0
    {
        assert!(Instant::now() < deadline, "no completed request was stored");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let deadline = Instant::now() + Duration::from_secs(25);
    while model.summaries.load(Ordering::SeqCst) == 0 {
        let screen = format_screen(&pty.screen_rows());
        assert!(
            !screen.contains("Foreground admission is closed"),
            "idle compaction hit closed foreground admission:\n{screen}"
        );
        assert!(
            Instant::now() < deadline,
            "no idle compaction after scope advance:\n{screen}"
        );
        pump_for(&mut pty, Duration::from_millis(50)).await;
    }
    model.release.notify_one();
    pty.wait_for(
        Duration::from_secs(20),
        "idle compaction completed after Ctrl+C",
        |rows| {
            let screen = rows
                .iter()
                .map(|row| row.trim())
                .collect::<Vec<_>>()
                .join(" ");
            screen.contains("Idle conversation compacted")
                && rows.iter().any(|row| row.contains("IDLE_SUMMARY"))
        },
        |_| {},
    )
    .await;
    let screen = format_screen(&pty.screen_rows());
    assert!(
        !screen.contains("Foreground admission is closed"),
        "unexpected foreground admission error:\n{screen}"
    );
    assert_eq!(model.summaries.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_disabled_setting_or_an_expired_cache_never_compacts() {
    for (enabled, age) in [(false, 240), (true, 600)] {
        let (model, mut pty, _root) = idle_after_turn(enabled, Duration::from_secs(age)).await;
        pump_for(&mut pty, Duration::from_secs(8)).await;
        assert_eq!(
            model.summaries.load(Ordering::SeqCst),
            0,
            "enabled={enabled} age={age}"
        );
    }
}
