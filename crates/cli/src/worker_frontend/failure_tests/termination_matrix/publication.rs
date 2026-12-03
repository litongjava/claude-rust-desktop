//! Admission while a real worker is blocked behind the publication lock.
use super::*;
use axum::{
    extract::State,
    response::{IntoResponse, Response},
    Json,
};
use deepseek_code_core::services::background_sessions as jobs;
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};

async fn model_reply(
    State(requests): State<Arc<Mutex<Vec<bool>>>>,
    Json(body): Json<Value>,
) -> Response {
    let stream = body["stream"] == true;
    requests.lock().unwrap().push(stream);
    if stream {
        let chunk = json!({"choices":[{"index":0,"delta":{"content":"publication control completed"},"finish_reason":"stop"}]});
        (
            [("content-type", "text/event-stream")],
            format!("data: {chunk}\n\ndata: [DONE]\n\n"),
        )
            .into_response()
    } else {
        Json(json!({"choices":[{"message":{"role":"assistant","content":"fixture"},"finish_reason":"stop"}]})).into_response()
    }
}

fn worker_waits_for_publication(pid: u32, lock: &fs::File) -> bool {
    let inode = lock.metadata().unwrap().ino().to_string();
    fs::read_to_string("/proc/locks")
        .unwrap()
        .lines()
        .any(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            matches!(fields.as_slice(), [_, "->", "FLOCK", _, "READ", tid, file, _, _]
            if file.rsplit(':').next() == Some(inode.as_str())
                && Path::new(&format!("/proc/{pid}/task/{tid}")).exists())
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Normal,
    Terminate,
    SubmitTimeout,
    NoFileDescriptors,
}

fn pending_intent(dir: &Path) -> PathBuf {
    let intents: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(|s| s.strip_prefix("cancel-"))
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        })
        .map(|e| e.path())
        .collect();
    assert_eq!(intents.len(), 1, "expected a single write-ahead intent");
    intents.into_iter().next().unwrap()
}

fn set_fd_limit(pid: libc::pid_t, limit: Option<&libc::rlimit>) -> libc::rlimit {
    let mut previous = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // Only adjust our owned frontend child. Keep its hard limit so we can
    // restore the soft limit even while all new opens fail with EMFILE.
    assert_eq!(
        unsafe {
            libc::prlimit(
                pid,
                libc::RLIMIT_NOFILE,
                limit.map_or(std::ptr::null(), |l| l),
                &mut previous,
            )
        },
        0,
        "prlimit: {}",
        std::io::Error::last_os_error()
    );
    previous
}

async fn submit_with_publication_held(scenario: Scenario) {
    let stop = scenario != Scenario::Normal;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let data = root.join("data");
    let session = uuid::Uuid::new_v4().to_string();

    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(model_reply))
        .with_state(requests.clone());
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(server, model).await.unwrap() });

    fs::write(root.join("release"), "").unwrap();
    // Redirect stdout to disable the frontend's independent terminal title
    // request. Count every call to the provider, including non-streaming ones.
    let stdout = root.join("stdout");
    let (_gate, mut tty) = start_repl(
        root,
        &session,
        &endpoint,
        Some(ReplRedirect::Stdout(&stdout)),
    );
    let path = deepseek_code_core::data_layout::DataLayout::from_root(&data).publication_lock();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    lock.lock().unwrap();
    tty.send(b"Answer the publication fixture\n");
    until("worker waiting for shared publication lock", || {
        tty.pump(true);
        session_worker::current(&data, &session)
            .unwrap()
            .and_then(|w| w.child_pid)
            .is_some_and(|pid| worker_waits_for_publication(pid, &lock))
    });
    let worker = session_worker::current(&data, &session).unwrap().unwrap();
    let generation = session_worker::directory(&worker);
    assert!(no_jobs(&data));

    let intent = pending_intent(&generation);
    let inode = intent.metadata().unwrap().ino();
    if stop {
        let pid = tty.pid() as libc::pid_t;
        if scenario == Scenario::SubmitTimeout {
            until("frontend reported the Submit IPC timeout", || {
                tty.pump(true);
                let diagnostic = "Session worker IPC timed out";
                String::from_utf8_lossy(&tty.transcript).contains(diagnostic)
                    || fs::read_to_string(&stdout).unwrap().contains(diagnostic)
            });
        }
        let original = (scenario == Scenario::NoFileDescriptors).then(|| {
            let limit = set_fd_limit(pid, None);
            set_fd_limit(
                pid,
                Some(&libc::rlimit {
                    rlim_cur: 0,
                    ..limit
                }),
            );
            assert_eq!(set_fd_limit(pid, None).rlim_cur, 0);
            limit
        });
        let start = Instant::now();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        if let Some(limit) = original {
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(set_fd_limit(pid, Some(&limit)).rlim_cur, 0);
        }
        let status = tty
            .wait_exit_for((GRACE + MARGIN).saturating_sub(start.elapsed()))
            .await;
        let elapsed = start.elapsed();
        assert_eq!(status.code(), Some(1));
        assert!(elapsed < GRACE + MARGIN, "{elapsed:?}");
        assert_eq!(
            intent.metadata().unwrap().ino(),
            inode,
            "shutdown replaced the write-ahead intent"
        );
        println!("phase=publication scenario={scenario:?} SIGTERM exit observed at {elapsed:?}");
    }
    drop(lock);
    // This same worker processes IPC frames serially. Its response establishes
    // that it finished handling the Submit that was blocked on our lock.
    session_worker::call(&worker, &session_worker::Request::Ping)
        .await
        .unwrap();
    if stop {
        assert!(no_jobs(&data));
        assert!(intent.is_file());
        assert!(!generation.join("active.json").try_exists().unwrap());
    } else {
        until("completed job", || {
            jobs::list(&data, Some(&session))
                .unwrap()
                .iter()
                .any(|job| job.status == "completed")
        });
        let jobs = jobs::list(&data, Some(&session)).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(!intent.try_exists().unwrap());
        let output = data
            .join("tasks/background")
            .join(&jobs[0].id)
            .join("output.jsonl");
        assert!(fs::read_to_string(output)
            .unwrap()
            .contains("publication control completed"));
    }
    session_worker::shutdown_worker(&worker).await.unwrap();
    let requests = requests.lock().unwrap();
    if stop {
        assert!(
            requests.is_empty(),
            "provider requests (stream flags): {requests:?}"
        );
    }
    let streams = requests.iter().filter(|stream| **stream).count();
    assert_eq!(streams, usize::from(!stop));
    println!(
        "phase=publication stopped={stop} requests={} streaming={streams}",
        requests.len()
    );
    provider.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_while_submit_waits_for_publication() {
    submit_with_publication_held(Scenario::Terminate).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn normal_submit_after_publication_lock_releases() {
    submit_with_publication_held(Scenario::Normal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn submit_timeout_then_sigterm_while_publication_is_locked() {
    submit_with_publication_held(Scenario::SubmitTimeout).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_with_exhausted_frontend_descriptors_while_publication_is_locked() {
    submit_with_publication_held(Scenario::NoFileDescriptors).await;
}
