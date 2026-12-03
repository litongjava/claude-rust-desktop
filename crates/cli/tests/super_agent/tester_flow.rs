//! Local provider responses for a complete independent acceptance-test cycle.
use super::*;

pub(crate) fn response(prompt: &str, step: usize, results: &[String]) -> String {
    let submit_result = |id: &str, kind: &str, payload| submit(id, kind, payload);
    let last = results.last().map(String::as_str).unwrap_or_default();
    if prompt.contains("Submit test_plan") {
        let pins: Value = serde_json::from_str(
            prompt
                .lines()
                .find_map(|s| s.strip_prefix("Targets: "))
                .unwrap(),
        )
        .unwrap();
        let repo = pins[0]["repository_id"].as_str().unwrap();
        let base = &pins[0]["tested_commit_sha"];
        let plan = results
            .iter()
            .rev()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .find(|v| v["checkouts"][repo].is_string())
            .unwrap_or_default();
        match step {
            0 => submit_result(
                "test-plan",
                "test_plan",
                json!({"checks":[{
                "criterion":"AC-001","test_id":"content","target":repo,"command":"sh tests/check.sh",
                "assertion":"file.txt contains value=2"}]}),
            ),
            1 if plan["checkouts"][repo].is_string() => {
                let path = plan["checkouts"][repo]
                    .as_str()
                    .unwrap()
                    .replace('\'', "'\\''");
                let command = format!("set -e; cd '{path}'; if ! test -f tests/check.sh; then mkdir -p tests; printf '%s\\n' 'set -eu' 'grep -qx value=2 file.txt' 'echo 1 content check passed' > tests/check.sh; git add tests/check.sh; git -c user.name=Test -c user.email=test@example.invalid commit -qm acceptance; fi; git rev-parse HEAD");
                stream(
                    tool_call(
                        "author-check",
                        "Bash",
                        json!({"shell":"sh","command":command}),
                    ),
                    "tool_calls",
                )
            }
            2 => submit_result(
                "test-patch",
                "test_patch",
                json!({"plan_id":plan["report_id"],
                "repositories":[{"repository_id":repo,"base":base,"tip":tool_output(last)}]}),
            ),
            _ => stream(json!({"content":"Authoring finished."}), "stop"),
        }
    } else {
        match step {
            0 => stream(
                tool_call("run-check", "CrpRunTest", json!({"test_id":"content"})),
                "tool_calls",
            ),
            1 => {
                let run: Value = serde_json::from_str(last).unwrap_or_default();
                let pass = run["exit_code"] == 0;
                let verdict = if pass { "PASS" } else { "FAIL" };
                let defects = if pass {
                    json!([])
                } else {
                    json!([{"criterion":"AC-001","test_id":"content",
                    "location":"file.txt","reproduction":"sh tests/check.sh","expected":"value=2",
                    "observed":"value=1","evidence_ref":run["receipt_id"]}])
                };
                submit_result(
                    "test-result",
                    "test",
                    json!({"verdict":verdict,"receipts":[{
                    "receipt_id":run["receipt_id"],"result":verdict,"count":1,"quote":pass.then_some("1 content check passed")
                }],"defects":defects}),
                )
            }
            _ => stream(json!({"content":"Verification finished."}), "stop"),
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn cli_trio_repairs_and_delivers_the_exact_tested_commit() {
    use crate::linux_terminal::Terminal;
    use deepseek_code_core::super_agent::ReportKind;
    let f = Fixture::new();
    let context = open(&f.data);
    let router = SessionStore::new(context.db.clone())
        .create(&f.project, "router-model", "fixture")
        .unwrap();
    role::set(&context.db, &router, Role::Router).unwrap();
    let state = Arc::new(MockState {
        router_session: router.clone(),
        tester_spec: Some(f.spec()),
        ..Default::default()
    });
    for key in [
        "integration-hold",
        "finalization-harness",
        "final-harness-r1",
        "harness-r1",
        "review-r0",
    ] {
        state.release(key);
    }
    let (_provider, server) = start_mock(&f, &state).await;
    deepseek_code_core::data_layout::write_config_file(
        f.data.join("config/startup-prompts.json"),
        json!({"trusted_folders":[f.project],"bypass_accepted":true}).to_string(),
    )
    .unwrap();
    deepseek_code_core::data_layout::write_config_file(
        f.data.join("config/settings.json"),
        json!({"superAgent":{"approvals":{"plan":"auto"},"delivery":{"enabled":true}}}).to_string(),
    )
    .unwrap();
    let mut cmd = portable_pty::CommandBuilder::new(env!("CARGO_BIN_EXE_dcl"));
    cmd.cwd(&f.project);
    cmd.args([
        "--role",
        "router",
        "--resume",
        &router,
        "--data-dir",
        f.data.to_str().unwrap(),
        "--permission-mode",
        "bypass",
    ]);
    cmd.env("TERM", "xterm-256color");
    cmd.env("DEEPSEEK_CODE_CHILD_API_KEY", "fixture-key");
    let mut terminal = Terminal::spawn(cmd);
    let store = TaskStore::from_context(&context);
    let deadline = std::time::Instant::now() + Duration::from_secs(100);
    let mut prompted = false;
    let mut last_stage = String::new();
    let task = loop {
        terminal.pump(true);
        if !prompted && String::from_utf8_lossy(&terminal.transcript).contains("❯") {
            terminal.send(b"\x1b[200~Create the specified acceptance task.\x1b[201~");
            terminal.wait_output(b"Create the specified acceptance task.",true).await;
            terminal.send(b"\r");
            prompted = true;
        } else if prompted && !store.list_tasks(&router, None).unwrap().is_empty() {
            terminal.send(b"\x1b[200~/role\x1b[201~");
            tokio::time::sleep(Duration::from_millis(65)).await;
            terminal.send(b"\r");
        }
        if let Some(task) = store.list_tasks(&router, None).unwrap().pop() {
            let stage = format!(
                "{:?} {:?} round {}",
                task.phase, task.status, task.review_round
            );
            if stage != last_stage {
                eprintln!("{stage}");
                last_stage = stage.clone();
            }
            if task.status == Status::Completed {
                break task;
            }
            if task.status == Status::Blocked || std::time::Instant::now() > deadline {
                let requests = state.requests.lock().unwrap();
                for r in requests.iter().rev().take(8).rev() {
                    eprintln!("{} {} {}", r["role"], r["step"], r["last_tool_result"]);
                }
                panic!(
                    "Task failed to advance: {stage}, {:?}",
                    store.events(&task.task_id).unwrap().last()
                );
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Router prompt={prompted}, PTY {}",
            String::from_utf8_lossy(&terminal.transcript)
                .chars()
                .rev()
                .take(1500)
                .collect::<String>()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    state.assert_clean();
    let reports = store.reports(&task.task_id).unwrap();
    let tests: Vec<_> = reports
        .iter()
        .filter(|r| r.kind == ReportKind::Test)
        .collect();
    for r in &tests {
        eprintln!(
            "Tester round {} {} {} {} {}",
            r.round,
            r.body["stage"],
            r.body["verdict"],
            r.body["tested_versions"],
            r.body["acceptance_results"]
        );
    }
    assert_eq!(
        tests
            .iter()
            .map(|r| r.body["verdict"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["FAIL", "PASS", "PASS"]
    );
    assert_ne!(
        tests[1].body["tested_versions"],
        tests[2].body["tested_versions"]
    );
    let delivered = git(&f.repo, &["rev-parse", "develop"]);
    assert_eq!(
        tests[2].body["tested_versions"][0]["tested_commit_sha"],
        delivered.trim()
    );
    assert!(git(&f.repo, &["show", "develop:tests/check.sh"]).contains("grep -qx value=2"));
    let repairs = state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| {
            r["role"] == "coder"
                && r["step"] == 0
                && r["prompt"].as_str().unwrap().contains("requested changes")
        })
        .count();
    assert_eq!(repairs, 1);
    assert_eq!(task.review_round, 1);
    server.abort();
}
