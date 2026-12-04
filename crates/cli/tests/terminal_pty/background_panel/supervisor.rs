//! Human and model reads of the same on-disk PTY supervisor evidence.
use super::*;
use deepseek_code_core::tools::tasks;
use std::fs;
use tokio::{process::Command, sync::Notify};

fn session_id(db: &rusqlite::Connection) -> &str {
    Path::new(db.path().unwrap())
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
}

// Publish the SQLite pre-image an owner left behind, after its lease and supervisor
// artifacts are in place. A historical completion has already delivered its notice.
fn seed_pty(data: &Path, session: &str, status: &str, verified_loss: bool) -> (String, i64) {
    let mut record = tasks::execute_for_session(
        "TaskCreate",
        json!({"subject":"historical PTY"}),
        data,
        session,
    )
    .unwrap();
    let id = record["id"].as_str().unwrap().to_owned();
    let dir = data.join("tasks/shell").join(session).join(&id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("owner.lock"), b"").unwrap();
    let start = chrono::Utc::now() - chrono::Duration::minutes(3);
    fs::File::create(dir.join("heartbeat"))
        .unwrap()
        .set_modified(start.into())
        .unwrap();
    let finished_ms = start.timestamp_millis() + 65_000;
    let supervisor = if verified_loss {
        json!({"owner_lost":true,"os_cleanup_complete":true,"persistence_complete":true,
            "cleaned_pids":[],"remaining_pids":[],"recorded_ms":finished_ms})
        .to_string()
    } else {
        "{".to_owned()
    };
    fs::write(dir.join("supervisor-state.json"), supervisor).unwrap();
    record["metadata"] = json!({"managed_shell":true,"interaction":"pty","command":"review-pty",
        "started_ms":start.timestamp_millis()});
    record["status"] = json!(status);
    record["updatedAt"] = json!(start.to_rfc3339());
    let mut db = task_db(data);
    let tx = db.transaction().unwrap();
    if status == "completed" {
        record["finishedAt"] = json!(start.to_rfc3339());
        tx.execute_batch(
            deepseek_code_core::db::peripheral_schemas::SHELL_NOTIFICATION_CLAIMS_SCHEMA_SQL,
        )
        .unwrap();
        tx.execute(
            "INSERT INTO deepseek_code_shell_notification_claims(task_id) VALUES(?1)",
            [&id],
        )
        .unwrap();
    }
    tx.execute(
        "UPDATE deepseek_code_tasks SET body=?2 WHERE id=?1",
        rusqlite::params![id, record.to_string()],
    )
    .unwrap();
    tx.commit().unwrap();
    (id, finished_ms)
}

async fn earlier(tty: &mut Terminal) {
    submit_idle(tty, "/tasks").await;
    screen(tty, "mixed tasks with one historical PTY", |rows| {
        rows.iter().any(|r| r.trim() == "2 active shells")
            && rows
                .iter()
                .any(|r| r.contains("❯ ● independent monitor") && r.ends_with("running"))
            && rows
                .iter()
                .any(|r| r.trim() == "Earlier in this session (1)")
    })
    .await;
    tty.send(b"\x1b[B\x1b[B");
    screen(tty, "selected history heading", |rows| {
        rows.iter()
            .any(|r| r.trim() == "❯   Earlier in this session (1)")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn damaged_historical_pty_allows_tasks_and_show_of_a_healthy_shell() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    fs::create_dir(&work).unwrap();
    let (mut tty, server) = mixed_session(&temp, &work, &data, Notices::default()).await;
    let db = task_db(&data);
    let session = session_id(&db);
    let healthy = task_record(&db, false);
    let id = healthy["id"].as_str().unwrap();
    let dir = data.join("tasks/shell").join(session).join(id);
    for stream in ["stdout", "stderr"] {
        fs::write(
            dir.join(format!("{stream}.log")),
            format!("FIRST-{stream}\nLAST-{stream}\n"),
        )
        .unwrap();
    }
    seed_pty(&data, session, "completed", false);
    earlier(&mut tty).await;
    tty.send(b"\x1b");
    screen(&mut tty, "idle after listing", |rows| {
        rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
    let start = tty.transcript.len();
    submit_idle(&mut tty, &format!("/tasks show {id}")).await;
    tty.wait_output_since(start, b"LAST-stderr", true).await;
    let text = String::from_utf8_lossy(&tty.transcript[start..]);
    let (_, output) = text.split_once(&format!("Shell {id} · running")).unwrap();
    for marker in ["FIRST-stdout", "LAST-stdout", "FIRST-stderr", "LAST-stderr"] {
        assert!(output.contains(marker), "{output}");
    }
    fs::write(work.join("finish-shell"), []).unwrap();
    fs::write(work.join("finish-monitor"), []).unwrap();
    server.abort();
}

fn print_command(
    work: &Path,
    data: &Path,
    session_flag: &str,
    session: &str,
    prompt: &str,
) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dcl"));
    cmd.current_dir(work)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", work.parent().unwrap())
        .arg("--data-dir")
        .arg(data)
        .arg("--coordination-dir")
        .arg(work.parent().unwrap().join("coord"))
        .args([
            "-p",
            "--provider",
            "fixture",
            "--model",
            "fixture-model",
            session_flag,
            session,
            prompt,
        ])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    cmd
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumed_print_exits_after_answer_with_a_damaged_pty_and_released_lease() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    fs::create_dir(&work).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let answered = Arc::new(Notify::new());
    let listener_signal = answered.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let signal = listener_signal.clone();
            async move {
                if body["tools"]
                    .as_array()
                    .is_some_and(|tools| !tools.is_empty())
                    && body["messages"]
                        .to_string()
                        .contains("read stale task session")
                {
                    signal.notify_one();
                }
                stream(json!({"content":"PRINT_ANSWER"}), "stop")
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let session = uuid::Uuid::new_v4().to_string();
    let first = print_command(&work, &data, "--session-id", &session, "initial session")
        .output()
        .await
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let (id, _) = seed_pty(&data, &session, "running", false);
    let mut resume = print_command(
        &work,
        &data,
        "--resume",
        &session,
        "read stale task session",
    );
    let output = resume.output();
    tokio::pin!(output);
    tokio::select! {
        biased;
        answer = tokio::time::timeout(READY_TIMEOUT, answered.notified()) => answer.expect("model never received resumed prompt"),
        early = &mut output => panic!("exited before the mock answered: {early:?}"),
    }
    let start = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(2), output)
        .await
        .expect("resumed CLI stayed alive after its model answer")
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("PRINT_ANSWER"));
    assert_eq!(
        fs::read(
            data.join("tasks/shell")
                .join(session)
                .join(id)
                .join("supervisor-state.json")
        )
        .unwrap(),
        b"{"
    );
    eprintln!(
        "resumed dcl -p exited {:?} after the answer",
        start.elapsed()
    );
    server.abort();
}

async fn failure_details(tty: &mut Terminal) {
    earlier(tty).await;
    tty.send(b"\r\x1b[B\r");
    screen(tty, "verified PTY failure lasting 65 seconds", |rows| {
        [
            "Shell details",
            "Status:   failed",
            "Runtime:  1m 5s",
            "Script:   review-pty",
        ]
        .iter()
        .all(|field| rows.iter().any(|r| r.trim() == *field))
    })
    .await;
    tty.send(b"\x1b");
    screen(tty, "idle after owner failure", |rows| {
        rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
}

async fn owner_failure_order(human_first: bool) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    fs::create_dir(&work).unwrap();
    let (mut tty, server) = mixed_session(&temp, &work, &data, Notices::default()).await;
    let db = task_db(&data);
    let (id, finished_ms) = seed_pty(&data, session_id(&db), "running", true);
    let stored = || -> Value {
        let body: String = db
            .query_row(
                "SELECT body FROM deepseek_code_tasks WHERE id=?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&body).unwrap()
    };
    let original = stored();
    if human_first {
        failure_details(&mut tty).await;
        assert_eq!(stored(), original);
        assert_unclaimed(&db, &id);
    }
    submit_idle(&mut tty, &format!("inspect owner failure {id}")).await;
    idle_reply(&mut tty, "MODEL_READ_OWNER_FAILURE").await;
    let reconciled = stored();
    assert_eq!(reconciled["status"], "failed");
    let timestamp = |field: &str| {
        chrono::DateTime::parse_from_rfc3339(reconciled[field].as_str().unwrap())
            .unwrap()
            .timestamp_millis()
    };
    assert_eq!(timestamp("finishedAt"), finished_ms);
    assert!(timestamp("updatedAt") > finished_ms);
    failure_details(&mut tty).await;
    assert_eq!(stored(), reconciled);
    eprintln!(
        "human_first={human_first}: Runtime:  1m 5s, supervisor and durable finish {finished_ms}"
    );
    fs::write(work.join("finish-shell"), []).unwrap();
    fs::write(work.join("finish-monitor"), []).unwrap();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_failure_runtime_matches_the_supervisor_before_and_after_model_taskget() {
    owner_failure_order(true).await;
    owner_failure_order(false).await;
}
