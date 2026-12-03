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
        let f = Fixture::new(0, true)?;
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
