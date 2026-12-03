use super::{signal_helper_job, HelperChild, OBSERVER_NOTICE_PREFIX};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::ChildStderr,
    time::{Duration, Instant},
};

const MARGIN: Duration = Duration::from_millis(600);
const GRACE: Duration = Duration::from_secs(5);
const SECOND_SIGNAL: Duration = Duration::from_millis(1300);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Order {
    Term,
    Hup,
    IntTerm,
    TermInt,
    Int,
    StdoutTerm,
}

struct Observer {
    dir: tempfile::TempDir,
    helper: HelperChild,
    job: PathBuf,
    data: PathBuf,
    // Keep the read end open even when the output is deliberately backpressured.
    stderr: Option<BufReader<ChildStderr>>,
}

impl Observer {
    fn start(fail_stdout: bool) -> Self {
        Self::with_monitor(fail_stdout, None)
    }

    fn with_monitor(fail_stdout: bool, sealed: Option<bool>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        if let Some(sealed) = sealed {
            fs::write(
                dir.path().join("monitor-fixture"),
                if sealed { "seal" } else { "return" },
            )
            .unwrap();
        }
        if fail_stdout {
            fs::write(dir.path().join("fail-stdout"), b"").unwrap();
        }
        let mut helper = HelperChild::spawn(dir.path());
        let stderr = helper.child().stderr.take().unwrap();
        let startup_log = dir.path().join("child.stderr");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut captured = fs::File::create(startup_log).unwrap();
            let mut reader = BufReader::new(stderr);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).unwrap() != 0 {
                if line
                    .windows(OBSERVER_NOTICE_PREFIX.len())
                    .any(|s| s == OBSERVER_NOTICE_PREFIX)
                {
                    let _ = tx.send(reader);
                    return;
                }
                captured.write_all(&line).unwrap();
                line.clear();
            }
        });
        let (id, data) = signal_helper_job(dir.path());
        let stderr = rx
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|e| {
                panic!(
                    "no first event: {e}; stderr={:?}",
                    fs::read_to_string(dir.path().join("child.stderr"))
                )
            });
        let job = data.join("tasks/background").join(id);
        Self {
            dir,
            helper,
            job,
            data,
            stderr: Some(stderr),
        }
    }

    fn send(&mut self, sig: libc::c_int) {
        let child = self.helper.child();
        assert!(
            child.try_wait().unwrap().is_none(),
            "observer exited before the next signal"
        );
        // Only the child owned by this test receives this signal.
        assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, sig) }, 0);
    }

    fn fail_stdout(&self) {
        let mut events = OpenOptions::new()
            .append(true)
            .open(self.job.join("output.jsonl"))
            .unwrap();
        writeln!(
            events,
            "{}",
            serde_json::json!({"type":"text","delta":"must reach stdout\n"})
        )
        .unwrap();
    }

    fn fill_stderr(&mut self) {
        let fd = format!("/proc/{}/fd/2", self.helper.child().id());
        let mut pipe = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fd)
            .unwrap();
        loop {
            match pipe.write(&[b'x'; 4096]) {
                Ok(n) => assert!(n > 0),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("filling renderer pipe: {e}"),
            }
        }
    }

    fn state(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.job.join("state.json")).unwrap()).unwrap()
    }

    fn exit(&mut self, start: Instant) -> Duration {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let child = self.helper.child();
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id(), 0) } as i32;
        assert!(fd >= 0, "pidfd_open: {}", std::io::Error::last_os_error());
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut pfd = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let remaining = (GRACE + MARGIN).saturating_sub(start.elapsed());
            let ready =
                unsafe { libc::poll(&mut pfd, 1, remaining.as_nanos().div_ceil(1_000_000) as i32) };
            if ready < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            assert!(ready > 0, "observer still running at {:?}", start.elapsed());
            break;
        }
        let elapsed = start.elapsed();
        assert!(elapsed < GRACE + MARGIN, "exit observed at {elapsed:?}");
        let status = child.wait().unwrap();
        let sealed = fs::read_to_string(self.dir.path().join("monitor-fixture"))
            .is_ok_and(|mode| mode == "seal");
        assert_eq!(
            status.code(),
            Some(i32::from(sealed)),
            "helper exit: {status}"
        );
        elapsed
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for path in [
                self.dir.path().join("child.stdout"),
                self.dir.path().join("observer-result"),
                self.dir.path().join("seal-decision"),
                self.dir.path().join("child.stderr"),
                self.job.join("stderr.log"),
            ] {
                eprintln!(
                    "{}: {}",
                    path.display(),
                    fs::read_to_string(&path).unwrap_or_default()
                );
            }
        }
    }
}

fn wait_for(file: &Path, predicate: impl Fn(&str) -> bool, start: Instant) {
    while !fs::read_to_string(file).is_ok_and(|s| predicate(&s)) {
        assert!(
            start.elapsed() < Duration::from_millis(950),
            "late or missing {}",
            file.display()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn check(order: Order, held: bool) {
    let mut observer = Observer::start(order == Order::StdoutTerm);
    let state = observer.state();
    let writer = held.then(|| {
        let conn = crate::fixture_sql::shard_connection(
            &observer.data,
            state["session_id"].as_str().unwrap(),
        )
        .unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn
    });
    if order == Order::StdoutTerm {
        observer.fill_stderr();
    }
    let cancel = observer.job.join("cancel");
    let log = observer.job.join("stderr.log");
    let start = Instant::now();
    match order {
        Order::Int | Order::IntTerm => observer.send(libc::SIGINT),
        Order::Term | Order::TermInt => observer.send(libc::SIGTERM),
        Order::Hup => observer.send(libc::SIGHUP),
        Order::StdoutTerm => {
            observer.fail_stdout();
            wait_for(&log, |s| s.contains("failed printing to stdout"), start);
            assert!(!cancel.exists(), "broken stdout alone cancelled the job");
        }
    }
    if order != Order::StdoutTerm {
        wait_for(&cancel, |s| s == "cancel", start);
    }
    let mut marker = start.elapsed();
    if matches!(order, Order::IntTerm | Order::TermInt | Order::StdoutTerm) {
        std::thread::sleep(SECOND_SIGNAL.saturating_sub(start.elapsed()));
        let sent = Instant::now();
        observer.send(if order == Order::TermInt {
            libc::SIGINT
        } else {
            libc::SIGTERM
        });
        if order == Order::StdoutTerm {
            wait_for(&cancel, |s| s == "cancel", sent);
            marker = sent.elapsed();
        }
    }
    let elapsed = observer.exit(start);
    let log = fs::read_to_string(log).unwrap();
    if matches!(order, Order::Int | Order::IntTerm | Order::TermInt) {
        assert!(
            log.contains("Worker observation interrupted by Ctrl+C"),
            "{log}"
        );
    }
    assert_eq!(
        log.contains("Worker observation interrupted by termination"),
        order != Order::Int,
        "{log}"
    );
    if held {
        assert!(
            log.contains("Could not cancel worker") && log.contains("database stayed locked"),
            "{log}"
        );
        assert!(
            !writer.as_ref().unwrap().is_autocommit(),
            "writer released before exit"
        );
    } else {
        assert!(
            log.contains("Timed out waiting for worker cancellation"),
            "{log}"
        );
    }
    assert_eq!(observer.state()["status"], "running", "{log}");
    let result = fs::read_to_string(observer.dir.path().join("observer-result")).unwrap();
    assert!(result.starts_with("Ok(Err("), "{result}");
    if order == Order::StdoutTerm {
        assert!(
            result.contains("stdout_failed=true") && result.contains("failed printing to stdout"),
            "lost the original stdout error: {result}"
        );
    }
    assert!(
        elapsed > Duration::from_secs(4),
        "abandoned cooperative cancellation at {elapsed:?}"
    );
    println!("order={order:?} writer_held={held} marker={marker:?} exit={elapsed:?}");
}

pub(super) fn check_hangup() {
    check(Order::Hup, true);
}

pub(super) fn check_stdout_only() {
    let mut observer = Observer::start(true);
    let start = Instant::now();
    observer.fail_stdout();
    observer.exit(start);
    let result = fs::read_to_string(observer.dir.path().join("observer-result")).unwrap();
    assert!(result.contains("stdout_failed=true"), "{result}");
    let log = fs::read_to_string(observer.job.join("stderr.log")).unwrap();
    assert!(log.contains("failed printing to stdout"), "{log}");
    assert_eq!(
        fs::read_to_string(observer.job.join("detached")).unwrap(),
        "detached"
    );
    assert!(!observer.job.join("cancel").exists());
    assert_eq!(observer.state()["status"], "running");
}

macro_rules! cases {
    ($order:ident, $free:ident, $held:ident) => {
        #[test]
        fn $free() {
            check(Order::$order, false);
        }
        #[test]
        fn $held() {
            check(Order::$order, true);
        }
    };
}
cases!(Term, sigterm_free, sigterm_held);
cases!(IntTerm, ctrl_c_then_sigterm_free, ctrl_c_then_sigterm_held);
cases!(TermInt, sigterm_then_ctrl_c_free, sigterm_then_ctrl_c_held);
cases!(Int, ctrl_c_free, ctrl_c_held);
cases!(
    StdoutTerm,
    stdout_then_sigterm_free,
    stdout_then_sigterm_held
);

mod phase_tests;
