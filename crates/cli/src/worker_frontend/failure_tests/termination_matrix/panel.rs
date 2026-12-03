//! SIGTERM while the live /tasks panel is waiting on another store.
use super::*;
use axum::response::IntoResponse;
use deepseek_code_core::{
    runtime::{RuntimePaths, SessionStore},
    services::background_sessions as jobs,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn child_job(
    paths: &RuntimePaths,
    workspace: &Path,
    foreground: &jobs::Job,
    active: bool,
) -> jobs::Job {
    let store = SessionStore::new(paths.open_database().unwrap());
    let mut job = foreground.clone();
    job.foreground = false;
    job.id = uuid::Uuid::new_v4().to_string();
    job.session_id = store.create(workspace, "fixture-model", "fixture").unwrap();
    job.title = if active {
        "Active panel child"
    } else {
        "Earlier panel child"
    }
    .into();
    job.supervisor_pid = None;
    job.child_pid = None;
    job.status = if active { "running" } else { "completed" }.into();
    let dir = paths.data_dir.join("tasks/background").join(&job.id);
    fs::create_dir(&dir).unwrap();
    super::super::super::record_fixture_owners(paths, &job);
    fs::write(dir.join("state.json"), serde_json::to_vec(&job).unwrap()).unwrap();
    job
}

async fn held_panel(stop: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let data = root.join("data");
    let session = uuid::Uuid::new_v4().to_string();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (release, gate) = tokio::sync::watch::channel(false);
    let (entered, mut streaming) = tokio::sync::mpsc::unbounded_channel();
    let recorder = requests.clone();
    let model = axum::Router::new().route("/v1/chat/completions", axum::routing::post(
        move |axum::Json(body): axum::Json<Value>| {
            recorder.lock().unwrap().push(Instant::now());
            let mut gate = gate.clone();
            let entered = entered.clone();
            async move {
                if body["stream"] != true {
                    return axum::Json(json!({"choices":[{"message":{"role":"assistant","content":"fixture"},"finish_reason":"stop"}]})).into_response();
                }
                let _ = entered.send(());
                let _ = gate.wait_for(|released| *released).await;
                let delta = json!({"tool_calls":[{"index":0,"id":"read-todos","type":"function","function":{"name":"TodoRead","arguments":"{}"}}]});
                let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":"tool_calls"}]});
                ([("content-type","text/event-stream")],format!("data: {chunk}\n\ndata: [DONE]\n\n")).into_response()
            }
        }
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });
    fs::write(root.join("release"), "").unwrap();
    let (_supervisor, mut tty) = start_repl(root, &session, &endpoint, None);
    tty.wait_output(crate::linux_terminal::PROMPT, true).await;
    tty.submit("Hold the foreground model", false).await;
    tokio::time::timeout(Duration::from_secs(20), streaming.recv())
        .await
        .unwrap()
        .unwrap();
    let paths = RuntimePaths::new(data.clone()).unwrap();
    let foreground = jobs::list(&data, Some(&session))
        .unwrap()
        .into_iter()
        .find(|job| job.foreground)
        .unwrap();
    let job_dir = data.join("tasks/background").join(&foreground.id);
    let active = child_job(&paths, &root.join("work"), &foreground, true);
    let target = if stop {
        active
    } else {
        child_job(&paths, &root.join("work"), &foreground, false)
    };
    let db_dir = data.join("data/session-tasks");
    fs::create_dir_all(&db_dir).unwrap();
    let db = rusqlite::Connection::open(db_dir.join(format!("{session}.sqlite3"))).unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS deepseek_code_tasks(id TEXT PRIMARY KEY, body TEXT NOT NULL)",
    )
    .unwrap();

    async fn select(tty: &mut Terminal, stop: bool, target: &jobs::Job) {
        tty.submit("/tasks", false).await;
        tty.wait_output(b"Earlier in this session", true).await;
        if stop {
            tty.send(b"\r");
        } else {
            tty.send(b"\x1b[B\r");
            tty.wait_output(b"Earlier panel child", true).await;
            tty.send(b"\x1b[B\r");
        }
        tty.wait_output(target.session_id.as_bytes(), true).await;
        tty.wait_output(b"t to view transcript", true).await;
    }
    select(&mut tty, stop, &target).await;
    let pid = tty.pid();
    let lock = fs::File::open(data.join("state/locks/session").join(&target.session_id)).unwrap();
    if stop {
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        tty.send(b"x");
    } else {
        lock.try_lock().unwrap();
        for _ in 0..4 {
            tty.send(b"t");
            until("transcript retry on held child", || {
                fs::read_to_string(root.join("panel-retry"))
                    .is_ok_and(|s| s.starts_with("transcript ") && s.contains(&target.session_id))
            });
            tty.send(b"\x1b");
            until("closed panel released its worker", || {
                tty.pump(true);
                fs::read_dir(format!("/proc/{pid}/task"))
                    .unwrap()
                    .flatten()
                    .all(|t| {
                        !fs::read_to_string(t.path().join("comm"))
                            .is_ok_and(|s| s.trim() == "tasks-panel")
                    })
            });
            fs::remove_file(root.join("panel-retry")).unwrap();
            select(&mut tty, false, &target).await;
        }
        tty.send(b"t");
    }
    let kind = if stop { "stop " } else { "transcript " };
    until("requested operation retrying the held store", || {
        tty.pump(true);
        fs::read_to_string(root.join("panel-retry")).is_ok_and(|s| s.starts_with(kind))
    });

    let start = Instant::now();
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    if stop {
        // Release the scan after shutdown wins authorization. The stop request
        // gets a chance to resume while the foreground worker settles.
        wait_for(&job_dir.join("cancel"), |s| s == "cancel", start);
        db.execute_batch("ROLLBACK").unwrap();
    }
    let status = tty
        .wait_exit_for((GRACE + MARGIN).saturating_sub(start.elapsed()))
        .await;
    let exited = Instant::now();
    assert_eq!(status.code(), Some(1));
    assert!(exited - start < GRACE + MARGIN);
    assert!(
        job_dir.join("cancel").is_file(),
        "missing foreground cancel marker"
    );
    assert_eq!(
        jobs::get(&data, &foreground.id).unwrap().status,
        "cancelled"
    );
    assert!(!data
        .join("tasks/background")
        .join(target.id)
        .join("cancel")
        .exists());
    let before_release = requests.lock().unwrap().len();
    drop(lock);
    release.send_replace(true);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(requests.lock().unwrap().iter().all(|&time| time < exited));
    let worker = session_worker::current(&data, &session).unwrap().unwrap();
    session_worker::shutdown_worker(&worker).await.unwrap();
    assert_eq!(requests.lock().unwrap().len(), before_release);
    println!(
        "panel stop={stop} exit={:?} foreground=cancelled cancel_marker=true requests_after_exit=0",
        exited - start
    );
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_child_transcript_cancels_foreground_on_sigterm() {
    held_panel(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_stop_scan_cancels_only_foreground_on_sigterm() {
    held_panel(true).await;
}
