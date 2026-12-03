use super::*;
use crate::db::session_store::Stores;
use crate::super_agent::{
    discovery::{discover_target, DiscoveryOptions},
    isolation::{prepare_environment, TargetPlan},
    model::{TestStage, TestVerdict},
    review::record_non_git_changes,
    store::TaskDatabase,
    AcceptanceCriterion, MemberRole, ReportKind, TaskSpec, TaskStore,
};
use serde_json::{json, Value};
use std::{fs, sync::Arc, time::Duration};

fn commit(path: &Path) -> Result<String> {
    git(path, &["add", "-A"])?;
    git(path, &["commit", "-qm", "fixture change"])?;
    git(path, &["rev-parse", "HEAD"])
}
fn identity(p: &Path) -> Result<()> {
    git(p, &["config", "--local", "user.name", "Fixture"])?;
    git(
        p,
        &["config", "--local", "user.email", "fixture@example.invalid"],
    )?;
    Ok(())
}
fn source(path: &Path) -> Result<String> {
    fs::create_dir(path)?;
    git(path, &["init", "-q", "--template=", "-b", "main"])?;
    identity(path)?;
    fs::create_dir(path.join("tests"))?;
    fs::write(path.join("product file.rs"), "original product data\n")?;
    fs::write(path.join("tests/existing.py"), "fixture\n")?;
    fs::write(path.join("expected.txt"), "fixture\n")?;
    fs::write(path.join("different.txt"), "different\n")?;
    fs::write(
        path.join("TEST-stale.xml"),
        "<testsuite><testcase name='old'/></testsuite>",
    )?;
    commit(path)
}
#[test]
fn test_only_admission_matrix() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("author space");
    let p = &path;
    let base = source(p)?;
    git(p, &["switch", "-c", "agent/task"])?;
    let policy = TestPathPolicy::default();
    let check = |tip: &str| validate_test_range(p, "agent/task", &base, tip, &policy);
    check(&base)?;
    fs::write(p.join("tests/new case.py"), "assert 1\n")?;
    fs::create_dir_all(p.join("tests/fixtures"))?;
    fs::write(p.join("tests/fixtures/image"), [0, 255, 42])?;
    let one = commit(p)?;
    fs::write(p.join("tests/new case.py"), "assert 2\n")?;
    let two = commit(p)?;
    assert_eq!(check(&two)?.changes.len(), 3);
    fs::write(p.join("tests/new case.py"), "overlay")?;
    assert!(check(&two).is_err());
    git(p, &["reset", "--hard", &base])?;
    for case in [
        "editor",
        "shell",
        "reverted",
        "rename",
        "copy",
        "delete",
        "gitlink",
        "file-directory",
        "alias",
        "mode",
        "symlink",
        "odd",
        "manifest",
        "wrong-parent",
    ] {
        match case {
            "editor" | "reverted" => fs::write(p.join("product file.rs"), "unauthorized")?,
            "shell" => {
                #[cfg(unix)]
                assert!(std::process::Command::new("/bin/sh")
                    .current_dir(p)
                    .args(["-c", "printf 'shell edit' > 'product file.rs'"])
                    .status()?
                    .success());
                #[cfg(not(unix))]
                fs::write(p.join("product file.rs"), "shell edit")?;
            }
            "rename" => fs::rename(p.join("product file.rs"), p.join("tests/moved.rs"))?,
            "copy" => {
                fs::copy(p.join("product file.rs"), p.join("tests/copy.rs"))?;
            }
            "delete" => fs::remove_file(p.join("product file.rs"))?,
            "gitlink" => {
                git(
                    p,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("160000,{base},tests/link"),
                    ],
                )?;
                git(p, &["commit", "-qm", "gitlink"])?;
            }
            "alias" => {
                let alias = p.join("tests/EXISTING.py");
                if alias.exists() {
                    // This filesystem cannot represent both fixture entries.
                    continue;
                }
                fs::write(alias, "aliases a tracked fixture")?;
            }
            "file-directory" => {
                fs::remove_file(p.join("tests/existing.py"))?;
                fs::create_dir(p.join("tests/existing.py"))?;
                fs::write(p.join("tests/existing.py/inner.txt"), "nested fixture")?;
            }
            "mode" => {
                git(p, &["update-index", "--chmod=+x", "tests/existing.py"])?;
                git(p, &["commit", "-qm", "changed mode"])?;
            }
            "symlink" => {
                #[cfg(unix)]
                std::os::unix::fs::symlink("../product file.rs", p.join("tests/link.rs"))?;
                #[cfg(not(unix))]
                continue;
            }
            "odd" => {
                // Git trees can carry raw bytes even when the host cannot check them out.
                use std::{io::Write, process::Stdio};
                let mut import = session::git_command(p, &["fast-import", "--quiet"])
                    .stdin(Stdio::piped())
                    .spawn()?;
                let mut input = import.stdin.take().unwrap();
                writeln!(input, "commit refs/heads/odd\ncommitter Fixture <fixture@example.invalid> 1 +0000\ndata 3\nodd\nfrom {base}")?;
                input.write_all(b"M 100644 inline tests/bad\xff.rs\ndata 1\nx\n\ndone\n")?;
                drop(input);
                assert!(import.wait()?.success());
                let tip = git(p, &["rev-parse", "refs/heads/odd"])?;
                assert!(validate_objects(p, &base, &tip, &policy)
                    .unwrap_err()
                    .is::<std::str::Utf8Error>());
                continue;
            }
            "manifest" => fs::write(p.join("tests/package.json"), "{}")?,
            "wrong-parent" => {
                git(p, &["merge", "--no-ff", "-qm", "unexpected merge", &one])?;
            }
            _ => unreachable!(),
        }
        let mut tip = if matches!(case, "gitlink" | "mode" | "wrong-parent") {
            git(p, &["rev-parse", "HEAD"])?
        } else {
            commit(p)?
        };
        if case == "reverted" {
            git(p, &["revert", "--no-edit", &tip])?;
            tip = git(p, &["rev-parse", "HEAD"])?;
        }
        assert!(
            validate_objects(p, &base, &tip, &policy).is_err(),
            "admitted {case} objects"
        );
        assert!(check(&tip).is_err(), "admitted {case}");
        git(p, &["reset", "--hard", &base])?;
    }
    git(p, &["switch", "main"])?;
    assert!(check(&base).is_err());
    Ok(())
}

struct Fixture {
    root: tempfile::TempDir,
    store: TaskStore,
    task: String,
}
impl Fixture {
    fn new(repos: usize, snapshot: bool) -> Result<Self> {
        Self::with_attributes(repos, snapshot, None)
    }
    fn with_attributes(repos: usize, snapshot: bool, attributes: Option<&str>) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let db = Arc::new(Stores::open(&data)?);
        let router = db.create("router", Default::default())?;
        let store = TaskStore::new(db.clone(), data);
        let mut paths = Vec::new();
        for index in 0..repos {
            let path = root.path().join(format!("repo {index}"));
            source(&path)?;
            if let Some(attributes) = attributes {
                fs::write(path.join(".gitattributes"), attributes)?;
                commit(&path)?;
            }
            paths.push(path);
        }
        if snapshot {
            let path = root.path().join("snapshot");
            fs::create_dir_all(path.join("tests"))?;
            fs::write(path.join("tests/existing.py"), "fixture\n")?;
            fs::write(path.join("expected.txt"), "fixture\n")?;
            fs::write(path.join("different.txt"), "different\n")?;
            fs::write(
                path.join("TEST-stale.xml"),
                "<testsuite><testcase name='old'/></testsuite>",
            )?;
            paths.push(path);
        }
        let spec = TaskSpec {
            title: "Verify".into(),
            workspace: root.path().into(),
            targets: paths.iter().map(|p| p.display().to_string()).collect(),
            goal: "Verify pinned inputs".into(),
            requirements: vec![],
            acceptance_criteria: vec![AcceptanceCriterion {
                id: "AC".into(),
                description: "content matches".into(),
            }],
            constraints: vec![],
            out_of_scope: vec![],
            target_branch: None,
            repository_target_branches: Default::default(),
        };
        let task = store.create_task(router.id(), spec, "create")?.task_id;
        for role in [MemberRole::Coder, MemberRole::Tester] {
            let child = db.create(
                &uuid::Uuid::new_v4().to_string(),
                crate::db::session_store::CreateOptions {
                    workspace_mode: Some("code".into()),
                    ..Default::default()
                },
            )?;
            db.task_write("fixture child", |tx| {
                tx.execute(
                    "INSERT INTO deepseek_code_child_owners VALUES(?1,?2,'{}')",
                    [child.incarnation(), router.incarnation()],
                )?;
                Ok(())
            })?;
            store.bind_member(&task, role, child.id(), child.incarnation())?;
        }
        let options = DiscoveryOptions {
            authorized_roots: vec![root.path().into()],
            ..Default::default()
        };
        let plans = paths
            .iter()
            .map(|p| TargetPlan {
                discovery: discover_target(p, &options),
                target_branch: None,
            })
            .collect::<Vec<_>>();
        let env = prepare_environment(&task, store.data_dir(), &plans, Some(&store), "prepare")?;
        for mut repo in env.repositories {
            repo.submitted_commit = Some(repo.base_commit.clone());
            store.save_repo(&repo)?;
        }
        let current = store.get_task(&task)?.unwrap();
        for n in &env.non_git_targets {
            let pinned = record_non_git_changes(&store, &current, n)?;
            store.save_non_git_target(&pinned)?;
        }
        Ok(Self { root, store, task })
    }
    fn record(&self) -> Result<TaskRecord> {
        Ok(self.store.get_task(&self.task)?.unwrap())
    }
    fn reopen(&self) -> Result<TaskStore> {
        let dir = self.root.path().join("data");
        Ok(TaskStore::new(Arc::new(Stores::open(&dir)?), dir))
    }
}

#[test]
fn test_commit_promotion_recovers_each_boundary() -> Result<()> {
    for boundary in ["intent", "file", "index", "ref", "observed", "published"] {
        let f = Fixture::new(2, false)?;
        let task = f.record()?;
        let mut patches = Vec::new();
        let mut saved = Vec::new();
        let mut checkouts = Vec::new();
        for repo in &task.repositories {
            let checkout = prepare_test_checkout(
                &f.store,
                &f.task,
                &repo.repository_id,
                uuid::Uuid::new_v4(),
                &TestPathPolicy::default(),
            )?;
            identity(&checkout)?;
            fs::write(checkout.join("tests/accepted.rs"), "#[test] fn works() {}")?;
            fs::write(checkout.join("tests/existing.py"), "new fixture")?;
            patches.push(TestPatch {
                repository_id: repo.repository_id.clone(),
                tip: commit(&checkout)?,
            });
            fs::write(repo.repo_root.join("dirty user.txt"), "preserve me")?;
            saved.push(fs::read(repo.repo_root.join(".git/index"))?);
            checkouts.push(checkout);
        }
        if boundary == "intent" {
            let author = &checkouts[0];
            fs::write(author.join("product file.rs"), "rejected edit")?;
            let mut rejected = patches.clone();
            rejected[0].tip = commit(author)?;
            assert!(promote_test_range(&f.store, &f.task, &rejected).is_err());
            assert_eq!(git(author, &["rev-parse", "HEAD"])?, rejected[0].tip);
            let artifacts = f
                .store
                .data_dir()
                .join("tasks/super-agent")
                .join(&f.task)
                .join("artifacts");
            assert!(fs::read_dir(artifacts)?.filter_map(Result::ok).any(|e| e
                .file_name()
                .to_string_lossy()
                .starts_with("test-rejected-")));
            assert_eq!(f.record()?.repositories, task.repositories);
            git(author, &["reset", "--hard", &patches[0].tip])?;
        }
        let cut = promotion::promote(&f.store, &f.task, &patches, |at, _| {
            anyhow::ensure!(at != boundary, "crash at {boundary}");
            Ok(())
        });
        assert!(
            cut.unwrap_err().to_string().contains("crash at"),
            "{boundary}"
        );
        if boundary != "published" {
            assert_eq!(f.record()?.repositories, task.repositories);
        }
        let store = f.reopen()?;
        if boundary == "observed" {
            // Repository one was observed. An independent edit in repository
            // two must survive a failed retry, and neither pin may be published.
            let overlay = task.repositories[1].worktree_path.join("unrelated");
            fs::write(&overlay, "concurrent edit")?;
            assert!(promote_test_range(&store, &f.task, &patches).is_err());
            assert_eq!(fs::read_to_string(&overlay)?, "concurrent edit");
            assert_eq!(f.record()?.repositories, task.repositories);
            fs::remove_file(overlay)?;
        }
        promote_test_range(&store, &f.task, &patches)?;
        promote_test_range(&store, &f.task, &patches)?;
        for ((r, p), index) in f.record()?.repositories.iter().zip(&patches).zip(&saved) {
            assert_eq!(r.submitted_commit.as_ref(), Some(&p.tip));
            assert_eq!(branch_at(&r.worktree_path, &r.task_branch)?, p.tip);
            clean(&r.worktree_path)?;
            assert_eq!(fs::read(r.repo_root.join(".git/index"))?, *index);
            assert_eq!(branch_at(&r.repo_root, "main")?, r.base_commit);
            assert_eq!(
                fs::read_to_string(r.repo_root.join("dirty user.txt"))?,
                "preserve me"
            );
            assert_eq!(
                fs::read_to_string(r.repo_root.join("tests/existing.py"))?,
                "fixture\n"
            );
            assert!(!r.repo_root.join("tests/accepted.rs").exists());
        }
        let mut conflict = patches.clone();
        conflict[0].tip = task.repositories[0].base_commit.clone();
        assert!(promote_test_range(&store, &f.task, &conflict).is_err());
    }
    Ok(())
}

fn report(task: &TaskRecord, r: &RunReceipt) -> Value {
    let pass = r.outcome == RunOutcome::ExitedZero;
    let defects = if pass {
        json!([])
    } else {
        json!([{"criterion":"AC","test_id":r.check.test_id,
        "location":"input","reproduction":"run command","expected":"match","observed":"mismatch","evidence_ref":r.id}])
    };
    json!({"verdict":if pass {TestVerdict::Pass}else{TestVerdict::Fail},"spec_version":task.spec_version,
        "round":task.review_round,"stage":r.check.stage,"plan_id":r.check.plan_id,"tested_versions":r.versions,
        "acceptance_results":[{"criterion":"AC","tests":[{"test_id":r.check.test_id,"command_ref":r.command_ref,
        "log_path":r.log_path,"count":u64::from(pass),"quote":pass.then_some("verified"),"result":if pass {"PASS"}else{"FAIL"},"evidence_ref":r.id}]}],"defects":defects})
}
use crate::native_engine::{
    engine_core::ReasoningMode, provider_manager::ResolvedProvider, tool_loop::ToolLoopExecutor,
};

fn engine(
    f: &Fixture,
    action: crate::permissions::rules::PermissionAction,
) -> Result<ToolLoopExecutor> {
    let task = f.record()?;
    let session = task.tester.session_id.unwrap();
    let permissions = crate::runtime::default_permissions();
    permissions.set_session_rules(&session, [("Bash".to_owned(), action)].into());
    let provider = ResolvedProvider {
        provider: serde_json::from_value(
            json!({"id":"fixture","name":"fixture","base_url":"http://127.0.0.1:1","api_key":"","api_format":"openai","models":[],"enabled":true}),
        )?,
        model: serde_json::from_value(
            json!({"id":"fixture","name":"fixture","enabled":true,"supports_vision":false,"supports_web_search":false}),
        )?,
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(32);
    Ok(ToolLoopExecutor::new(
        provider,
        vec![],
        None,
        128,
        tx,
        task.spec.workspace.display().to_string(),
        ReasoningMode::Standard,
    )
    .with_search_config_path(f.store.data_dir().join("config/config.json"))
    .with_conv_id(session)
    .with_permission_manager(permissions)
    .with_permission_host(false))
}

fn check(task: &TaskRecord, command: &str) -> Check {
    let target = if let Some(n) = task.non_git_targets.first() {
        InputTarget::Snapshot(n.path.clone())
    } else {
        InputTarget::Repository(task.repositories[0].repository_id.clone())
    };
    Check {
        plan_id: digest(command.as_bytes()),
        criterion: "AC".into(),
        test_id: "contents".into(),
        stage: TestStage::Submission,
        target,
        command: command.into(),
        shell: Some(if cfg!(windows) { "powershell" } else { "bash" }.into()),
        snapshot_files: Default::default(),
    }
}
fn script(unix: &str, windows: &str) -> String {
    if cfg!(windows) { windows } else { unix }.into()
}

async fn run(
    f: &Fixture,
    e: &mut ToolLoopExecutor,
    c: &Check,
    timeout: Duration,
) -> Result<RunReceipt> {
    reserve_test_plan(&f.store, &f.task, std::slice::from_ref(c))?;
    run_pinned(&f.store, e, &f.task, uuid::Uuid::new_v4(), c, timeout).await
}
#[tokio::test]
async fn pinned_run_evidence_matrix() -> Result<()> {
    for (repos, snapshot) in [(1, false), (0, true), (1, true)] {
        let f = Fixture::new(repos, snapshot)?;
        let task = f.record()?;
        let mut e = engine(&f, crate::permissions::rules::PermissionAction::Allow)?;
        let timeout = Duration::from_secs(15);
        let c=check(&task,&script("cmp expected.txt tests/existing.py && printf 'verified\\n'",
            "if ((Get-Content -Raw expected.txt) -ceq (Get-Content -Raw tests/existing.py)) { 'verified' } else { exit 1 }"));
        if snapshot {
            fs::write(
                task.non_git_targets[0].path.join("expected.txt"),
                "live changes",
            )?;
        }
        let pass = run(&f, &mut e, &c, timeout).await?;
        assert_eq!(
            (pass.outcome, pass.exit_code),
            (RunOutcome::ExitedZero, Some(0))
        );
        assert_eq!(pass.versions.len(), repos + usize::from(snapshot));
        let save = |id, body| {
            f.store.add_report(
                id,
                &f.task,
                ReportKind::Test,
                task.spec_version,
                task.review_round,
                body,
            )
        };
        let body = report(&task, &pass);
        save("passed", body.clone())?;
        let mut wrong = c.clone();
        wrong.command = "exit 0".into();
        assert!(run(&f, &mut e, &wrong, timeout).await.is_err());
        assert!(run_pinned(
            &f.store,
            &mut e,
            &f.task,
            uuid::Uuid::new_v4(),
            &wrong,
            timeout
        )
        .await
        .is_err());
        for (key, value) in [
            ("/plan_id", json!("other")),
            ("/tested_versions", json!([])),
            ("/acceptance_results/0/tests/0/command_ref", json!("other")),
            (
                "/acceptance_results/0/tests/0/evidence_ref",
                json!(uuid::Uuid::new_v4()),
            ),
        ] {
            let mut bad = body.clone();
            *bad.pointer_mut(key).unwrap() = value;
            assert!(save("wrong", bad).is_err());
        }
        let log = f
            .store
            .data_dir()
            .join("tasks/super-agent")
            .join(&f.task)
            .join("artifacts")
            .join(format!("test-{}.log", pass.id));
        fs::write(log, "forged")?;
        assert!(save("tampered", body).is_err());
        let failed = run(&f, &mut e, &check(&task, "exit 17"), timeout).await?;
        assert_eq!(
            (failed.outcome, failed.exit_code),
            (RunOutcome::Failed, Some(17))
        );
        save("failed", report(&task, &failed))?;
        let invalid = run(
            &f,
            &mut e,
            &check(
                &task,
                &script(
                    "echo verified; echo altered > expected.txt",
                    "'verified'; Set-Content expected.txt altered",
                ),
            ),
            timeout,
        )
        .await?;
        assert_eq!(invalid.outcome, RunOutcome::InvalidEvidence, "{invalid:?}");
        assert!(save("overlay", report(&task, &invalid)).is_err());
        if repos > 0 {
            fs::write(task.repositories[0].worktree_path.join("overlay"), "dirty")?;
            assert!(run(&f, &mut e, &c, timeout).await.is_err());
        }
    }
    Ok(())
}

#[tokio::test]
async fn real_cargo_and_script_with_member_sandbox() -> Result<()> {
    let f = Fixture::new(1, false)?;
    let repo = f.record()?.repositories.remove(0);
    fs::create_dir(repo.worktree_path.join("src"))?;
    fs::write(
        repo.worktree_path.join("Cargo.toml"),
        "[package]\nname='tiny'\nversion='0.1.0'\nedition='2021'\n",
    )?;
    fs::write(
        repo.worktree_path.join("src/lib.rs"),
        "#[test] fn answer(){assert_eq!(2+2,4);}",
    )?;
    let body = script(
        "test -f Cargo.toml && printf 'verified\\n'",
        "if (Test-Path Cargo.toml) { 'verified' } else { exit 2 }",
    );
    let name = if cfg!(windows) {
        "check.ps1"
    } else {
        "check.sh"
    };
    fs::write(repo.worktree_path.join(name), body)?;
    let mut repo = repo;
    repo.submitted_commit = Some(commit(&repo.worktree_path)?);
    f.store.save_repo(&repo)?;
    let task = f.record()?;
    let mut e = engine(&f, crate::permissions::rules::PermissionAction::Allow)?;
    let script = if cfg!(windows) {
        ".\\check.ps1"
    } else {
        "bash check.sh"
    };
    let cargo = if cfg!(windows) {
        format!(
            "& '{}' test --offline -j 2 --lib; exit $LASTEXITCODE",
            env!("CARGO").replace('\'', "''")
        )
    } else {
        format!(
            "'{}' test --offline -j 2 --lib",
            env!("CARGO").replace('\'', "'\\''")
        )
    };
    let settings = f.store.data_dir().join("config/settings.json");
    fs::create_dir_all(settings.parent().unwrap())?;
    for enabled in [false, true] {
        fs::write(
            &settings,
            serde_json::to_vec(&json!({"sandbox":{"enabled":enabled}}))?,
        )?;
        let expected = if enabled {
            crate::tools::sandbox::available_backend(&json!({"network":true}))
                .unwrap_or("unsandboxed")
        } else {
            "unsandboxed"
        };
        for command in [script, cargo.as_str()] {
            let receipt = run(&f, &mut e, &check(&task, command), Duration::from_secs(90)).await?;
            assert_eq!(
                (receipt.outcome, receipt.exit_code),
                (RunOutcome::ExitedZero, Some(0)),
                "{receipt:?}"
            );
            assert_eq!(receipt.isolation, expected);
            let log = fs::read_to_string(receipt.log_path)?;
            assert!(
                log.contains(if command == script {
                    "verified"
                } else {
                    "test answer ... ok"
                }),
                "{log}"
            );
        }
        assert!(
            !repo.repo_root.join("target").exists() && !repo.worktree_path.join("target").exists()
        );
    }
    // The witness is buried beyond both ends of Bash's bounded capture.
    let noisy = if cfg!(windows) {
        "$row='x'*100; foreach ($i in 1..7000) { $row }; 'checked-42'; foreach ($i in 1..7000) { $row }"
    } else {
        "awk 'BEGIN {for(i=0;i<7000;i++) printf \"%0100d\\n\", i; print \"checked-42\"; for(i=0;i<7000;i++) printf \"%0100d\\n\", i}'"
    };
    let large = run(&f, &mut e, &check(&task, noisy), Duration::from_secs(90)).await?;
    let log = fs::read_to_string(&large.log_path)?;
    assert_eq!(log.lines().count(), 14001);
    let mut body = report(&task, &large);
    body["acceptance_results"][0]["tests"][0]["quote"] = json!("checked-42");
    f.store.add_report(
        "full-log",
        &f.task,
        ReportKind::Test,
        task.spec_version,
        task.review_round,
        body,
    )?;
    let mut denied = engine(&f, crate::permissions::rules::PermissionAction::Deny)?;
    assert!(run(
        &f,
        &mut denied,
        &check(&task, script),
        Duration::from_secs(10)
    )
    .await
    .is_err());
    Ok(())
}

#[tokio::test]
async fn interrupted_member_tests_have_failure_receipts() -> Result<()> {
    let f = Fixture::new(0, true)?;
    let task = f.record()?;
    let mut e = engine(&f, crate::permissions::rules::PermissionAction::Allow)?;
    let c = check(
        &task,
        &script("sleep 20", "Start-Sleep -Seconds 20"),
    );
    let r = run(&f, &mut e, &c, Duration::from_millis(100)).await?;
    assert_eq!(r.outcome, RunOutcome::TimedOut);
    let save = |id, r: &RunReceipt| {
        f.store.add_report(
            id,
            &f.task,
            ReportKind::Test,
            task.spec_version,
            task.review_round,
            report(&task, r),
        )
    };
    save("timeout", &r)?;
    let artifact_dir = f
        .store
        .data_dir()
        .join("tasks/super-agent")
        .join(&f.task)
        .join("artifacts");
    let job = uuid::Uuid::new_v4();
    let run = run_pinned(&f.store, &mut e, &f.task, job, &c, Duration::from_secs(30));
    let mut run = Box::pin(run);
    let session = task.tester.session_id.clone().unwrap_or_default();
    let shell_dir = f.store.data_dir().join("tasks/shell").join(session);
    tokio::select! { result=&mut run=>anyhow::bail!("Expected running job: {result:?}"),
    _=async { loop {
        if fs::read_dir(&shell_dir).is_ok_and(|d|d.filter_map(Result::ok).any(|e|e.path().join("heartbeat").exists() && e.file_name()!=std::ffi::OsStr::new(&r.shell_job_id))){break;}
        tokio::time::sleep(Duration::from_millis(20)).await;
    }}=>{} }
    drop(run);
    let cancelled = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for entry in fs::read_dir(&artifact_dir)?.filter_map(Result::ok) {
                if let Ok(receipt) = serde_json::from_slice::<RunReceipt>(&fs::read(entry.path())?)
                {
                    if receipt.job_id == job && save("cancelled", &receipt).is_ok() {
                        return Ok::<_, anyhow::Error>(receipt);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await??;
    assert_eq!(cancelled.outcome, RunOutcome::Cancelled);
    Ok(())
}

#[path = "authority_tests.rs"]
mod authority_tests;
pub(in crate::super_agent) use authority_tests::{authority_matrix, completion_fixture};

#[test]
fn build_configuration_is_never_an_admissible_fixture() {
    for name in [
        "CMakeLists.txt",
        "Makefile",
        "build.rs",
        "package.json",
        "conftest.py",
        "vitest.config.ts",
        "requirements.txt",
        "tsconfig.test.json",
        "data.csv",
    ] {
        let path = format!("tests/{name}");
        let policy = TestPathPolicy {
            additional_paths: [path.clone()].into(),
        };
        assert!(!policy.permits(&path), "{path}");
    }
    for path in [
        "tests/suite.t",
        "src/__tests__/suite.mjs",
        "tests/fixtures/no-extension",
        "tests/testdata/image.png",
        "tests/__fixtures__/package.json",
        "tests/__snapshots__/page.snap",
    ] {
        assert!(TestPathPolicy::default().permits(path), "{path}");
    }
}

#[test]
fn launch_ignores_build_output_and_rejects_foreign_checkout_commands() -> Result<()> {
    let f = Fixture::new(1, false)?;
    let task = f.record()?;
    let repo = &task.repositories[0];
    let info = git(
        &repo.worktree_path,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
    )?;
    fs::create_dir_all(Path::new(&info).parent().unwrap())?;
    fs::write(info, "/build-output/\n")?;
    fs::create_dir(repo.worktree_path.join("build-output"))?;
    fs::write(repo.worktree_path.join("build-output/cache"), "unchanged")?;
    runner::confirm_inputs(f.store.data_dir(), &task, TestStage::Submission)?;
    let author = prepare_test_checkout(
        &f.store,
        &f.task,
        &repo.repository_id,
        uuid::Uuid::new_v4(),
        &Default::default(),
    )?;
    let reviewer =
        session::prepare_review_worktree(&repo.repo_root, &repo.base_commit, &f.task, 1)?;
    for path in [
        &author,
        &repo.worktree_path,
        &reviewer.worktree_root,
        &repo.repo_root,
    ] {
        let cmd = format!("pytest \"{}/tests\"", path.display());
        assert!(runner::relative_command(&f.store, &task, &cmd)
            .unwrap_err()
            .to_string()
            .contains("relative to the repository root"));
    }
    let escaped = repo.repo_root.to_string_lossy().replace(' ', "\\ ");
    assert!(runner::relative_command(&f.store, &task, &format!("pytest {escaped}/tests")).is_err());
    let split = repo.repo_root.to_string_lossy().replace("repo", "re'po'");
    assert!(runner::relative_command(&f.store, &task, &format!("pytest {split}/tests")).is_err());
    let classpath = format!(r#"CLASSPATH="{}:dependencies" run-check"#, author.display());
    assert!(runner::relative_command(&f.store, &task, &classpath).is_err());
    runner::relative_command(&f.store, &task, "pytest tests")?;
    fs::write(repo.worktree_path.join("untracked"), "dirty")?;
    assert!(runner::confirm_inputs(f.store.data_dir(), &task, TestStage::Submission).is_err());
    Ok(())
}

#[test]
fn promotion_compares_and_writes_git_checkout_form() -> Result<()> {
    let f = Fixture::with_attributes(1, false, Some("tests/*.py text eol=crlf\n"))?;
    let task = f.record()?;
    let r = &task.repositories[0];
    let file = r.worktree_path.join("tests/existing.py");
    assert_eq!(fs::read(&file)?, b"fixture\r\n");
    check_clean(&r.worktree_path, false).context("initial CRLF checkout")?;
    let author = prepare_test_checkout(
        &f.store,
        &f.task,
        &r.repository_id,
        uuid::Uuid::new_v4(),
        &Default::default(),
    )?;
    identity(&author)?;
    fs::write(author.join("tests/existing.py"), "replacement\n")?;
    promote_test_range(
        &f.store,
        &f.task,
        &[TestPatch {
            repository_id: r.repository_id.clone(),
            tip: commit(&author)?,
        }],
    )
    .with_context(|| {
        format!(
            "promotion status {:?}",
            git(&r.worktree_path, &["status", "--porcelain"])
        )
    })?;
    assert_eq!(fs::read(file)?, b"replacement\r\n");
    check_clean(&r.worktree_path, false)
}

#[cfg(windows)]
#[test]
fn git_import_uses_the_drive_qualified_path() -> Result<()> {
    assert_eq!(path_text(Path::new(r"\\?\C:\repo"))?, r"C:\repo");
    Ok(())
}

#[cfg(unix)]
#[test]
fn snapshot_run_accepts_a_symlinked_temporary_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let target = root.path().join("scratch");
    fs::create_dir(&target)?;
    let alias = root.path().join("linked-scratch");
    std::os::unix::fs::symlink(&target, &alias)?;
    let result = std::process::Command::new(std::env::current_exe()?)
        .env("TMPDIR",&alias)
        .args(["--exact","super_agent::tester::tests::authority_tests::snapshot_patch_runs_only_its_versioned_sources"])
        .output()?;
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && output.contains("1 passed"),
        "{output}"
    );
    Ok(())
}

#[test]
fn private_checkout_accepts_core_symlinks_false() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("private");
    let base = source(&dir)?;
    git(&dir, &["config", "core.symlinks", "false"])?;
    validate_test_range(&dir, "main", &base, &base, &Default::default())?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn promotion_uses_user_git_filters() -> Result<()> {
    const CHILD: &str = "DCL_TEST_FILTER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let temp = tempfile::tempdir()?;
        let config = temp.path().join("gitconfig");
        fs::write(
            &config,
            "[filter \"case-test\"]\nclean = tr A-Z a-z\nsmudge = tr a-z A-Z\nrequired = true\n",
        )?;
        let out = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "super_agent::tester::tests::promotion_uses_user_git_filters",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("GIT_CONFIG_GLOBAL", config)
            .output()?;
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return Ok(());
    }
    let f = Fixture::with_attributes(1, false, Some("tests/*.py filter=case-test\n"))?;
    let task = f.record()?;
    let r = &task.repositories[0];
    let path = r.worktree_path.join("tests/existing.py");
    assert_eq!(fs::read(&path)?, b"FIXTURE\n");
    check_clean(&r.worktree_path, false)?;
    let author = prepare_test_checkout(
        &f.store,
        &f.task,
        &r.repository_id,
        uuid::Uuid::new_v4(),
        &Default::default(),
    )?;
    identity(&author)?;
    fs::write(author.join("tests/existing.py"), "CHANGED\n")?;
    promote_test_range(
        &f.store,
        &f.task,
        &[TestPatch {
            repository_id: r.repository_id.clone(),
            tip: commit(&author)?,
        }],
    )?;
    assert_eq!(fs::read(path)?, b"CHANGED\n");
    check_clean(&r.worktree_path, false)
}

#[cfg(unix)]
#[tokio::test]
async fn sh_only_hosts_can_run_a_check_and_refuse_a_pipeline() -> Result<()> {
    const CHILD: &str = "DCL_TEST_SH_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "super_agent::tester::tests::sh_only_hosts_can_run_a_check_and_refuse_a_pipeline",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("DEEPSEEK_CODE_BASH_PATH", "/bin/sh")
            .output()?;
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return Ok(());
    }
    let f = Fixture::new(0, true)?;
    let task = f.record()?;
    let mut e = engine(&f, crate::permissions::rules::PermissionAction::Allow)?;
    let ok = run(
        &f,
        &mut e,
        &check(&task, "false || printf 'still|works'"),
        Duration::from_secs(10),
    )
    .await?;
    assert_eq!(ok.exit_code, Some(0));
    let error = run(
        &f,
        &mut e,
        &check(&task, "false | cat"),
        Duration::from_secs(10),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("needs Bash with pipefail"),
        "{error:#}"
    );
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_native_pipeline_cannot_mask_a_failed_stage() -> Result<()> {
    let f = Fixture::new(0, true)?;
    let task = f.record()?;
    let mut e = engine(&f, crate::permissions::rules::PermissionAction::Allow)?;
    for shell in ["powershell", "pwsh"] {
        if crate::tools::find_shell(shell).is_none() {
            continue;
        }
        for (cmd, status) in [
            ("cmd /c 'echo checked & exit /b 7' | Write-Output", Some(7)),
            ("cmd /c 'echo checked & exit /b 7' | findstr checked", None),
        ] {
            let mut c = check(&task, cmd);
            c.plan_id = format!("{shell}-{}", c.plan_id);
            c.shell = Some(shell.into());
            let r = run(&f, &mut e, &c, Duration::from_secs(15)).await?;
            assert_eq!(r.outcome, RunOutcome::Failed);
            if let Some(code) = status {
                assert_eq!(r.exit_code, Some(code));
            }
        }
    }
    Ok(())
}

pub(in crate::super_agent) async fn cleanup_promoted_checkout_matrix() -> Result<()> {
    let f = Fixture::new(1, false)?;
    let task = f.record()?;
    let repo = &task.repositories[0];
    let checkout = prepare_test_checkout(
        &f.store,
        &f.task,
        &repo.repository_id,
        uuid::Uuid::new_v4(),
        &TestPathPolicy::default(),
    )?;
    identity(&checkout)?;
    fs::write(checkout.join("tests/accept.py"), "assert True")?;
    let tip = commit(&checkout)?;
    promote_test_range(
        &f.store,
        &f.task,
        &[TestPatch {
            repository_id: repo.repository_id.clone(),
            tip: tip.clone(),
        }],
    )?;
    let dir = f.store.data_dir().join("tasks/super-agent").join(&f.task);
    let c = check(
        &f.record()?,
        &script(
            "test -f expected.txt && echo verified",
            "if (Test-Path expected.txt) { 'verified' } else { exit 1 }",
        ),
    );
    let mut e = engine(&f, crate::permissions::rules::PermissionAction::Allow)?;
    let receipt = run(&f, &mut e, &c, Duration::from_secs(15)).await?;
    let log = &receipt.log_path;
    let original = fs::read(log)?;
    assert_eq!(receipt.exit_code, Some(0));
    let manifest = cleanup::Assets::collect(&f.store, &task, &dir)?;
    fs::write(log, "different evidence")?;
    let error = manifest
        .remove(&f.store, &task, &dir, &mut |_| Ok(()))
        .unwrap_err();
    assert!(
        error.to_string().contains("archived Tester evidence"),
        "{error}"
    );
    assert!(checkout.is_dir());
    fs::write(log, &original)?;
    let observer = f.store.db().create_code_session(
        &checkout,
        "model",
        "provider",
        &uuid::Uuid::new_v4().to_string(),
    )?;
    let lease = observer.acquire_execution()?;
    assert!(manifest
        .remove(&f.store, &task, &dir, &mut |_| Ok(()))
        .is_err());
    assert!(checkout.is_dir());
    drop(lease);
    let edited = checkout.join("my-untracked-work");
    fs::write(&edited, "preserve")?;
    assert!(manifest
        .remove(&f.store, &task, &dir, &mut |_| Ok(()))
        .is_err());
    assert_eq!(fs::read(&edited)?, b"preserve");
    fs::remove_file(edited)?;
    let reference = format!("refs/deepseek-code/tester/{}/{tip}", f.task);
    assert_eq!(git(&repo.repo_root, &["rev-parse", &reference])?, tip);
    let stopped = manifest
        .remove(&f.store, &task, &dir, &mut |stage| {
            ensure!(
                stage != "after-tester-remove",
                "injected cleanup interruption"
            );
            Ok(())
        })
        .unwrap_err();
    assert!(stopped
        .to_string()
        .contains("injected cleanup interruption"));
    assert!(!checkout.exists());
    let reopened = f.reopen()?;
    manifest.remove(&reopened, &task, &dir, &mut |_| Ok(()))?;
    assert!(git(&repo.repo_root, &["for-each-ref", &reference])?.is_empty());
    assert_eq!(fs::read(log)?, original);
    assert_eq!(f.record()?.tester.session_id, task.tester.session_id);
    Ok(())
}
