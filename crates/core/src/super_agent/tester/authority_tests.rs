use super::*;
use crate::db::session_store::{TaskState, WorkerDirectory};
use crate::native_engine::child_session::ChildOwnership;
use crate::services::background_sessions::{self, Job, JobOwners};
use crate::super_agent::crp::{self, ToolRuntime};
use assignment::{Assignment, Scope};

struct Turn {
    f: Fixture,
    runtime: ToolRuntime,
    job: Job,
    binding: Assignment,
}
impl Turn {
    fn new(turn: TesterTurn) -> Result<Self> {
        Self::on(Fixture::new(0, true)?, turn)
    }
    fn on(f: Fixture, turn: TesterTurn) -> Result<Self> {
        let db = f.store.db().clone();
        db.task_write("set test phase", |tx| {
            tx.execute("UPDATE deepseek_code_sa_tasks SET phase='IMPLEMENTING',status='RUNNING' WHERE task_id=?1",[&f.task])?;
            Ok(())
        })?;
        let task = f.record()?;
        let session = task.tester.session_id.clone().unwrap();
        let runtime = ToolRuntime {
            db: db.clone(),
            data_dir: f.store.data_dir().into(),
            session_id: session.clone(),
        };
        let job: Job = serde_json::from_value(
            json!({"id":uuid::Uuid::new_v4(),"session_id":session,"parent_session_id":task.router_session_id,
            "title":"author","status":"running","started_ms":0,"heartbeat_ms":0,"launched":true}),
        )?;
        let pair = db.worker_pair(&task.router_session_id, &session)?;
        db.save_child_owner(
            &pair,
            &ChildOwnership {
                parent_session_id: task.router_session_id.clone(),
                agent_type: "general".into(),
                description: "Tester".into(),
                mode: "background".into(),
                status: "running".into(),
                job_id: Some(job.id.clone()),
                created_at: String::new(),
                updated_at: String::new(),
                last_error: None,
            },
        )?;
        fs::create_dir_all(background_sessions::directory(f.store.data_dir(), &job.id)?)?;
        JobOwners::publish(f.store.data_dir(), &job)?;
        let binding = Assignment {
            scope: Scope::new(&task, turn)?,
            session,
            incarnation: pair.child_incarnation().into(),
            job: job.id.parse()?,
        };
        db.reserve_task_state(&format!("tester.turn.{}", job.id), binding.clone())?;
        assignment::authorize_job(&runtime, &job)?;
        Ok(Self {
            f,
            runtime,
            job,
            binding,
        })
    }

    fn submit(&self, input: Value) -> Result<Value> {
        let (task, b) = assignment::authorize_job(&self.runtime, &self.job)?;
        submission::submit_bound(&self.runtime, &task, &b, input, "example")
    }
    fn validate(&self, input: &Value) -> Result<()> {
        crate::structured_output::validate_result(
            &schema::definitions(&self.binding.scope.turn)[0].input_schema,
            &input.to_string(),
        )?;
        Ok(())
    }
}

pub(in crate::super_agent) fn authority_matrix() -> Result<()> {
    let t = Turn::new(TesterTurn::Author)?;
    let db = &t.runtime.db;
    let task = t.f.record()?;
    let generic = db.create("generic", Default::default())?;
    let reviewer = db.create("reviewer", Default::default())?;
    let router = db.open_session(&task.router_session_id)?;
    let other_task =
        t.f.store
            .create_task(router.id(), task.spec.clone(), "another-task")?;
    let other = db.create("other-tester", Default::default())?;
    for (member, role, task_id) in [
        (&reviewer, MemberRole::Reviewer, &task.task_id),
        (&other, MemberRole::Tester, &other_task.task_id),
    ] {
        db.task_write("own test member", |tx| {
            tx.execute(
                "INSERT INTO deepseek_code_child_owners VALUES(?1,?2,'{}')",
                [member.incarnation(), router.incarnation()],
            )?;
            Ok(())
        })?;
        t.f.store
            .bind_member(task_id, role, member.id(), member.incarnation())?;
    }
    let nested = db.create("nested", Default::default())?;
    db.task_write("own nested worker", |tx| {
        tx.execute(
            "INSERT INTO deepseek_code_child_owners VALUES(?1,?2,'{}')",
            [nested.incarnation(), &t.binding.incarnation],
        )?;
        Ok(())
    })?;
    for session in [
        generic.id(),
        task.coder.session_id.as_deref().unwrap(),
        reviewer.id(),
        other.id(),
        nested.id(),
        router.id(),
    ] {
        let runtime = ToolRuntime {
            session_id: session.into(),
            ..t.runtime.clone()
        };
        assert!(
            assignment::authorize_job(&runtime, &t.job).is_err(),
            "{session}"
        );
        for kind in ["test_plan", "test_patch", "test"] {
            assert!(crp::execute(&runtime,"CrpSubmit",json!({"kind":kind,"task_id":task.task_id,"session_id":t.binding.session,"payload":{}}),"forged").is_err());
        }
        assert!(crp::execute(
            &runtime,
            "CrpRunTest",
            json!({"test_id":"fake","job":t.job.id}),
            "forged"
        )
        .is_err());
    }
    // A nested process with the same transcript has no native worker control channel.
    assert!(assignment::authority(&t.runtime).is_err());
    let mut stopped = t.job.clone();
    stopped.status = "completed".into();
    assert!(assignment::authorize_job(&t.runtime, &stopped).is_err());
    let wrong = json!({"kind":"test","payload":{"verdict":"PASS","receipts":[]}});
    assert!(format!("{:#}", t.submit(wrong).unwrap_err()).contains("during verification"));
    let mut stale = t.binding.clone();
    stale.incarnation = uuid::Uuid::new_v4().to_string();
    db.save_task_state(&format!("tester.turn.{}", t.job.id), &stale)?;
    assert!(assignment::authorize_job(&t.runtime, &t.job).is_err());
    db.save_task_state(&format!("tester.turn.{}", t.job.id), &t.binding)?;
    db.task_write("advance test candidate", |tx| {
        tx.execute(
            "UPDATE deepseek_code_sa_tasks SET review_round=review_round+1 WHERE task_id=?1",
            [&task.task_id],
        )?;
        Ok(())
    })?;
    assert!(assignment::authorize_job(&t.runtime, &t.job).is_err());
    assert!(t.f.store.reports(&task.task_id)?.is_empty());
    db.task_write("restore fixture round", |tx| {
        tx.execute(
            "UPDATE deepseek_code_sa_tasks SET review_round=?2 WHERE task_id=?1",
            rusqlite::params![task.task_id, task.review_round],
        )?;
        Ok(())
    })?;
    let old = db.open_session(&t.binding.session)?;
    old.delete()?;
    let replacement = db.create(&t.binding.session, Default::default())?;
    assert_ne!(old.incarnation(), replacement.incarnation());
    assert!(assignment::authorize_job(&t.runtime, &t.job).is_err());
    Ok(())
}

#[test]
fn test_plan_schema_and_corrections() -> Result<()> {
    let t = Turn::new(TesterTurn::Author)?;
    let target = t.f.record()?.non_git_targets[0].path.clone();
    let mut plan = json!({"kind":"test_plan","payload":{"checks":[{"criterion":"AC","test_id":"smoke","target":target,"command":"go test -v","assertion":"passes"}]}});
    t.validate(&plan)?;
    let mut absolute = plan.clone();
    let path = t.f.record()?.non_git_targets[0]
        .path
        .join("tests/existing.py");
    absolute["payload"]["checks"][0]["command"] = json!(format!("pytest '{}'", path.display()));
    assert!(format!("{:#}", t.submit(absolute).unwrap_err())
        .contains("relative to the repository root"));
    assert!(t.submit(plan.clone()).is_ok());
    plan["payload"]["checks"][0]["criterion"] = json!("unknown");
    assert!(format!("{:#}", t.submit(plan.clone()).unwrap_err())
        .contains("criterion ID from the Task Specification"));
    plan["payload"]["checks"][0]
        .as_object_mut()
        .unwrap()
        .remove("command");
    assert!(t.validate(&plan).is_err());
    assert!(format!("{:#}", t.submit(plan).unwrap_err()).contains("command"));
    Ok(())
}
#[test]
fn test_patch_schema_and_corrections() -> Result<()> {
    let t = Turn::new(TesterTurn::Author)?;
    let mut patch = json!({"kind":"test_patch","payload":{"plan_id":"wrong","repositories":[]}});
    t.validate(&patch)?;
    assert!(format!("{:#}", t.submit(patch.clone()).unwrap_err())
        .contains("test_plan report_id from this task"));
    patch["payload"]["repositories"] = json!([{"repository_id":"r","tip":"bad"}]);
    assert!(t.validate(&patch).is_err());
    assert!(format!("{:#}", t.submit(patch).unwrap_err()).contains("base"));
    Ok(())
}
#[test]
fn test_report_schema_and_corrections() -> Result<()> {
    let t = Turn::new(TesterTurn::RunSubmission {
        plan_id: "plan".into(),
        patch_id: "patch".into(),
    })?;
    let mut report = json!({"kind":"test","payload":{"verdict":"PASS","receipts":[{"receipt_id":uuid::Uuid::new_v4(),"result":"PASS","count":1,"quote":"checked"}]}});
    t.validate(&report)?;
    assert!(format!("{:#}", t.submit(report.clone()).unwrap_err())
        .contains("receipt ID returned by CrpRunTest"));
    report["payload"]["verdict"] = json!("OK");
    assert!(t.validate(&report).is_err());
    assert!(format!("{:#}", t.submit(report).unwrap_err()).contains("verdict"));
    Ok(())
}

#[tokio::test]
async fn snapshot_patch_runs_only_its_versioned_sources() -> Result<()> {
    let t = Turn::new(TesterTurn::Author)?;
    let task = t.f.record()?;
    let target = &task.non_git_targets[0].path;
    let plan=t.submit(json!({"kind":"test_plan","payload":{"checks":[{
        "criterion":"AC","test_id":"contents","target":target,"command":script("cat tests/extra.py","Get-Content tests/extra.py"),"assertion":"reads new test source"
    }]}}))?;
    let patch = |name: &str| json!({"kind":"test_patch","payload":{"plan_id":plan["report_id"],"repositories":[],"snapshot_files":[{"target":target,"path":name,"content":"matched\n"}]}});
    for bad in ["expected.txt", "tests/existing.py", "../tests/escape.txt"] {
        let error =
            submission::submit_bound(&t.runtime, &task, &t.binding, patch(bad), "bad-patch")
                .unwrap_err();
        assert!(format!("{error:#}").contains("path"), "{bad}: {error:#}");
    }
    let mut request = patch("tests/extra.py");
    request["payload"]["snapshot_files"]
        .as_array_mut()
        .unwrap()
        .push(json!({"target":target,"path":"tests/fixtures/blob","base64":true,"content":"AP8="}));
    t.validate(&request)?;
    let accepted = submission::submit_bound(&t.runtime, &task, &t.binding, request, "new-patch")?;
    let body =
        t.f.store
            .reports(&task.task_id)?
            .into_iter()
            .find(|r| r.report_id == accepted["report_id"])
            .unwrap()
            .body;
    let files = serde_json::from_value(body["snapshot_files"][target.to_str().unwrap()].clone())?;
    let mut c = check(
        &task,
        &script("cat tests/extra.py", "Get-Content tests/extra.py"),
    );
    c.snapshot_files = files;
    let artifact = runner::artifacts(t.f.store.data_dir(), &task).join(format!(
        "test-source-{}",
        c.snapshot_files["tests/fixtures/blob"]
    ));
    assert_eq!(fs::read(artifact)?, [0, 255]);
    let mut e = engine(&t.f, crate::permissions::rules::PermissionAction::Allow)?;
    let r = run(&t.f, &mut e, &c, Duration::from_secs(15)).await?;
    assert_eq!(r.outcome, RunOutcome::ExitedZero, "{r:?}");
    assert_eq!(fs::read_to_string(&r.log_path)?.trim(), "matched");
    assert!(!target.join("tests/extra.py").exists());
    let path =
        t.f.store
            .data_dir()
            .join("tasks/super-agent")
            .join(&task.task_id)
            .join("artifacts")
            .join(format!(
                "test-source-{}",
                c.snapshot_files["tests/extra.py"]
            ));
    fs::write(path, "changed")?;
    assert!(run(&t.f, &mut e, &c, Duration::from_secs(15))
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn exit_quote_count_table() -> Result<()> {
    let f = Fixture::new(0, true)?;
    let task = f.record()?;
    let mut executor = engine(&f, crate::permissions::rules::PermissionAction::Allow)?;
    let command = script("printf '  exercised A  \\r\\n'", "'  exercised A  '");
    let failure = script("echo 'exercised A'; exit 4", "'exercised A'; exit 4");
    let pipeline = script(
        "(echo 'exercised A'; exit 7) | cat",
        "cmd /c 'echo exercised A & exit /b 7' | Write-Output",
    );
    for (i, (cmd, exit, quote, count, valid)) in [
        (&command, 0, Some(" exercised A "), 1, true),
        (&command, 0, None, 1, false),
        (&command, 0, Some("  "), 1, false),
        (&command, 0, Some("exercised"), 1, false),
        (&command, 0, Some("exercised A"), 0, false),
        (&failure, 4, Some("exercised A"), 1, false),
        (&pipeline, 7, Some("exercised A"), 1, false),
    ]
    .into_iter()
    .enumerate()
    {
        let r = run(
            &f,
            &mut executor,
            &check(&task, cmd),
            Duration::from_secs(20),
        )
        .await?;
        assert_eq!(r.exit_code, Some(exit), "{r:?}");
        let mut body = report(&task, &r);
        body["verdict"] = json!("PASS");
        body["defects"] = json!([]);
        let test = &mut body["acceptance_results"][0]["tests"][0];
        test["result"] = json!("PASS");
        test["count"] = json!(count);
        test["quote"] = json!(quote);
        let saved = f.store.add_report(
            &format!("table-{i}"),
            &f.task,
            ReportKind::Test,
            task.spec_version,
            task.review_round,
            body,
        );
        assert_eq!(saved.is_ok(), valid, "case {i}: {saved:?}");
    }
    Ok(())
}

#[tokio::test]
async fn failed_receipt_explains_a_dependent_check_not_run() -> Result<()> {
    let t = Turn::new(TesterTurn::Author)?;
    let task = t.f.record()?;
    let target = &task.non_git_targets[0].path;
    let row = |id, cmd| json!({"criterion":"AC","test_id":id,"target":target,"command":cmd,"assertion":"succeeds"});
    let command = "echo 'password=fixture-credential'; exit 7";
    let plan = t.submit(json!({"kind":"test_plan","payload":{"checks":[row("pre",command),row("dependent","exit 0")]}}))?;
    let patch = submission::submit_bound(
        &t.runtime,
        &task,
        &t.binding,
        json!({"kind":"test_patch","payload":{"plan_id":plan["report_id"],"repositories":[]}}),
        "patch",
    )?;
    let mut binding = t.binding.clone();
    binding.scope = Scope::new(
        &task,
        TesterTurn::RunSubmission {
            plan_id: plan["report_id"].as_str().unwrap().into(),
            patch_id: patch["report_id"].as_str().unwrap().into(),
        },
    )?;
    t.runtime
        .db
        .save_task_state(&format!("tester.turn.{}", binding.job), &binding)?;
    let checks = submission::plan_checks(&t.f.store, &task, &binding)?;
    reserve_test_plan(&t.f.store, &task.task_id, &checks)?;
    let mut executor = engine(&t.f, crate::permissions::rules::PermissionAction::Allow)?;
    let receipt = run_pinned(
        &t.f.store,
        &mut executor,
        &task.task_id,
        binding.job,
        &checks[0],
        Duration::from_secs(15),
    )
    .await?;
    let response = submission::run_output(&receipt)?;
    assert_eq!(response["exit_code"], 7);
    assert!(response.get("counts").is_none());
    let excerpt = response["excerpt"].as_str().unwrap();
    assert!(
        excerpt.contains("[REDACTED]")
            && !excerpt.contains("fixture-credential")
            && excerpt.chars().count() <= 800,
        "{excerpt}"
    );
    assert!(Path::new(response["log_path"].as_str().unwrap()).is_file());
    let defect = json!({"criterion":"AC","test_id":"pre","location":"fixture","reproduction":"run pre","expected":"exit 0","observed":"exit 7","evidence_ref":receipt.id});
    let mut request = json!({"kind":"test","payload":{"verdict":"FAIL","receipts":[{"receipt_id":receipt.id,"result":"FAIL","count":0}],"defects":[defect],"not_run":[{"test_id":"dependent","reason":"prerequisite failed"}]}});
    submission::submit_bound(&t.runtime, &task, &binding, request.clone(), "fail")?;
    for (id, reason, verdict) in [
        ("dependent", "", "FAIL"),
        ("unknown", "blocked", "FAIL"),
        ("dependent", "blocked", "PASS"),
    ] {
        request["payload"]["not_run"] = json!([{"test_id":id,"reason":reason}]);
        request["payload"]["verdict"] = json!(verdict);
        assert!(
            submission::submit_bound(&t.runtime, &task, &binding, request.clone(), "bad").is_err()
        );
    }
    Ok(())
}

// A current final pair on a real snapshot, including one pinned command and its log.
// Only the worker lifecycle is supplied by the fixture (the launcher has its own tests).
pub(in crate::super_agent) async fn completion_fixture(
    git_repos: usize,
) -> Result<(tempfile::TempDir, TaskStore, TaskRecord)> {
    use crate::super_agent::{launcher::LaunchOperation, store::completion, EventType, NewEvent};
    let t = Turn::on(Fixture::new(git_repos, true)?, TesterTurn::Author)?;
    let f = &t.f;
    let task = f.record()?;
    let db = f.store.db();
    let root = f.store.data_dir();
    let mut snapshot = task.non_git_targets[0].clone();
    snapshot.status = crate::super_agent::NonGitStatus::Completed;
    f.store.save_non_git_target(&snapshot)?;
    // The plan uses the member's selected shell. This native Git invocation works in each shell.
    let cmd = "git -c color.grep=false grep --no-index -h -F -e fixture -- tests/existing.py";
    let plan = t.submit(json!({"kind":"test_plan","payload":{"checks":[{
        "criterion":"AC","test_id":"contents","target":snapshot.path,"command":cmd,
        "assertion":"The snapshot test source contains the expected fixture line"
    }]}}))?;
    let ranges: Vec<_> = task
        .repositories
        .iter()
        .map(|r| json!({"repository_id":r.repository_id,"base":r.base_commit,"tip":r.base_commit}))
        .collect();
    let patch = submission::submit_bound(
        &t.runtime,
        &task,
        &t.binding,
        json!({"kind":"test_patch","payload":{"plan_id":plan["report_id"],"repositories":ranges,"snapshot_files":[]}}),
        "patch",
    )?;
    let event = |ty, key: &str, payload| -> Result<()> {
        f.store.apply_event(
            &f.task,
            NewEvent {
                event_type: ty,
                operation_id: key.into(),
                session_id: None,
                run_id: None,
                causation_id: None,
                payload,
            },
            &Default::default(),
        )?;
        Ok(())
    };
    event(EventType::ImplementationSubmitted, "implement", json!({}))?;
    event(
        EventType::ReviewCompleted,
        "implementation-review",
        json!({"verdict":"APPROVED"}),
    )?;
    if !task.repositories.is_empty() {
        let mut entries = Vec::new();
        for mut repo in task.repositories.clone() {
            identity(&repo.worktree_path)?;
            fs::write(
                repo.worktree_path.join("integrated.txt"),
                "integration change",
            )?;
            let tip = commit(&repo.worktree_path)?;
            repo.reviewed_commit = repo.submitted_commit.clone();
            repo.integrated_commit = Some(tip.clone());
            repo.integration_status = crate::super_agent::IntegrationStatus::Prepared;
            repo.verification_status = crate::super_agent::VerificationStatus::Passed;
            f.store.save_repo(&repo)?;
            entries.push(json!({"repository_id":repo.repository_id,"target_branch":repo.target_branch,"target_ref":format!("refs/heads/{}",repo.target_branch),"baseline_commit":repo.base_commit,
                "reviewed_commit":repo.reviewed_commit,"integrated_commit":tip,"integrated_tree":integration::tree_of(&repo.worktree_path,&tip)?,
                "tree_changed":true,"content_review_reused":false,"reason":"integrated content changed"}));
        }
        event(
            EventType::IntegrationPrepared,
            "prepare",
            json!({"repositories":entries,"tree_changed":true}),
        )?;
    }
    let router = db.open_session("router")?;
    let reviewer = db.create(
        "reviewer",
        crate::db::session_store::CreateOptions {
            workspace_mode: Some("code".into()),
            ..Default::default()
        },
    )?;
    db.task_write("own reviewer", |c| {
        c.execute(
            "INSERT INTO deepseek_code_child_owners VALUES(?1,?2,'{}')",
            [reviewer.incarnation(), router.incarnation()],
        )?;
        Ok(())
    })?;
    f.store.bind_member(
        &f.task,
        MemberRole::Reviewer,
        reviewer.id(),
        reviewer.incarnation(),
    )?;
    let task = f.record()?;
    let mut jobs = Vec::new();
    for role in [MemberRole::Coder, MemberRole::Reviewer, MemberRole::Tester] {
        let id = task.member(role).session_id.as_ref().unwrap();
        crate::runtime::SessionStore::new(db.clone()).append(
            id,
            "user",
            "Run this task member turn",
        )?;
        let member = db.open_session(id)?;
        let job: Job = serde_json::from_value(
            json!({"id":uuid::Uuid::new_v4(),"session_id":id,"parent_session_id":"router","title":"final","status":"completed","started_ms":1,"heartbeat_ms":2,"finished_ms":2,"exit_code":0,"launched":true}),
        )?;
        let dir = background_sessions::directory(root, &job.id)?;
        fs::create_dir_all(&dir)?;
        background_sessions::save(&dir.join("state.json"), &job)?;
        JobOwners::publish(root, &job)?;
        db.save_child_owner(
            &db.worker_pair("router", id)?,
            &ChildOwnership {
                parent_session_id: "router".into(),
                agent_type: "general".into(),
                description: role.as_str().into(),
                mode: "background".into(),
                status: "completed".into(),
                job_id: Some(job.id.clone()),
                created_at: String::new(),
                updated_at: String::new(),
                last_error: None,
            },
        )?;
        db.task_write("register current job",|tx| {
            if role!=MemberRole::Coder {
                let op:LaunchOperation=serde_json::from_value(json!({"operation_id":"fixture","task_id":task.task_id,"role":role.as_str(),"kind":"resume","spec_version":1,"review_round":0,"purpose":"final-delivery","workspace":root,"session_id":id,"job_id":job.id,"prompt":"","model":"","state":"completed","created_at":"","updated_at":""}))?;
                completion::admit_turn(tx,&task,&op)?;
            }
            Ok(())
        })?;
        jobs.push(job);
    }
    let job = &jobs[2];
    let binding = Assignment {
        job: job.id.parse()?,
        scope: Scope::new(
            &task,
            TesterTurn::RunFinal {
                plan_id: plan["report_id"].as_str().unwrap().into(),
                patch_id: patch["report_id"].as_str().unwrap().into(),
            },
        )?,
        ..t.binding
    };
    let checks = submission::plan_checks(&f.store, &task, &binding)?;
    reserve_test_plan(&f.store, &f.task, &checks)?;
    let mut e = engine(f, crate::permissions::rules::PermissionAction::Allow)?;
    let r = run_pinned(
        &f.store,
        &mut e,
        &f.task,
        binding.job,
        &checks[0],
        Duration::from_secs(15),
    )
    .await?;
    assert_eq!(
        r.exit_code,
        Some(0),
        "{}: {}",
        r.executable,
        fs::read_to_string(&r.log_path)?
    );
    submission::submit_bound(
        &t.runtime,
        &task,
        &binding,
        json!({"kind":"test","payload":{"verdict":"PASS","receipts":[{"receipt_id":r.id,"result":"PASS","count":1,"quote":"fixture"}]}}),
        "final-test",
    )?;
    f.store.add_report(
        "implementation",
        &f.task,
        ReportKind::Implementation,
        1,
        0,
        json!({"spec_version":1,"summary":"ran checks"}),
    )?;
    let mut versions: Vec<_> = task
        .repositories
        .iter()
        .map(|r| json!({"repository_id":r.repository_id,"commit":r.integrated_commit}))
        .collect();
    versions.push(json!({"repository_id":crate::super_agent::state::non_git_repository_id(&snapshot.path),"snapshot_ref":snapshot.submission.unwrap().artifact_id}));
    let submissions = json!([
        {"kind":"review","payload":{"stage":"FINAL_DELIVERY","spec_version":1,"round":0,"verdict":"APPROVED","reviewed_versions":versions,"acceptance_results":[{"criterion":"AC","passed":true,"evidence":["verified"]}],"verification":["read snapshot"]}},
        {"kind":"harness","payload":{"stage":"FINAL_DELIVERY","spec_version":1,"round":0,"findings":[]}}
    ]);
    let dir = background_sessions::directory(root, &jobs[1].id)?;
    let mut running = jobs[1].clone();
    running.status = "running".into();
    running.finished_ms = None;
    running.exit_code = None;
    background_sessions::save(&dir.join("state.json"), &running)?;
    background_sessions::save(&dir.join("fixture-submissions.json"), &submissions)?;
    let worker = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "super_agent::store::tests::tester_completion_entry_matrix",
            "--nocapture",
        ])
        .env("DC_TEST_FINAL_REVIEW", root)
        .env(background_sessions::CONTROL_ENV, &dir)
        .output()?;
    ensure!(
        worker.status.success(),
        "Reviewer worker: {} {}",
        String::from_utf8_lossy(&worker.stdout),
        String::from_utf8_lossy(&worker.stderr)
    );
    background_sessions::save(&dir.join("state.json"), &jobs[1])?;
    let submitted = f.store.reports(&f.task)?;
    let review = submitted
        .iter()
        .find(|r| r.kind == ReportKind::Review)
        .context("Missing signed review")?;
    let harness = submitted
        .iter()
        .find(|r| r.kind == ReportKind::Harness)
        .context("Missing signed harness")?;
    f.store.process_pending("router", &Default::default())?;
    event(
        EventType::ReviewCompleted,
        "final-review",
        json!({"verdict":"APPROVED","stage":"FINAL_DELIVERY","review_report_id":review.report_id,"harness_report_id":harness.report_id}),
    )?;
    event(
        EventType::HarnessAnalysisCompleted,
        "final-harness",
        json!({"stage":"FINAL_DELIVERY","report_id":harness.report_id,"review_report_id":review.report_id}),
    )?;
    if !task.repositories.is_empty() {
        use crate::super_agent::delivery::{
            self, DeliveryObservationSource, DeliveryPreflight, RepositoryDeliveryObservation,
        };
        let current = f.record()?;
        let ready = delivery::prepare_delivery(&f.store, &current)?;
        let DeliveryPreflight::Planned(delivery) = ready else {
            anyhow::bail!("prepare fixture delivery: {ready:?}")
        };
        for (r, planned) in current.repositories.iter().zip(&delivery.repositories) {
            ensure!(
                r.repository_id == planned.repository_id,
                "unexpected fixture order"
            );
            git(&r.repo_root, &["merge", "--ff-only", &planned.new_oid])?;
        }
        ensure!(
            delivery::verify_delivery(&current, &delivery)?.complete,
            "fixture delivery failed"
        );
        for planned in &delivery.repositories {
            f.store
                .record_repository_delivery_observed(&RepositoryDeliveryObservation {
                    task_id: f.task.clone(),
                    spec_version: 1,
                    review_round: 0,
                    plan_operation_id: delivery.operation_id.clone(),
                    repository_id: planned.repository_id.clone(),
                    old_oid: planned.old_oid.clone(),
                    new_oid: planned.new_oid.clone(),
                    target_ref: planned.target_ref.clone(),
                    coder_session_id: task.coder.session_id.clone().unwrap(),
                    attempt: planned.attempt,
                    verified: true,
                    source: DeliveryObservationSource::HostVerifiedAlreadyAtTarget,
                    observed_at: "fixture".into(),
                })?;
        }
        let delivered =
            f.store
                .record_delivery_completed(&delivery, "deliver", json!({"complete":true}))?;
        f.store
            .process_event(&delivered.event.event_id, &Default::default())?;
    }
    let task = f.record()?;
    Ok((t.f.root, t.f.store, task))
}
