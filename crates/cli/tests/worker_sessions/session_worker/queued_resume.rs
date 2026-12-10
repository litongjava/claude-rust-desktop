use super::*;
use deepseek_code_core::{db::turn_repo::TurnStatus, services::input_queue::QueueState};
use std::process::{Output, Stdio};
use tokio::process::Command;

const MESSAGE: &str = "queued child turn";

struct Fixture {
    temp: tempfile::TempDir,
    workspace: std::path::PathBuf,
    paths: RuntimePaths,
    store: SessionStore,
    child: String,
    endpoint: String,
    requests: Arc<Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("project");
        std::fs::create_dir(&workspace).unwrap();
        let paths = RuntimePaths::new(temp.path().join("data")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/v1/chat/completions", post(scope_respond))
            .with_state(requests.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        deepseek_code_core::data_layout::write_config_file(paths.data_dir.join("config/providers.json"), json!([{
            "id":"fixture","name":"Fixture","base_url":endpoint,"api_key":"fixture-only","api_format":"openai","enabled":true,
            "models":[{"id":"fixture-model","name":"Fixture","enabled":true,"context_window":128000,"max_tokens":4096,"supports_vision":false,"supports_web_search":false}]
        }]).to_string()).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let child = store
            .create(&workspace, "fixture-model", "fixture")
            .unwrap();
        let fixture = Self {
            temp,
            workspace,
            paths,
            store,
            child,
            endpoint,
            requests,
            server,
        };
        let sent = fixture
            .run(&["sessions", "send", &fixture.child, MESSAGE])
            .await;
        assert!(sent.status.success(), "{sent:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&sent.stdout).unwrap()["queued"],
            true
        );
        fixture
    }

    async fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(test_cli_executable());
        // Strip the *test runner's* private environment only. The nested command
        // below must cross the real worker -> embedded Bash boundary unassisted.
        cmd.env_clear();
        for key in ["PATH", "SystemRoot", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.env("HOME", self.temp.path())
            .env("USERPROFILE", self.temp.path())
            .arg("--data-dir")
            .arg(&self.paths.data_dir)
            .arg("-C")
            .arg(&self.workspace)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .unwrap()
            .unwrap()
    }

    fn assert_child_completed_once(&self) {
        let requests = self.requests.lock().unwrap();
        let received = requests
            .iter()
            .filter(|body| {
                let last = body["messages"].as_array().unwrap().last().unwrap();
                last["role"] == "user"
                    && last["content"]
                        .as_str()
                        .is_some_and(|s| prompt_text(s) == MESSAGE)
            })
            .count();
        assert_eq!(received, 1, "model requests for B");
        assert_eq!(
            self.store.history(&self.child).unwrap(),
            vec![
                json!({"role":"user","content":MESSAGE}),
                json!({"role":"assistant","content":"scope complete"})
            ]
        );
        let child = self.store.db.open_session(&self.child).unwrap();
        assert_eq!(
            child.repository().latest_turn().unwrap().unwrap().status,
            TurnStatus::Completed
        );
    }

    async fn assert_empty_resume(&self) {
        let before = self.requests.lock().unwrap().len();
        let out = self.run(&["--resume", &self.child]).await;
        assert!(!out.status.success(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(
                "No queued input is ready for this session. Supply a prompt or piped stdin."
            ),
            "{stderr}"
        );
        assert_eq!(self.requests.lock().unwrap().len(), before);
        self.assert_child_completed_once();
    }
}

#[tokio::test]
async fn direct_resume_leaves_busy_input_unclaimed_then_runs_it_once() {
    let f = Fixture::new().await;
    let child = f.store.db.open_session(&f.child).unwrap();
    let lease = child.acquire_execution().unwrap();
    let original = child.queue_items().unwrap().pop().unwrap();
    let out = f.run(&["--resume", &f.child]).await;
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("The queued input was not submitted."),
        "{out:?}"
    );
    let item = child.queue_items().unwrap().pop().unwrap();
    assert_eq!(
        (item.id, item.revision, item.state),
        (original.id, original.revision, QueueState::Queued)
    );
    assert!(f.requests.lock().unwrap().is_empty());
    drop(lease);
    let out = f.run(&["--resume", &f.child]).await;
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("scope complete"),
        "{out:?}"
    );
    f.assert_empty_resume().await;
}

#[cfg(unix)]
#[tokio::test]
async fn embedded_bash_resumes_another_session_and_parent_continues() {
    let f = Fixture::new().await;
    let parent_workspace = f.temp.path().join("parent-project");
    std::fs::create_dir_all(parent_workspace.join(".agents")).unwrap();
    std::fs::write(
        parent_workspace.join(".agents/settings.json"),
        r#"{"sandbox":{"enabled":false}}"#,
    )
    .unwrap();
    let dcl = test_cli_executable();
    let a = f
        .store
        .create(&parent_workspace, "fixture", "cli-runtime")
        .unwrap();
    let host = worker::ensure_worker(&f.paths.data_dir, &dcl, &a, &parent_workspace)
        .await
        .unwrap();
    let _cleanup = Cleanup(vec![host.supervisor_pid.unwrap()]);
    let quote = |path: &Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
    let command = format!(
        "{} -C {} --data-dir {} --resume {} </dev/null",
        quote(&dcl),
        quote(&f.workspace),
        quote(&f.paths.data_dir),
        f.child
    );
    let prompt = json!([{"name":"Bash","input":{"command":command}}]).to_string();
    let id = submit(&host, &f.endpoint, &prompt, "fixture", 256).await;
    let job = completed(&f.paths.data_dir, &id).await;
    assert_eq!(job.status, "completed", "{:?}", job.error);
    let (_, _, events) = jobs::events_since(&f.paths.data_dir, &id, &a, 0).unwrap();
    let bash = events
        .iter()
        .find(|e| e["type"] == "tool_result" && e["name"] == "Bash")
        .unwrap();
    let output: Value = serde_json::from_str(bash["output"].as_str().unwrap())
        .expect("successful embedded Bash result");
    assert_eq!(output["exit_code"], 0, "{output}");
    assert!(
        output.get("pipeline_sigpipe").is_none(),
        "not embedded: {output}"
    );
    assert!(
        output["stdout"]
            .as_str()
            .unwrap()
            .contains("scope complete"),
        "{output}"
    );
    // The parent made a new model request with the child's actual tool result.
    assert!(f.requests.lock().unwrap().iter().any(|request| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "tool"
                    && message["content"].to_string().contains("scope complete")
            })
    }));
    let status = worker::runtime_status(&f.paths.data_dir, &a).await;
    assert_eq!(status.pid, host.child_pid);
    f.assert_empty_resume().await;
    worker::shutdown(&f.paths.data_dir, &a).await.unwrap();
}
