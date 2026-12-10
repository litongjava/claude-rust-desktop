use super::*;
use deepseek_code_core::{
    runtime::{RuntimePaths, SessionStore},
    services::{memory_files::FileMemory, EnvironmentCredentials, ServiceContext},
};
use std::{fs, path::PathBuf, process::Output};

const SEED: &str = "before repository split";
const SAVED_REPLY: &str = "SAVED_BEFORE_SPLIT";
const NEXT: &str = "continue after repository split";
const REPLY: &str = "CONTINUED_AFTER_SPLIT";
const ERROR: &str = "request deliberate provider failure";
const WARNING: &str = "Project memory is paused";

async fn reply(
    State(calls): State<Arc<Mutex<Vec<Value>>>>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let last = body["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    calls.lock().unwrap().push(body);
    if last.contains(ERROR) {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(json!({"error":{"message":"fixture auth failure"}})),
        )
            .into_response();
    }
    let text = if last.contains(NEXT) {
        REPLY
    } else {
        SAVED_REPLY
    };
    let stream = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
    );
    ([("content-type", "text/event-stream")], stream).into_response()
}

struct Fixture {
    _temp: tempfile::TempDir,
    workspace: PathBuf,
    data: PathBuf,
    id: String,
    calls: Arc<Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/chat/completions", post(reply))
            .with_state(calls.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let data = temp.path().join("data");
        let git_init = |path: &Path| {
            fs::create_dir_all(path).unwrap();
            let out = std::process::Command::new("git")
                .current_dir(path)
                .args(["init", "-q"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git_init(&workspace);
        write_fixture_config(&data, &workspace, &endpoint);
        let paths = RuntimePaths::new(data.clone()).unwrap();
        let context = ServiceContext::open(paths, Arc::new(EnvironmentCredentials)).unwrap();
        let mark = |path: &Path, marker: &str| {
            let dir = FileMemory::workspace(&context, path).unwrap().directory;
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("MEMORY.md"), marker).unwrap();
        };
        mark(&workspace, "old-root-private-index");
        let f = Self {
            _temp: temp,
            workspace,
            data,
            id: uuid::Uuid::new_v4().to_string(),
            calls,
            server,
        };
        let out = f.print("--session-id", SEED).await;
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains(SAVED_REPLY),
            "{out:?}"
        );
        assert!(f
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|r| r["messages"].to_string().contains("old-root-private-index")));
        fs::rename(f.workspace.join(".git"), f._temp.path().join("former.git")).unwrap();
        mark(&f.workspace, "plain-parent-private-index");
        for (name, marker) in [
            ("one", "child-one-private-index"),
            ("two", "child-two-private-index"),
        ] {
            let child = f.workspace.join(name);
            git_init(&child);
            mark(&child, marker);
        }
        f.calls.lock().unwrap().clear();
        f
    }

    async fn print(&self, selector: &str, prompt: &str) -> Output {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
        for key in std::env::vars_os().map(|(k, _)| k) {
            if key.to_string_lossy().starts_with("DEEPSEEK_CODE") {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(&self.workspace)
            .arg("--data-dir")
            .arg(&self.data)
            .args([
                "--provider",
                "fixture",
                "--model",
                "fixture-model",
                "--print",
                selector,
                &self.id,
                "--",
                prompt,
            ])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        tokio::time::timeout(Duration::from_secs(45), cmd.output())
            .await
            .expect("CLI timeout")
            .unwrap()
    }

    fn assert_continued(&self) {
        let calls = self.calls.lock().unwrap();
        let mut resumed = calls.iter().filter(|r| {
            r["stream"] == true
                && r["messages"].as_array().unwrap().last().unwrap()["content"]
                    .to_string()
                    .contains(NEXT)
        });
        let messages = &resumed.next().expect("new turn reached provider")["messages"];
        assert!(resumed.next().is_none(), "turn was submitted twice");
        let text = messages.to_string();
        assert!(
            text.contains(SEED) && text.contains(SAVED_REPLY),
            "wrong history: {messages}"
        );
        for forbidden in [
            "<project_memory>",
            "old-root-private-index",
            "plain-parent-private-index",
            "child-one-private-index",
            "child-two-private-index",
        ] {
            assert!(
                !text.contains(forbidden),
                "unexpected {forbidden} in resumed request"
            );
        }
        let paths = RuntimePaths::new(self.data.clone()).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let history = store.history(&self.id).unwrap();
        assert!(
            history.ends_with(&[
                json!({"role":"user","content":NEXT}),
                json!({"role":"assistant","content":REPLY})
            ]),
            "{history:?}"
        );
    }
}

#[tokio::test]
async fn print_resume_warns_and_returns_reply_but_still_reports_provider_errors() {
    let f = Fixture::new().await;
    let failed = f.print("--resume", ERROR).await;
    assert!(
        !failed.status.success() && String::from_utf8_lossy(&failed.stderr).contains("401"),
        "{failed:?}"
    );
    let out = f.print("--resume", NEXT).await;
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && err.contains(WARNING) && err.contains("rebind"),
        "{out:?}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(REPLY) && !stdout.contains(WARNING),
        "{stdout}"
    );
    f.assert_continued();
}

async fn submit(tty: &mut PtySession, draft: &str) {
    tty.send(format!("\x1b[200~{draft}\x1b[201~").as_bytes());
    tty.wait_for(
        Duration::from_secs(5),
        "draft before Enter",
        |rows| rows.iter().any(|row| row.contains(draft)),
        |_| {},
    )
    .await;
    tty.send(b"\r");
}

#[tokio::test]
async fn slash_resume_switches_session_and_receives_new_reply() {
    let f = Fixture::new().await;
    let mut tty = PtySession::spawn(&f.workspace, &f.data, &[]);
    let idle = |rows: &[String]| rows.iter().rev().take(6).any(|row| row.trim() == "❯");
    tty.wait_for(Duration::from_secs(20), "initial editor", idle, |_| {})
        .await;
    submit(&mut tty, &format!("/resume {}", f.id)).await;
    tty.wait_for(
        Duration::from_secs(20),
        "target transcript",
        |rows| idle(rows) && rows.iter().any(|row| row.contains(SAVED_REPLY)),
        |_| {},
    )
    .await;
    assert!(
        String::from_utf8_lossy(&tty.raw_log).contains(WARNING),
        "warning missing on switch"
    );
    submit(&mut tty, NEXT).await;
    tty.wait_for(
        Duration::from_secs(30),
        "new assistant reply",
        |rows| rows.iter().any(|row| row.contains(REPLY)) && idle(rows),
        |_| {},
    )
    .await;
    f.assert_continued();
}
