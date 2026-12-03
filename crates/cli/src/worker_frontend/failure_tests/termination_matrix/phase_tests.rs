//! Force the actual blocking operation in each lifecycle phase before delivering a stop.
use super::*;
use crate::linux_terminal::Terminal;
use deepseek_code_core::services::session_worker;
use portable_pty::CommandBuilder;
use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < end, "did not reach {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn blocked(pid: u32, operation: &str) -> bool {
    fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .flatten()
        .any(|task| {
            let path = task.path();
            fs::read_to_string(path.join("comm")).is_ok_and(|n| n.trim() == "worker-view")
                && fs::read_to_string(path.join("wchan")).is_ok_and(|w| w.contains(operation))
        })
}

fn waits_for_shared_lock(pid: u32, lock: &fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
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

fn lock_writer(data: &Path, session: &str, held: bool) -> Option<rusqlite::Connection> {
    held.then(|| {
        let writer = crate::fixture_sql::shard_connection(data, session).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        writer
    })
}

fn check_writer(writer: &Option<rusqlite::Connection>) {
    assert!(writer.as_ref().is_none_or(|conn| !conn.is_autocommit()));
}

fn assert_causes(text: &str, order: Order, stdout: bool) {
    assert_eq!(
        text.contains("interrupted by Ctrl+C"),
        matches!(order, Order::Int | Order::IntTerm),
        "{text}"
    );
    assert_eq!(
        text.contains("interrupted by termination"),
        matches!(order, Order::Term | Order::IntTerm),
        "{text}"
    );
    assert_eq!(text.contains("failed printing to stdout"), stdout, "{text}");
    if stdout {
        assert!(text.contains("os error 28"), "{text}");
    }
}

fn pipe_phase(final_drain: bool, order: Order, held: bool) {
    let monitor = !final_drain && order == Order::Term && held;
    pipe_phase_once(final_drain, order, held, monitor.then_some(false));
    if monitor {
        pipe_phase_once(final_drain, order, held, Some(true));
    }
}

fn pipe_phase_once(final_drain: bool, order: Order, held: bool, monitor: Option<bool>) {
    let mut observer = Observer::with_monitor(final_drain, monitor);
    let state = observer.state();
    let session = state["session_id"].as_str().unwrap();
    let pid = observer.helper.child().id();
    if final_drain {
        // Both records must reach the same render batch. Its stdout write
        // can then fail after the worker acknowledges the stop.
        let events = [
            serde_json::json!({"type":"notice","message":"late notice".repeat(24000)}),
            serde_json::json!({"type":"text","delta":"late stdout\n"}),
        ];
        let batch = format!("{}\n{}\n", events[0], events[1]);
        OpenOptions::new()
            .append(true)
            .open(observer.job.join("output.jsonl"))
            .unwrap()
            .write_all(batch.as_bytes())
            .unwrap();
    } else {
        observer.fill_stderr();
        // Seed a persisted monitor event. The claim proves that this is the
        // periodic notice producer, independent of the job's JSONL renderer.
        let id = uuid::Uuid::new_v4().to_string();
        let tasks = observer.data.join("data/session-tasks");
        fs::create_dir_all(&tasks).unwrap();
        let db = rusqlite::Connection::open(tasks.join(format!("{session}.sqlite3"))).unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS deepseek_code_tasks (id TEXT PRIMARY KEY, body TEXT NOT NULL)").unwrap();
        let directory = observer.data.join("tasks/shell").join(session).join(&id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("events.jsonl"),
            "{\"seq\":1,\"kind\":\"output\",\"text\":\"phase notice\"}\n",
        )
        .unwrap();
        db.execute(
            "INSERT INTO deepseek_code_tasks VALUES(?1,?2)",
            rusqlite::params![
                id,
                r#"{"subject":"phase monitor","metadata":{"monitor":true}}"#
            ],
        )
        .unwrap();
        until("claimed monitor event", || {
            db.query_row(
                "SELECT count(*) FROM deepseek_code_monitor_event_claims WHERE task_id=?1",
                [&id],
                |r| r.get::<_, i64>(0),
            )
            .is_ok_and(|n| n == 1)
        });
    }
    until("blocked stderr write", || blocked(pid, "pipe_write"));
    let writer = lock_writer(&observer.data, session, held);
    let start = Instant::now();
    observer.send(if order == Order::Term {
        libc::SIGTERM
    } else {
        libc::SIGINT
    });
    wait_for(&observer.job.join("cancel"), |s| s == "cancel", start);
    let marker = start.elapsed();
    if monitor.is_some() {
        println!("monitor signal to visible marker {marker:?}");
    }
    if order == Order::IntTerm {
        std::thread::sleep(SECOND_SIGNAL.saturating_sub(start.elapsed()));
        observer.send(libc::SIGTERM);
    }
    if final_drain {
        let mut job = state;
        job["status"] = "cancelled".into();
        job["finished_ms"] = chrono::Utc::now().timestamp_millis().into();
        let saved = observer.job.join("ack.tmp");
        fs::write(&saved, serde_json::to_vec(&job).unwrap()).unwrap();
        fs::rename(saved, observer.job.join("state.json")).unwrap();
        // Keep the output pending across settlement before releasing the fd.
        std::thread::sleep(Duration::from_millis(200));
        assert!(observer.helper.child().try_wait().unwrap().is_none());
        let mut pipe = observer.stderr.take().unwrap();
        std::thread::spawn(move || std::io::copy(&mut pipe, &mut std::io::sink()).unwrap());
    }
    let elapsed = observer.exit(start);
    check_writer(&writer);
    if monitor == Some(true) {
        let decision = fs::read_to_string(observer.dir.path().join("seal-decision")).unwrap();
        println!("{decision}; signal to child exit {elapsed:?}");
    } else {
        let result = fs::read_to_string(observer.dir.path().join("observer-result")).unwrap();
        assert!(
            result.contains(&format!("stdout_failed={final_drain}")),
            "{result}"
        );
        assert_causes(&result, order, final_drain);
    }
    let log = fs::read_to_string(observer.job.join("stderr.log")).unwrap();
    assert_causes(log.lines().last().unwrap(), order, final_drain);
    if !final_drain {
        assert_eq!(observer.state()["status"], "running");
        assert!(
            log.contains(if held {
                "database stayed locked"
            } else {
                "Timed out waiting"
            }),
            "{log}"
        );
    }
    println!(
        "phase={} order={order:?} writer_held={held} marker={marker:?} exit={elapsed:?}",
        if final_drain {
            "final-drain"
        } else {
            "monitor-notice"
        }
    );
}

struct StartupGate(PathBuf);

impl Drop for StartupGate {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("release"), "");
        // A completed fixture may already have retired its supervisor. Pin its
        // PID before checking the unique test environment, including on unwind.
        let Some(pid) = fs::read_to_string(self.0.join("entered"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&pid| pid > 1)
        else {
            return;
        };
        use std::os::fd::{FromRawFd, OwnedFd};
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
        if fd >= 0 {
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let marker = format!("{}={}", super::super::OBSERVER_HELPER_DIR, self.0.display());
            if fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|env| env.split(|&c| c == 0).any(|v| v == marker.as_bytes()))
            {
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        fd.as_raw_fd(),
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0,
                    );
                }
            }
        }
    }
}

fn setup_gate(root: &Path, cmd: &mut CommandBuilder, exe: &Path) -> StartupGate {
    let wrapper = root.join("supervisor");
    fs::write(&wrapper, r#"#!/bin/sh
if [ -n "$DEEPSEEK_CODE_SESSION_SUPERVISOR" ]; then
    echo "$$" > "$DCL_OBSERVER_HELPER_DIR/entered"
    while [ ! -f "$DCL_OBSERVER_HELPER_DIR/release" ]; do sleep .02; done
fi
DCL_TEST_ARGV_LINES=dcl exec "$DCL_TEST_BINARY" --ignored --exact terminal_output::tests::instrumented_cli --nocapture
"#).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    cmd.env("DCL_TEST_SELF_EXE", wrapper);
    cmd.env("DCL_TEST_BINARY", &exe);
    StartupGate(root.to_owned())
}

async fn pty_phase(startup: bool, order: Order, held: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let data = root.join("data");
    let exe = std::env::current_exe().unwrap();
    let mut cmd = CommandBuilder::new(&exe);
    cmd.args([
        "--ignored",
        "--exact",
        "worker_frontend::failure_tests::observer_signal_helper",
        "--nocapture",
        "--test-threads=1",
    ]);
    cmd.env_clear();
    cmd.cwd(root);
    cmd.env("HOME", root);
    cmd.env("PATH", std::env::var_os("PATH").unwrap());
    cmd.env("TERM", "xterm-256color");
    cmd.env(super::super::OBSERVER_HELPER_DIR, root);
    cmd.set_controlling_tty(true);
    let _gate = startup.then(|| {
        fs::write(root.join("startup"), "").unwrap();
        setup_gate(root, &mut cmd, &exe)
    });
    if !startup {
        fs::write(root.join("live-fifo"), "").unwrap();
    }
    let mut tty = Terminal::spawn_with_columns(cmd, 100);
    let pid = tty.pid();
    until("live foreground phase", || {
        tty.pump(true);
        if root.join("observer-result").exists() {
            panic!(
                "exited before stop: {}",
                fs::read_to_string(root.join("observer-result")).unwrap()
            );
        }
        if startup {
            root.join("entered").exists()
        } else {
            blocked(pid, "partner")
        }
    });
    let tty_fd = fs::File::open(format!("/proc/{pid}/fd/0")).unwrap();
    let mut attrs = std::mem::MaybeUninit::<libc::termios>::uninit();
    assert_eq!(
        unsafe { libc::tcgetattr(tty_fd.as_raw_fd(), attrs.as_mut_ptr()) },
        0
    );
    assert_eq!(
        unsafe { attrs.assume_init() }.c_lflag & libc::ISIG,
        0,
        "Ctrl+C would become an OS signal"
    );
    let session = fs::read_to_string(root.join("session-id")).unwrap();
    let writer = lock_writer(&data, &session, held);
    let jobs = data.join("tasks/background");
    let job = (!startup).then(|| jobs.join(fs::read_to_string(root.join("job-id")).unwrap()));
    if startup {
        assert!(no_jobs(&data));
    }
    let hold_drain = startup && order == Order::IntTerm;
    if hold_drain {
        // Stop terminal transmission while the raw reader is in poll. It can
        // accept the key, but its next paint (or final clear) cannot complete.
        until("live input poll", || blocked(pid, "poll"));
        assert_eq!(unsafe { libc::tcflow(tty_fd.as_raw_fd(), libc::TCOOFF) }, 0);
    }
    let start = Instant::now();
    if order == Order::Term {
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    } else {
        tty.send(b"\x03");
    }
    let mut marker = None;
    if let Some(job) = &job {
        wait_for(&job.join("cancel"), |s| s == "cancel", start);
        marker = Some(start.elapsed());
    }
    if order == Order::IntTerm {
        std::thread::sleep(SECOND_SIGNAL.saturating_sub(start.elapsed()));
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    }
    if hold_drain {
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(unsafe { libc::tcflow(tty_fd.as_raw_fd(), libc::TCOON) }, 0);
    }
    tty.wait_success_for((GRACE + MARGIN).saturating_sub(start.elapsed()))
        .await;
    let elapsed = start.elapsed();
    assert!(elapsed < GRACE + MARGIN);
    check_writer(&writer);
    drop(writer);
    let result = fs::read_to_string(root.join("observer-result")).unwrap();
    assert_causes(&result, order, false);
    if let Some(job) = job {
        let log = fs::read_to_string(job.join("stderr.log")).unwrap();
        assert_causes(log.lines().last().unwrap(), order, false);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(job.join("state.json")).unwrap())
                .unwrap()["status"],
            "running"
        );
    } else {
        check_released_worker(root, &data, &session).await;
    }
    println!(
        "phase={} order={order:?} writer_held={held} marker={marker:?} exit={elapsed:?}",
        if startup { "startup" } else { "live-output" }
    );
}

fn no_jobs(data: &Path) -> bool {
    !fs::read_dir(data.join("tasks/background"))
        .unwrap()
        .flatten()
        .any(|entry| entry.path().join("state.json").exists())
}

async fn check_released_worker(root: &Path, data: &Path, session: &str) {
    assert!(no_jobs(data), "startup submitted after stop");
    fs::write(root.join("release"), "").unwrap();
    // The supervisor can publish its PID before the host binds its socket.
    let worker = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Some(worker) = session_worker::current(data, session).unwrap() {
                assert_ne!(worker.status, "stopped", "{worker:?}");
                if worker.status == "running"
                    && session_worker::call(&worker, &session_worker::Request::Ping)
                        .await
                        .is_ok()
                {
                    break worker;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("released worker never served a ping");
    assert!(no_jobs(data), "late submission after readiness");
    session_worker::shutdown_worker(&worker).await.unwrap();
}

enum ReplRedirect<'a> {
    Stdout(&'a Path),
    Stderr(&'a Path),
}

fn start_repl(
    root: &Path,
    session: &str,
    endpoint: &str,
    redirect: Option<ReplRedirect<'_>>,
) -> (StartupGate, Terminal) {
    let data = root.join("data");
    let workspace = root.join("work");
    fs::create_dir(&workspace).unwrap();
    crate::linux_terminal::write_provider(&data, endpoint);
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/startup-prompts.json"),
        serde_json::json!({"trusted_folders":[workspace],"bypass_accepted":true}).to_string(),
    )
    .unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut cmd = if let Some(redirect) = redirect {
        let (script, path) = match redirect {
            ReplRedirect::Stdout(path) => (r#"exec "$@" >"$0""#, path),
            ReplRedirect::Stderr(path) => (r#"exec "$@" 2>"$0""#, path),
        };
        let mut shell = CommandBuilder::new("/bin/sh");
        shell.args(["-c", script]);
        shell.arg(path);
        shell.arg(&exe);
        shell
    } else {
        CommandBuilder::new(&exe)
    };
    cmd.env_clear();
    cmd.cwd(&workspace);
    cmd.set_controlling_tty(true);
    cmd.env("TERM", "xterm-256color");
    cmd.env("PATH", std::env::var_os("PATH").unwrap());
    cmd.env("HOME", root);
    cmd.env(super::super::OBSERVER_HELPER_DIR, root);
    cmd.env("DCL_TEST_PANEL_RETRY", root.join("panel-retry"));
    cmd.env(
        "DCL_TEST_ARGV",
        serde_json::json!([
            "dcl",
            "--data-dir",
            data,
            "--coordination-dir",
            root.join("coord"),
            "--provider",
            "fixture",
            "--model",
            "fixture-model",
            "--permission-mode",
            "accept-edits",
            "--session-id",
            session
        ])
        .to_string(),
    );
    cmd.args([
        "--ignored",
        "--exact",
        "terminal_output::tests::instrumented_cli",
        "--nocapture",
    ]);
    let gate = setup_gate(root, &mut cmd, &exe);
    (gate, Terminal::spawn_with_columns(cmd, 100))
}

async fn repl_startup(held: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let data = root.join("data");
    let session = uuid::Uuid::new_v4().to_string();
    let (_gate, mut tty) = start_repl(root, &session, "http://127.0.0.1:1", None);
    tty.wait_output(crate::linux_terminal::PROMPT, true).await;
    tty.submit("Run the startup fixture", false).await;
    until("pending REPL supervisor", || {
        tty.pump(true);
        root.join("entered").is_file()
    });
    assert!(no_jobs(&data));
    let writer = lock_writer(&data, &session, held);
    let start = Instant::now();
    assert_eq!(unsafe { libc::kill(tty.pid() as i32, libc::SIGTERM) }, 0);
    let status = tty.wait_exit_for(GRACE + MARGIN).await;
    let elapsed = start.elapsed();
    assert_eq!(status.code(), Some(1), "{status}");
    assert!(elapsed < GRACE + MARGIN);
    check_writer(&writer);
    drop(writer);
    check_released_worker(root, &data, &session).await;
    println!("phase=REPL-startup order=Term writer_held={held} exit={elapsed:?}");
}

#[tokio::test]
async fn repl_exit_during_startup_free() {
    repl_startup(false).await;
}

#[tokio::test]
async fn repl_exit_during_startup_held() {
    repl_startup(true).await;
}

#[path = "panel.rs"]
mod panel;

#[path = "publication.rs"]
mod publication;

// An actual REPL must also exit when its resume hint or final diagnostic
// encounters the same full stderr pipe as the foreground renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplWriter {
    Free,
    DuringCancellation,
    AfterAcknowledgement,
}

// Keep startup stderr for a failure report. Once the pipe has been filled,
// even the readiness probes must leave its read end alone.
struct ReplProbe<'a> {
    tty: Terminal,
    pipe: fs::File,
    stderr: Vec<u8>,
    filled: bool,
    root: &'a Path,
    session: &'a str,
}

impl ReplProbe<'_> {
    async fn until<T>(
        &mut self,
        label: &str,
        end: Instant,
        mut ready: impl FnMut(&[u8]) -> Option<T>,
    ) -> T {
        use std::io::Read;
        loop {
            self.tty.pump(true);
            if !self.filled {
                match self.pipe.read_to_end(&mut self.stderr) {
                    Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => {
                        panic!("{label}: {error}")
                    }
                    _ => {}
                }
            }
            if let Some(value) = ready(&self.stderr) {
                return value;
            }
            assert!(Instant::now() < end, "REPL did not reach {label}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl Drop for ReplProbe<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let data = self.root.join("data");
        eprintln!(
            "REPL stdout/PTY: {}\nstderr before fill: {}",
            String::from_utf8_lossy(&self.tty.transcript),
            String::from_utf8_lossy(&self.stderr)
        );
        let worker = session_worker::current(&data, self.session);
        eprintln!("worker: {worker:?}");
        if let Ok(Some(worker)) = worker {
            let dir = session_worker::directory(&worker);
            for file in ["stderr.log", "active.json"] {
                eprintln!("worker {file}: {:?}", fs::read_to_string(dir.join(file)));
            }
        }
        if let Ok(jobs) = fs::read_dir(data.join("tasks/background")) {
            for job in jobs.flatten() {
                for file in ["state.json", "completion.json", "stderr.log"] {
                    eprintln!(
                        "{} {file}: {:?}",
                        job.file_name().to_string_lossy(),
                        fs::read_to_string(job.path().join(file))
                    );
                }
            }
        }
    }
}

async fn repl_blocked_stderr(stage: ReplWriter) {
    use axum::response::IntoResponse;
    use deepseek_code_core::services::background_sessions as jobs;
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let data = root.join("data");
    let session = uuid::Uuid::new_v4().to_string();
    let pipe_path = root.join("stderr.fifo");
    let name = CString::new(pipe_path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&pipe_path)
        .unwrap();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let (started, mut streaming) = tokio::sync::mpsc::unbounded_channel();
    let (release, gate) = tokio::sync::watch::channel(false);
    let model = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let started = started.clone();
            let mut gate = gate.clone();
            async move {
                if body["stream"] == true {
                    let _ = started.send(());
                    let _ = gate.wait_for(|released| *released).await;
                    return ([("content-type", "text/event-stream")],
                        "data: {\"choices\":[{\"delta\":{\"content\":\"fixture\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").into_response();
                }
                axum::Json(serde_json::json!({"choices":[{
                    "message":{"role":"assistant","content":"fixture"},"finish_reason":"stop"
                }]})).into_response()
            }
        }),
    );
    tokio::spawn(async move { axum::serve(server, model).await.unwrap() });
    let (_gate, tty) = start_repl(
        root,
        &session,
        &endpoint,
        Some(ReplRedirect::Stderr(&pipe_path)),
    );

    let mut probe = ReplProbe {
        tty,
        pipe,
        stderr: Vec::new(),
        filled: false,
        root,
        session: &session,
    };
    let setup_end = || Instant::now() + Duration::from_secs(15);
    probe
        .until("idle editor prompt", setup_end(), |bytes| {
            bytes.ends_with("\n❯ ".as_bytes()).then_some(())
        })
        .await;
    probe.tty.send(b"Hold this foreground worker open\n");
    probe
        .until(
            "accepted prompt starting its supervisor",
            setup_end(),
            |_| root.join("entered").is_file().then_some(()),
        )
        .await;
    fs::write(root.join("release"), "").unwrap();
    let worker = probe
        .until("running worker", setup_end(), |_| {
            session_worker::current(&data, &session)
                .unwrap()
                .filter(|w| w.status == "running" && w.child_pid.is_some())
        })
        .await;
    probe
        .until("streaming provider request", setup_end(), |_| {
            streaming.try_recv().ok()
        })
        .await;
    let jobs = jobs::list(&data, Some(&session)).unwrap();
    assert_eq!(jobs.len(), 1);
    let directory = data.join("tasks/background").join(&jobs[0].id);
    let mut writer = lock_writer(&data, &session, stage == ReplWriter::DuringCancellation);
    probe.filled = true;
    for bytes in [&[b'x'; 4096][..], &[b'x']] {
        loop {
            match probe.pipe.write(bytes) {
                Ok(n) => assert!(n > 0),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("fill frontend stderr: {e}"),
            }
        }
    }
    let start = Instant::now();
    assert_eq!(
        unsafe { libc::kill(probe.tty.pid() as i32, libc::SIGTERM) },
        0
    );
    probe
        .until("cancel marker", start + Duration::from_millis(950), |_| {
            directory.join("cancel").is_file().then_some(())
        })
        .await;
    let marker = start.elapsed();
    assert!(marker < Duration::from_millis(950), "{marker:?}");
    if stage == ReplWriter::AfterAcknowledgement {
        release.send_replace(true);
        probe
            .until(
                "cooperative worker acknowledgement",
                start + GRACE + MARGIN,
                |_| {
                    (directory.join("completion.json").is_file()
                        && jobs::get(&data, &jobs[0].id).unwrap().finished_ms.is_some())
                    .then_some(())
                },
            )
            .await;
        writer = lock_writer(&data, &session, true);
    }
    let status = probe
        .tty
        .wait_exit_for((GRACE + MARGIN).saturating_sub(start.elapsed()))
        .await;
    let elapsed = start.elapsed();
    assert_eq!(status.code(), Some(1));
    assert!(elapsed < GRACE + MARGIN);
    check_writer(&writer);
    assert_causes(
        &fs::read_to_string(directory.join("stderr.log")).unwrap(),
        Order::Term,
        false,
    );
    drop(writer);
    if directory.join("completion.json").exists() {
        session_worker::call(&worker, &session_worker::Request::Ping)
            .await
            .unwrap();
        session_worker::shutdown_worker(&worker).await.unwrap();
    } else {
        // The supervisor independently kills a host that cannot persist its
        // cancellation within two seconds. Verify that explicit outcome.
        assert_eq!(stage, ReplWriter::DuringCancellation);
        assert!(elapsed >= Duration::from_secs(2));
        let state = jobs::get(&data, &jobs[0].id).unwrap();
        assert_eq!(state.status, "cancelled");
        assert!(state.finished_ms.is_some());
        let owner = session_worker::current(&data, &session).unwrap().unwrap();
        assert_eq!(owner.id, worker.id);
        assert_eq!(owner.status, "stopped");
        assert!(!session_worker::directory(&worker)
            .join("retired.json")
            .exists());
    }
    println!(
        "phase=REPL-blocked-stderr order=Term writer={stage:?} marker={marker:?} exit={elapsed:?}"
    );
}

#[tokio::test]
async fn repl_exit_with_stderr_full_free() {
    repl_blocked_stderr(ReplWriter::Free).await;
}

#[tokio::test]
async fn repl_exit_with_stderr_full_held() {
    repl_blocked_stderr(ReplWriter::DuringCancellation).await;
}

#[tokio::test]
async fn repl_exit_preserves_the_worker_with_a_writer_held_after_acknowledgement() {
    repl_blocked_stderr(ReplWriter::AfterAcknowledgement).await;
}

macro_rules! phase_pair {
    ($case:ident($phase:expr, $order:ident), $free:ident, $held:ident) => {
        #[tokio::test]
        async fn $free() {
            $case($phase, Order::$order, false).await;
        }
        #[tokio::test]
        async fn $held() {
            $case($phase, Order::$order, true).await;
        }
    };
}

async fn fallback(drain: bool, order: Order, held: bool) {
    pipe_phase(drain, order, held);
}
phase_pair!(pty_phase(true, Term), startup_term_free, startup_term_held);
phase_pair!(
    pty_phase(true, Int),
    startup_live_ctrl_c_free,
    startup_live_ctrl_c_held
);
phase_pair!(
    pty_phase(true, IntTerm),
    startup_live_ctrl_c_then_term_free,
    startup_live_ctrl_c_then_term_held
);
phase_pair!(
    pty_phase(false, Term),
    live_blocked_term_free,
    live_blocked_term_held
);
phase_pair!(
    pty_phase(false, Int),
    live_blocked_ctrl_c_free,
    live_blocked_ctrl_c_held
);
phase_pair!(
    pty_phase(false, IntTerm),
    live_blocked_ctrl_c_then_term_free,
    live_blocked_ctrl_c_then_term_held
);
phase_pair!(fallback(false, Term), monitor_term_free, monitor_term_held);
phase_pair!(
    fallback(false, IntTerm),
    monitor_int_then_term_free,
    monitor_int_then_term_held
);
phase_pair!(
    fallback(true, Term),
    final_drain_term_stdout_free,
    final_drain_term_stdout_held
);
phase_pair!(
    fallback(true, IntTerm),
    final_drain_int_term_stdout_free,
    final_drain_int_term_stdout_held
);
