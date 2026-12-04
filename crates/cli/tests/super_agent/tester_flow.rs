//! Local provider responses for a complete independent acceptance-test cycle.
use super::*;
#[cfg(target_os = "linux")]
use deepseek_code_core::db::session_store::WorkerDirectory;

pub(crate) fn response(prompt: &str, step: usize, results: &[String]) -> String {
    member_response(&MockState::default(), prompt, step, results)
}

pub(super) fn member_response(
    state: &MockState,
    prompt: &str,
    step: usize,
    results: &[String],
) -> String {
    let last = results.last().map(String::as_str).unwrap_or_default();
    let two_criteria = state
        .tester_spec
        .as_ref()
        .is_some_and(|s| s.acceptance_criteria.len() == 2);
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
        let mut step = step;
        let mut cleanup = "";
        if state.reject_submission && !state.released("bad-patch-refused") && step > 0 {
            let path = plan["checkouts"][repo]
                .as_str()
                .unwrap()
                .replace('\'', "'\\''");
            match step {
                1 => {
                    return stream(
                        tool_call(
                            "product-edit",
                            "Bash",
                            json!({"shell":"sh","command":format!("cd '{path}' && echo out-of-scope > file.txt && git -c user.name=Fixture -c user.email=fixture@example.invalid commit -qam out-of-scope && git rev-parse HEAD")}),
                        ),
                        "tool_calls",
                    )
                }
                2 => {
                    return submit(
                        "product-patch",
                        "test_patch",
                        json!({"plan_id":plan["report_id"],"repositories":[{"repository_id":repo,"base":base,"tip":tool_output(last)}]}),
                    )
                }
                3 => {
                    assert!(last.contains("Commit only allowed test files"), "{last}");
                    state.release("bad-patch-refused");
                    cleanup = "git reset --hard -q HEAD^;";
                }
                _ => unreachable!(),
            }
        }
        if state.reject_submission
            && results
                .iter()
                .rev()
                .take(step)
                .any(|s| s.contains("Commit only allowed test files"))
        {
            step -= 2;
        }
        match step {
            0 => {
                let mut checks = vec![
                    json!({"criterion":"AC-001","test_id":"content","target":repo,"command":"sh tests/check.sh","assertion":"file.txt contains value=2"}),
                ];
                if two_criteria {
                    checks.push(json!({"criterion":"AC-002","test_id":"lines","target":repo,"command":"test $(wc -l < file.txt) -eq 1 && echo single-line check passed","assertion":"file.txt contains exactly one line"}));
                }
                submit("test-plan", "test_plan", json!({"checks":checks}))
            }
            1 if plan["checkouts"][repo].is_string() => {
                let path = plan["checkouts"][repo]
                    .as_str()
                    .unwrap()
                    .replace('\'', "'\\''");
                let command = format!("set -e; cd '{path}'; {cleanup} if ! test -f tests/check.sh; then mkdir -p tests; printf '%s\\n' 'set -eu' 'if ! grep -qx value=2 file.txt; then cat file.txt; exit 1; fi' 'echo 1 content check passed' > tests/check.sh; git add tests/check.sh; git -c user.name=Test -c user.email=test@example.invalid commit -qm acceptance; fi; git rev-parse HEAD");
                stream(
                    tool_call(
                        "author-check",
                        "Bash",
                        json!({"shell":"sh","command":command}),
                    ),
                    "tool_calls",
                )
            }
            2 => submit(
                "test-patch",
                "test_patch",
                json!({"plan_id":plan["report_id"],
                "repositories":[{"repository_id":repo,"base":base,"tip":tool_output(last)}]}),
            ),
            _ => stream(json!({"content":"Authoring finished."}), "stop"),
        }
    } else {
        if state.reject_submission {
            // An earlier successful run belongs to the submission candidate. The final job must reject it.
            let requests = state.requests.lock().unwrap();
            let previous = requests
                .iter()
                .filter(|r| r["role"] == "tester" && r["step"] == 1)
                .filter_map(|r| serde_json::from_str::<Value>(r["last_tool_result"].as_str()?).ok())
                .find(|run| {
                    run["exit_code"] == 0
                        && !prompt
                            .contains(run["versions"][0]["tested_commit_sha"].as_str().unwrap())
                });
            if let Some(old) = previous {
                if step == 0 {
                    return submit(
                        "stale-pass",
                        "test",
                        json!({"verdict":"PASS","receipts":[{"receipt_id":old["receipt_id"],"result":"PASS","count":1,"quote":"1 content check passed"}],"defects":[]}),
                    );
                }
                assert!(last.contains("Use receipts from this Tester job"), "{last}");
                state.release("stale-pass-refused");
                return stream(json!({"content":"Stale evidence refused."}), "stop");
            }
        }
        match step {
            0 => stream(
                tool_call("run-check", "CrpRunTest", json!({"test_id":"content"})),
                "tool_calls",
            ),
            1 if two_criteria => stream(
                tool_call("line-count", "CrpRunTest", json!({"test_id":"lines"})),
                "tool_calls",
            ),
            n if n == 1 + usize::from(two_criteria) => {
                let runs: Vec<Value> = results
                    .iter()
                    .rev()
                    .take(n)
                    .map(|s| serde_json::from_str(s).unwrap())
                    .collect();
                let run = runs.last().unwrap();
                let pass = run["exit_code"] == 0;
                let verdict = if pass { "PASS" } else { "FAIL" };
                let defects = if pass {
                    json!([])
                } else {
                    json!([{"criterion":"AC-001","test_id":"content",
                    "location":"file.txt","reproduction":"sh tests/check.sh","expected":"value=2",
                    "observed":run["excerpt"].as_str().unwrap_or_default().trim(),"evidence_ref":run["receipt_id"]}])
                };
                submit(
                    "test-result",
                    "test",
                    json!({"verdict":verdict,"receipts":runs.iter().map(|r| {
                        let pass = r["exit_code"] == 0;
                        json!({"receipt_id":r["receipt_id"],"result":if pass {"PASS"} else {"FAIL"},"count":1,"quote":pass.then_some(if r["test_id"] == "content" {"1 content check passed"} else {"single-line check passed"})})
                    }).collect::<Vec<_>>(),"defects":defects}),
                )
            }
            _ => stream(json!({"content":"Verification finished."}), "stop"),
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn cli_trio_repairs_and_delivers_the_exact_tested_commit() {
    cli_test_cycle(Cycle::Repair).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn cli_repeated_test_failure_blocks_at_the_repair_limit() {
    cli_test_cycle(Cycle::Cap).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn physical_ctrl_c_before_and_during_tester_launch() {
    cli_test_cycle(Cycle::Interrupt).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn cli_reopen_rejects_stale_or_out_of_scope_tester_submission() {
    cli_test_cycle(Cycle::Reopen).await;
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cycle {
    Repair,
    Cap,
    Interrupt,
    Reopen,
}

#[cfg(target_os = "linux")]
async fn cli_test_cycle(cycle: Cycle) {
    let repeat_defect = cycle == Cycle::Cap;
    let interrupt_tester = cycle == Cycle::Interrupt;
    use crate::linux_terminal::Terminal;
    use deepseek_code_core::super_agent::ReportKind;
    let f = Fixture::new();
    let context = open(&f.data);
    let router = SessionStore::new(context.db.clone())
        .create(&f.project, "router-model", "fixture")
        .unwrap();
    role::set(&context.db, &router, Role::Router).unwrap();
    let mut spec = f.spec();
    if cycle == Cycle::Repair {
        spec.acceptance_criteria
            .push(deepseek_code_core::super_agent::AcceptanceCriterion {
                id: "AC-002".into(),
                description: "file.txt contains exactly one line".into(),
            });
    }
    let state = Arc::new(MockState {
        router_session: router.clone(),
        tester_spec: Some(spec),
        repeat_defect,
        interrupt_tester,
        reject_submission: cycle == Cycle::Reopen,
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
        json!({"superAgent":{"approvals":{"plan":"auto"},"delivery":{"enabled":true},"review":{"maxRounds":1}}}).to_string(),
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
    let mut terminal = Terminal::spawn(cmd.clone());
    let store = TaskStore::from_context(&context);
    let initial_target = git(&f.repo, &["rev-parse", "develop"]);
    let deadline = std::time::Instant::now() + Duration::from_secs(240);
    let mut prompted = false;
    let mut last_stage = String::new();
    let mut barriers = ["before-tester", "running-tester"].into_iter().peekable();
    let task = loop {
        terminal.pump(true);
        if !prompted && String::from_utf8_lossy(&terminal.transcript).contains("❯") {
            terminal.send(b"\x1b[200~Create the specified acceptance task.\x1b[201~");
            terminal
                .wait_output(b"Create the specified acceptance task.", true)
                .await;
            let offset = terminal.transcript.len();
            terminal.send(b"\r");
            if interrupt_tester {
                wait_for_next_editor(&mut terminal, offset, b"\x1b[?1049l").await;
            }
            prompted = true;
        } else if prompted && !store.list_tasks(&router, None).unwrap().is_empty() {
            if cycle == Cycle::Reopen
                && state.released("ready-to-reopen")
                && !state.released("reopened")
            {
                let original = store.list_tasks(&router, None).unwrap().pop().unwrap();
                assert!(store
                    .reports(&original.task_id)
                    .unwrap()
                    .iter()
                    .any(|r| r.kind == ReportKind::TestPlan));
                drop(terminal);
                terminal = Terminal::spawn(cmd.clone());
                terminal.wait_output("❯".as_bytes(), true).await;
                assert_eq!(
                    TaskStore::from_context(&open(&f.data))
                        .get_task(&original.task_id)
                        .unwrap()
                        .unwrap()
                        .tester,
                    original.tester
                );
                state.release("reopened");
            }
            if interrupt_tester {
                if let Some(&key) = barriers
                    .peek()
                    .filter(|key| state.released(&format!("entered-{key}")))
                {
                    let foreground = format!("interrupt-{key}");
                    submit_when_idle(&mut terminal, &format!("Hold foreground {foreground}")).await;
                    while !state.released(&format!("entered-{foreground}")) {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "Router did not reach {foreground}"
                        );
                        terminal.pump(true);
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                    let jobs = || {
                        deepseek_code_core::services::background_sessions::owned_jobs(
                            &f.data, &router,
                        )
                        .unwrap()
                        .into_iter()
                        .map(|job| job.id)
                        .collect::<std::collections::BTreeSet<_>>()
                    };
                    let before = jobs();
                    let task = store.list_tasks(&router, None).unwrap().pop().unwrap();
                    assert_eq!(task.tester.session_id.is_some(), key == "running-tester");
                    let member = if key == "before-tester" {
                        task.coder
                    } else {
                        task.tester
                    };
                    let session_id = member.session_id.unwrap();
                    let offset = terminal.transcript.len();
                    terminal.send(b"\x03");
                    terminal.wait_output_since(offset, b"nterrupt", true).await;
                    state.release(&foreground);
                    wait_for_next_editor(&mut terminal, offset, b"\x1b[?1049l").await;
                    state.release(key);
                    loop {
                        terminal.pump(true);
                        assert_eq!(jobs(), before, "a job launched after Ctrl+C at {key}");
                        if deepseek_code_core::services::background_sessions::owned_jobs(
                            &f.data, &router,
                        )
                        .unwrap()
                        .iter()
                        .any(|j| {
                            j.session_id == session_id
                                && j.finished_ms.is_some()
                                && j.status == "completed"
                                && Some(&j.id)
                                    == context
                                        .db
                                        .child_owner(&session_id)
                                        .unwrap()
                                        .and_then(|o| o.job_id)
                                        .as_ref()
                        }) {
                            break;
                        }
                        assert!(std::time::Instant::now() < deadline);
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    for _ in 0..8 {
                        terminal.pump(true);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        assert_eq!(jobs(), before, "new member before explicit input at {key}");
                    }
                    eprintln!("Physical Ctrl+C at {key}: held {} member jobs through exit; resuming with /role",before.len());
                    barriers.next();
                }
            }
            if interrupt_tester {
                let offset = terminal.transcript.len();
                submit_when_idle(&mut terminal, "/role").await;
                wait_for_next_editor(&mut terminal, offset, b"Role: router.").await;
            } else {
                terminal.send(b"\x1b[200~/role\x1b[201~");
                tokio::time::sleep(Duration::from_millis(65)).await;
                terminal.send(b"\r");
            }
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
            if task.status == Status::Completed
                && task.cleanup_status == deepseek_code_core::super_agent::CleanupStatus::Completed
            {
                break task;
            }
            if cycle == Cycle::Reopen && state.released("stale-pass-refused") {
                assert!(state.released("reopened") && state.released("bad-patch-refused"));
                let reports = store.reports(&task.task_id).unwrap();
                assert!(!reports
                    .iter()
                    .any(|r| r.kind == ReportKind::Test && r.body["stage"] == "FINAL_DELIVERY"));
                assert_ne!(task.status, Status::Completed);
                assert_eq!(git(&f.repo, &["rev-parse", "develop"]), initial_target);
                state.assert_clean();
                server.abort();
                return;
            }
            if repeat_defect && task.status == Status::Blocked {
                let events = store.events(&task.task_id).unwrap();
                let decision = events
                    .iter()
                    .rev()
                    .find(|e| e.event_type == EventType::ReviewCompleted)
                    .unwrap();
                assert!(
                    decision.payload["reason"]
                        .as_str()
                        .unwrap()
                        .contains("Repair limit reached"),
                    "{decision:?}"
                );
                assert_eq!(task.review_round, 2);
                assert!(task.reviewer.session_id.is_none());
                assert_eq!(
                    store
                        .reports(&task.task_id)
                        .unwrap()
                        .iter()
                        .filter(|r| r.kind == ReportKind::Test && r.body["verdict"] == "FAIL")
                        .count(),
                    2
                );
                assert_eq!(initial_target, git(&f.repo, &["rev-parse", "develop"]));
                state.assert_clean();
                server.abort();
                return;
            }
            if task.status == Status::Blocked || std::time::Instant::now() > deadline {
                let requests = state.requests.lock().unwrap();
                for r in requests.iter().rev().take(8).rev() {
                    eprintln!("{} {} {}", r["role"], r["step"], r["last_tool_result"]);
                }
                panic!(
                    "Task failed to advance: {stage}, {:?}",
                    (
                        store.events(&task.task_id).unwrap().last(),
                        context
                            .db
                            .task_state::<String>(&format!(
                                "super-agent.cleanup-pending.{}",
                                task.task_id
                            ))
                            .unwrap()
                    )
                );
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Router prompt={prompted}, PTY {}",
            String::from_utf8_lossy(
                &terminal.transcript[terminal.transcript.len().saturating_sub(2000)..]
            )
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    if interrupt_tester {
        assert!(barriers.next().is_none());
    }
    state.assert_clean();
    let directory = f.data.join("tasks/super-agent").join(&task.task_id);
    assert!(!directory.join("tester-author").exists());
    assert!(!directory.join("tester-verify").exists());
    let children = [&task.tester, &task.coder, &task.reviewer];
    assert_eq!(
        children
            .iter()
            .map(|m| m.session_id.as_deref().unwrap())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );
    for member in children {
        context
            .db
            .open_session(member.session_id.as_ref().unwrap())
            .unwrap();
    }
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
    let events = store.events(&task.task_id).unwrap();
    for ty in [EventType::TaskCompleted, EventType::IntegrationCompleted] {
        assert_eq!(
            events
                .iter()
                .filter(|e| e.event_type == ty && e.processed)
                .count(),
            1
        );
    }
    assert!(reports.iter().any(|r| r.kind == ReportKind::Review
        && r.body["stage"] == "FINAL_DELIVERY"
        && r.body["verdict"] == "APPROVED"
        && r.body["reviewed_versions"][0]["commit"] == delivered.trim()));
    if cycle == Cycle::Repair {
        assert_eq!(
            tests[2].body["acceptance_results"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let requests = state.requests.lock().unwrap();
        let roles = requests
            .iter()
            .filter(|r| r["step"] == 0)
            .filter_map(|r| r["role"].as_str())
            .collect::<Vec<_>>();
        for role in ["router", "coder", "tester", "reviewer"] {
            assert!(
                requests
                    .iter()
                    .filter(|r| r["role"] == role)
                    .all(|r| r["model"] == "router-model"),
                "wrong model for {role}"
            );
        }
        let first = |role| roles.iter().position(|s| *s == role).unwrap();
        assert!(
            first("router") < first("coder")
                && first("coder") < first("tester")
                && first("tester") < first("reviewer")
        );
    }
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
    drop(terminal);
    if !interrupt_tester {
        for width in [100, 60] {
            check_task_screen(
                cmd.clone(),
                width,
                &task.task_id,
                &delivered,
                &tests[2].body,
            )
            .await;
        }
    }
    server.abort();
}

// The working editor can paint the same empty prompt as the idle editor. Wait for
// handoff and the next bracketed-paste enable before submitting the next action.
#[cfg(target_os = "linux")]
async fn wait_for_next_editor(
    tty: &mut crate::linux_terminal::Terminal,
    offset: usize,
    boundary: &[u8],
) {
    tty.wait_output_since(offset, boundary, true).await;
    let end = tty.transcript[offset..]
        .windows(boundary.len())
        .position(|w| w == boundary)
        .unwrap()
        + offset
        + boundary.len();
    tty.wait_output_since(end, b"\x1b[?2004h", true).await;
}

#[cfg(target_os = "linux")]
async fn submit_when_idle(tty: &mut crate::linux_terminal::Terminal, line: &str) {
    let offset = tty.transcript.len();
    tty.send(format!("\x1b[200~{line}\x1b[201~").as_bytes());
    tty.wait_output_since(offset, format!("❯ {line}").as_bytes(), true)
        .await;
    tty.send(b"\r");
}

#[cfg(target_os = "linux")]
async fn check_task_screen(
    cmd: portable_pty::CommandBuilder,
    cols: u16,
    task: &str,
    delivered: &str,
    report: &Value,
) {
    let mut tty = crate::linux_terminal::Terminal::spawn_at(cmd, 40, cols);
    tty.wait_output(b" | (", true).await;
    tty.send(b"\x1b[200~/tasks\x1b[201~");
    tty.wait_output("❯ /tasks".as_bytes(), true).await;
    tty.send(b"\r");
    tty.wait_output(b"Earlier in this session", true).await;
    tty.send(b"\x1b[B");
    tokio::time::sleep(Duration::from_millis(70)).await;
    tty.send(b"\r");
    let mut vt = vt100::Parser::new(40, cols, 0);
    let mut read = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        tty.pump(true);
        vt.process(&tty.transcript[read..]);
        read = tty.transcript.len();
        let screen = vt.screen().contents();
        let detail = screen
            .rsplit_once("Super Agent task")
            .map(|(_, detail)| detail)
            .unwrap_or("");
        let joined = detail.split_whitespace().collect::<String>();
        if detail.contains("1 content check passed") && joined.contains(".log") {
            for row in report["acceptance_results"].as_array().unwrap() {
                let check = &row["tests"][0];
                let path = check["log_path"].as_str().unwrap();
                let quote = check["quote"].as_str().unwrap();
                assert!(
                    joined.contains(path) && detail.contains(quote),
                    "Missing {} evidence at {cols}: {detail}",
                    row["criterion"]
                );
                assert!(std::fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .any(|l| l.trim() == quote));
            }
            for field in [
                task,
                "Coder",
                "Reviewer",
                "Tester",
                "FINAL_DELIVERY",
                "PASS",
                delivered.trim(),
            ] {
                assert!(
                    joined.contains(field),
                    "Missing {field} at {cols}: {screen}"
                );
            }
            eprintln!("Task detail at {cols} columns:\n{screen}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Task detail at {cols}: {screen}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
