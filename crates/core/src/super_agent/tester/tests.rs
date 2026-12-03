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
    fs::write(path.join("tests/existing.txt"), "fixture\n")?;
    fs::write(path.join("expected.txt"), "fixture\n")?;
    fs::write(path.join("different.txt"), "different\n")?;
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
    let one = commit(p)?;
    fs::write(p.join("tests/new case.py"), "assert 2\n")?;
    let two = commit(p)?;
    assert_eq!(check(&two)?.changes.len(), 2);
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
                let alias = p.join("tests/EXISTING.txt");
                if alias.exists() {
                    // This filesystem cannot represent both fixture entries.
                    continue;
                }
                fs::write(alias, "aliases a tracked fixture")?;
            }
            "file-directory" => {
                fs::remove_file(p.join("tests/existing.txt"))?;
                fs::create_dir(p.join("tests/existing.txt"))?;
                fs::write(p.join("tests/existing.txt/inner.txt"), "nested fixture")?;
            }
            "mode" => {
                git(p, &["update-index", "--chmod=+x", "tests/existing.txt"])?;
                git(p, &["commit", "-qm", "changed mode"])?;
            }
            "symlink" => {
                #[cfg(unix)]
                std::os::unix::fs::symlink("../product file.rs", p.join("tests/link.rs"))?;
                #[cfg(not(unix))]
                continue;
            }
            "odd" => {
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    fs::write(
                        p.join("tests")
                            .join(std::ffi::OsStr::from_bytes(b"bad\xff.rs")),
                        b"x",
                    )?;
                }
                #[cfg(not(unix))]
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
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let db = Arc::new(Stores::open(&data)?);
        let router = db.create("router", Default::default())?;
        let store = TaskStore::new(db.clone(), data);
        let mut paths = Vec::new();
        for index in 0..repos {
            let path = root.path().join(format!("repo {index}"));
            source(&path)?;
            paths.push(path);
        }
        if snapshot {
            let path = root.path().join("snapshot");
            fs::create_dir_all(path.join("tests"))?;
            fs::write(path.join("tests/existing.txt"), "fixture\n")?;
            fs::write(path.join("expected.txt"), "fixture\n")?;
            fs::write(path.join("different.txt"), "different\n")?;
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
            let child = db.create(role.as_str(), Default::default())?;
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
            fs::write(checkout.join("tests/existing.txt"), "new fixture")?;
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
                fs::read_to_string(r.repo_root.join("tests/existing.txt"))?,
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
    let pass = r.exit_code == 0;
    let defects = if pass {
        json!([])
    } else {
        json!([{"criterion":"AC","test_id":r.check.test_id,
        "location":"input","reproduction":"run command","expected":"match","observed":"mismatch","evidence_ref":r.id}])
    };
    json!({"verdict":if pass {TestVerdict::Pass}else{TestVerdict::Fail},"spec_version":task.spec_version,
        "round":task.review_round,"stage":r.check.stage,"plan_id":r.check.plan_id,"tested_versions":r.versions,
        "acceptance_results":[{"criterion":"AC","tests":[{"test_id":r.check.test_id,"command_ref":r.command_ref,
        "result":if pass {"PASS"}else{"FAIL"},"evidence_ref":r.id}]}],"defects":defects})
}
#[tokio::test]
async fn pinned_run_evidence_matrix() -> Result<()> {
    for (repos, snapshot) in [(1, false), (0, true), (1, true)] {
        let f = Fixture::new(repos, snapshot)?;
        let task = f.record()?;
        let target = if snapshot {
            InputTarget::Snapshot(task.non_git_targets[0].path.clone())
        } else {
            InputTarget::Repository(task.repositories[0].repository_id.clone())
        };
        let mut check = Check {
            plan_id: "plan".into(),
            criterion: "AC".into(),
            test_id: "contents".into(),
            stage: TestStage::Submission,
            target,
            argv: ["/usr/bin/cmp", "expected.txt", "tests/existing.txt"]
                .map(String::from)
                .into(),
            protocol: CheckProtocol::CompareFiles,
        };
        let run = |mut c: Check| {
            let store = &f.store;
            let task = &f.task;
            async move {
                c.plan_id = digest(&serde_json::to_vec(&c.argv)?);
                reserve_test_plan(store, task, &[c.clone()])?;
                run_pinned(
                    store,
                    task,
                    uuid::Uuid::new_v4(),
                    &c,
                    Duration::from_secs(10),
                )
                .await
            }
        };
        let save = |op, body| {
            f.store.add_report(
                op,
                &f.task,
                ReportKind::Test,
                task.spec_version,
                task.review_round,
                body,
            )
        };
        if !cfg!(target_os = "linux") {
            assert!(run(check).await.is_err());
            continue;
        }
        if snapshot {
            fs::write(
                task.non_git_targets[0].path.join("expected.txt"),
                "mutable live target",
            )?;
        }
        let pass = run(check.clone()).await?;
        assert_eq!((pass.exit_code, pass.executed), (0, 1));
        let mut substituted = pass.check.clone();
        substituted.argv[2] = "different.txt".into();
        assert!(reserve_test_plan(&f.store, &f.task, &[substituted.clone()]).is_err());
        assert!(run_pinned(
            &f.store,
            &f.task,
            uuid::Uuid::new_v4(),
            &substituted,
            Duration::from_secs(10)
        )
        .await
        .is_err());
        assert_eq!(pass.versions.len(), repos + usize::from(snapshot));
        let body = report(&task, &pass);
        save("pass", body.clone())?;
        for (pointer, value) in [
            ("/plan_id", json!("foreign")),
            ("/acceptance_results/0/tests/0/test_id", json!("other")),
            ("/acceptance_results/0/tests/0/command_ref", json!("other")),
            (
                "/acceptance_results/0/tests/0/evidence_ref",
                json!(uuid::Uuid::new_v4()),
            ),
            ("/tested_versions", json!([])),
        ] {
            let mut bad = body.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(save("bad", bad).is_err(), "{pointer}");
        }
        if repos > 0 {
            let mut bad = body.clone();
            bad["tested_versions"][0]["tested_commit_sha"] = json!("a".repeat(40));
            assert!(save("wrong-commit", bad).is_err());
        }
        let log = f
            .store
            .data_dir()
            .join("tasks/super-agent")
            .join(&f.task)
            .join("artifacts")
            .join(format!("test-{}.log", pass.id));
        fs::write(log, b"altered")?;
        assert!(save("tampered", body.clone()).is_err());
        assert!(save("pass", body).is_err());
        check.argv[2] = "different.txt".into();
        let fail = run(check.clone()).await?;
        assert_eq!((fail.exit_code, fail.executed), (1, 1));
        save("fail", report(&task, &fail))?;

        check.protocol = CheckProtocol::Tap13;
        let tap = |script: &str| vec!["/bin/sh".into(), "-c".into(), script.into()];
        for output in [
            "1..0",
            "1..1\\nok 1 - skipped # SKIP",
            "1..2\\nok 1",
            "1..1\\nnot ok 1",
            "1..1\\nok 2",
        ] {
            check.argv = tap(&format!("printf 'TAP version 13\\n{output}\\n'"));
            assert!(run(check.clone()).await.is_err(), "{output}");
        }
        // A process in the sandbox sees the full sealed input set, no host
        // task data, and can write only to disposable output.
        let second_input = if repos > 0 && snapshot {
            "test -f /inputs/1/expected.txt"
        } else {
            ":"
        };
        check.argv = tap(&format!(
            "set -eu\n\
             test ! -e '{}'\n\
             test ! -e '{}'\n\
             test -f /inputs/0/expected.txt\n\
             {second_input}\n\
             if touch expected.txt 2>/dev/null; then exit 2; fi\n\
             echo ok >/out/file\n\
             printf 'TAP version 13\\n1..1\\nok 1 - isolation\\n'",
            f.store.data_dir().display(),
            f.root.path().display(),
        ));
        let isolated = run(check.clone()).await?;
        assert_eq!(isolated.executed, 1);
        if repos > 0 {
            fs::write(
                task.repositories[0].worktree_path.join("overlay"),
                "unsubmitted",
            )?;
            assert!(run(check.clone()).await.is_err());
            assert!(save("dirty-after-run", report(&task, &isolated)).is_err());
        }
    }
    Ok(())
}
