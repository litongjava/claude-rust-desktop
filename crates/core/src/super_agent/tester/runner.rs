use super::evidence::{InputFiles, JunitFiles, Observer};
use super::promotion::member;
use super::*;
use crate::native_engine::tool_loop::ToolLoopExecutor;
use crate::super_agent::{
    isolation,
    model::{ReportedTestResult, TestStage, TestedVersion},
    review,
    store::{claim_operation, load_record_conn, operation_row, TaskDatabase},
    MemberRole, TaskStore, TestReport,
};
use anyhow::bail;
use serde_json::json;
use std::sync::Arc;
use std::{fs, time::Duration};
use tokio::sync::oneshot;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputTarget {
    Repository(String),
    Snapshot(PathBuf),
}
/// Host-approved check. A tool adapter may select its ID, but must obtain the
/// command, plan and target from its trusted reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub plan_id: String,
    pub criterion: String,
    pub test_id: String,
    pub stage: TestStage,
    pub target: InputTarget,
    pub command: String,
    pub shell: Option<String>,
    /// Path to host artifact digest for each additional snapshot test source.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub snapshot_files: std::collections::BTreeMap<String, String>,
    pub expected: Option<OutputMatch>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunOutcome {
    Passed,
    Failed,
    TimedOut,
    Cancelled,
    InvalidEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReceipt {
    pub id: uuid::Uuid,
    pub task_id: String,
    pub spec_version: u32,
    pub round: u32,
    pub session_id: String,
    pub incarnation: String,
    pub job_id: uuid::Uuid,
    pub check: Check,
    pub command_ref: String,
    pub versions: Vec<TestedVersion>,
    pub started_at: String,
    pub ended_at: String,
    pub exit_code: Option<i64>,
    pub signal: Option<i64>,
    pub outcome: RunOutcome,
    pub isolation: String,
    pub shell_job_id: String,
    pub executable: String,
    pub counts: Counts,
    pub executed: u64,
    /// Verified match in the stored log for a planned named check.
    pub named_check: Option<String>,
    pub reason: Option<String>,
    pub log_sha256: String,
}

pub(super) fn versions(task: &TaskRecord, stage: TestStage) -> Result<Vec<TestedVersion>> {
    let mut versions = Vec::new();
    for r in &task.repositories {
        let sha = match stage {
            TestStage::Submission => &r.submitted_commit,
            TestStage::FinalDelivery => &r.integrated_commit,
        };
        let sha = sha.as_ref().context("Missing pinned commit")?;
        ensure!(oid(sha), "Invalid pinned commit");
        versions.push(TestedVersion::Git {
            repository_id: r.repository_id.clone(),
            tested_commit_sha: sha.clone(),
        });
    }
    for n in &task.non_git_targets {
        let pin = n.submission.as_ref().context("Missing pinned snapshot")?;
        versions.push(TestedVersion::Snapshot {
            target_id: n.path.clone(),
            artifact_id: pin.artifact_id.clone(),
            content_hash: pin.content_hash.clone(),
        });
    }
    ensure!(!versions.is_empty(), "No pinned inputs");
    Ok(versions)
}
pub(super) fn confirm_inputs(
    root: &Path,
    task: &TaskRecord,
    stage: TestStage,
) -> Result<Vec<TestedVersion>> {
    let values = versions(task, stage)?;
    for (repo, version) in task.repositories.iter().zip(&values) {
        managed_checkout(task, repo)?;
        let TestedVersion::Git {
            tested_commit_sha, ..
        } = version
        else {
            bail!("Expected Git input")
        };
        ensure!(
            branch_at(&repo.worktree_path, &repo.task_branch)? == *tested_commit_sha,
            "Candidate branch moved"
        );
        check_clean(&repo.worktree_path, false)?;
    }
    for n in &task.non_git_targets {
        ensure!(
            review::verify_pinned_submission(root, task, n)?.is_complete(),
            "Incomplete snapshot"
        );
    }
    Ok(values)
}

pub(super) fn relative_command(store: &TaskStore, task: &TaskRecord, command: &str) -> Result<()> {
    let task_dir = store
        .data_dir()
        .join("tasks/super-agent")
        .join(&task.task_id);
    let mut paths = vec![
        task_dir.join("tester-author"),
        task_dir.join("tester-verify"),
    ];
    for repo in &task.repositories {
        // Includes the source, Coder and detached Reviewer worktrees.
        for field in fields(&git_bytes(
            &repo.worktree_path,
            &["worktree", "list", "--porcelain", "-z"],
        )?)? {
            if let Some(path) = field.strip_prefix("worktree ") {
                paths.push(path.into());
            }
        }
    }
    for target in &task.non_git_targets {
        paths.push(target.path.clone());
        if let Some(pin) = &target.submission {
            paths.push(pin.directory.clone());
        }
    }
    for member in [&task.tester, &task.coder, &task.reviewer] {
        if let Some(id) = &member.session_id {
            paths.push(
                crate::runtime::SessionStore::new(store.db().clone())
                    .workspace(id, &store.data_dir().join("data/workspaces"))?,
            );
        }
    }
    let normalize = |s: &str| {
        if cfg!(windows) {
            crate::worktree::git_path_text(s)
                .replace('\\', "/")
                .to_lowercase()
        } else {
            s.to_owned()
        }
    };
    let command = normalize(command);
    for path in paths {
        let path = normalize(path.to_str().context("Unrepresentable checkout path")?);
        ensure!(
            !command
                .match_indices(&path)
                .any(|(i, _)| command[i + path.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c == '/' || c.is_whitespace() || "'\";:|&<>)]".contains(c))),
            "Use paths relative to the repository root in the test command"
        );
    }
    Ok(())
}

fn check_plan(store: &TaskStore, task: &TaskRecord, check: &Check) -> Result<()> {
    ensure!(
        task.spec
            .acceptance_criteria
            .iter()
            .any(|c| c.id == check.criterion)
            && !check.test_id.trim().is_empty()
            && !check.plan_id.trim().is_empty()
            && !check.command.trim().is_empty(),
        "Incomplete test plan entry"
    );
    relative_command(store, task, &check.command)?;
    super::formats::Parser::new(&check.expected)?;
    Ok(())
}
#[derive(Serialize, Deserialize)]
struct Plan {
    versions: Vec<TestedVersion>,
    checks: Vec<Check>,
}

fn plan_key(task: &TaskRecord, stage: TestStage, id: &str) -> Result<String> {
    let scope = (
        &task.task_id,
        task.spec_version,
        task.review_round,
        stage,
        id,
    );
    Ok(format!(
        "tester.plan.{}",
        digest(&serde_json::to_vec(&scope)?)
    ))
}

pub(super) fn artifacts(root: &Path, task: &TaskRecord) -> PathBuf {
    root.join("tasks/super-agent")
        .join(&task.task_id)
        .join("artifacts")
}

/// Freeze the host-approved commands and complete target set before dispatch.
/// Run requests can select only a check from this immutable plan.
pub fn reserve_test_plan(store: &TaskStore, task_id: &str, checks: &[Check]) -> Result<()> {
    let task = store.get_task(task_id)?.context("Unknown task")?;
    let first = checks.first().context("Empty test plan")?;
    let mut keys = BTreeSet::new();
    for check in checks {
        check_plan(store, &task, check)?;
        ensure!(
            first.plan_id == check.plan_id
                && first.stage == check.stage
                && keys.insert((&check.criterion, &check.test_id)),
            "Conflicting test plan entries"
        );
        let known = match &check.target {
            InputTarget::Repository(id) => task.repositories.iter().any(|r| r.repository_id == *id),
            InputTarget::Snapshot(path) => task.non_git_targets.iter().any(|n| n.path == *path),
        };
        ensure!(known, "Unknown plan target");
    }
    ensure!(
        task.spec
            .acceptance_criteria
            .iter()
            .all(|ac| checks.iter().any(|c| c.criterion == ac.id)),
        "Test plan omits an acceptance criterion"
    );
    let plan = Plan {
        versions: confirm_inputs(store.data_dir(), &task, first.stage)?,
        checks: checks.to_vec(),
    };
    let bytes = serde_json::to_vec(&plan)?;
    let hash = digest(&bytes);
    store.write_artifact(task_id, &format!("test-plan-{hash}.json"), &bytes)?;
    let key = plan_key(&task, first.stage, &first.plan_id)?;
    store.run_tx("reserve test plan", |tx| {
        let current = load_record_conn(tx, task_id)?.context("Task disappeared")?;
        if plan_key(&current, first.stage, &first.plan_id)? != key
            || versions(&current, first.stage)? != plan.versions
        {
            return Err(anyhow::anyhow!("Candidate changed during plan preparation").into());
        }
        claim_operation(tx, &key, "tester.plan", task_id, &hash)
    })?;
    Ok(())
}

fn load_plan(
    conn: &rusqlite::Connection,
    root: &Path,
    task: &TaskRecord,
    stage: TestStage,
    id: &str,
) -> Result<Plan> {
    let (kind, owner, hash) =
        operation_row(conn, &plan_key(task, stage, id)?)?.context("Missing approved test plan")?;
    ensure!(
        kind == "tester.plan" && owner == task.task_id && hash.len() == 64 && oid(&hash),
        "Invalid plan reservation"
    );
    let bytes = fs::read(artifacts(root, task).join(format!("test-plan-{hash}.json")))?;
    ensure!(digest(&bytes) == hash, "Test plan artifact changed");
    let plan: Plan = serde_json::from_slice(&bytes)?;
    ensure!(
        versions(task, stage)? == plan.versions,
        "Test plan pins changed"
    );
    Ok(plan)
}

pub async fn run_pinned(
    store: &TaskStore,
    executor: &mut ToolLoopExecutor,
    task_id: &str,
    job_id: uuid::Uuid,
    check: &Check,
    timeout: Duration,
) -> Result<RunReceipt> {
    let task = store.get_task(task_id)?.context("Unknown task")?;
    check_plan(store, &task, check)?;
    let plan = store
        .db()
        .task_read(|conn| load_plan(conn, store.data_dir(), &task, check.stage, &check.plan_id))?;
    ensure!(
        plan.checks.contains(check),
        "Command differs from the approved plan"
    );
    let tester = member(store, &task, MemberRole::Tester)?;
    let session_id = tester.id().to_owned();
    let incarnation = tester.incarnation().to_owned();
    let pinned = confirm_inputs(store.data_dir(), &task, check.stage)?;
    let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let mut mounts = Vec::new();
    let mut selected = None;
    let mut inputs = Vec::new();
    for repo in &task.repositories {
        let idx = mounts.len();
        let dest = temp.path().join(idx.to_string());
        let TestedVersion::Git {
            tested_commit_sha, ..
        } = &pinned[idx]
        else {
            bail!("Expected pinned commit")
        };
        isolated_checkout(&repo.worktree_path, &dest, tested_commit_sha, None)?;
        clean(&dest)?;
        ensure!(
            git(&dest, &["rev-parse", "HEAD"])? == *tested_commit_sha,
            "Incorrect pinned checkout"
        );
        let list = git_bytes(&dest, &["ls-files", "-z"])?;
        let paths = fields(&list)?
            .into_iter()
            .map(PathBuf::from)
            .chain([PathBuf::from(".git/HEAD")]);
        inputs.push(InputFiles::capture(&dest, paths)?);
        if check.target == InputTarget::Repository(repo.repository_id.clone()) {
            selected = Some(idx);
        }
        mounts.push(dest);
    }
    for n in &task.non_git_targets {
        let idx = mounts.len();
        let manifest = review::verify_pinned_submission(store.data_dir(), &task, n)?;
        let dir = temp.path().join(idx.to_string());
        let source = &n
            .submission
            .as_ref()
            .context("No pinned snapshot")?
            .directory;
        let copy = isolation::create_snapshot(&source.join("payload"), &dir)?;
        ensure!(
            copy.is_complete() && copy.entries == manifest.entries,
            "Snapshot copy differs from the pin"
        );
        isolation::verify_snapshot_payload(&dir)?;
        if check.target == InputTarget::Snapshot(n.path.clone()) {
            selected = Some(idx);
        }
        let payload = dir.join("payload");
        let extra = if check.target == InputTarget::Snapshot(n.path.clone()) {
            snapshot::materialize(store.data_dir(), task_id, &check.snapshot_files, &payload)?;
            Some(&check.snapshot_files)
        } else {
            None
        };
        inputs.push(InputFiles::capture(
            &payload,
            manifest
                .entries
                .iter()
                .map(|entry| PathBuf::from(&entry.path))
                .chain(
                    extra
                        .into_iter()
                        .flat_map(|files| files.keys().map(PathBuf::from)),
                ),
        )?);
        mounts.push(payload);
    }
    let selected = selected.context("Unknown working directory target")?;
    let cwd = mounts.swap_remove(selected);
    let scratch = temp.path().join("out");
    let (observer, mut done) = Observer::new(scratch.clone(), &check.expected)?;
    let junit = JunitFiles::prepare(&cwd, &scratch)?;
    let observer = Arc::new(observer);
    let mut args = json!({"command":check.command, "run_in_background":true,"timeout":u64::try_from(timeout.as_millis())?});
    if let Some(shell) = &check.shell {
        args["shell"] = json!(shell);
    }
    let started_at = chrono::Utc::now().to_rfc3339();
    let started = executor
        .start_pinned_shell(store.data_dir(), &session_id, &cwd, args, observer.clone())
        .await?;
    let shell_job_id = started.job.clone();
    let isolation = started.isolation.clone();
    let executable = started.executable.clone();
    let (post, post_done) = oneshot::channel::<bool>();
    let store = store.clone();
    let check = check.clone();
    let (keep_running, mut caller_gone) = oneshot::channel::<()>();
    let owner = tokio::spawn(async move {
        // The host owns the checkout until the supervised shell terminates.
        // Dropping a caller requests a stop and still records the terminal receipt.
        let _checkout = temp;
        let hook_allowed = post_done.await.unwrap_or(false);
        if !hook_allowed {
            crate::tools::tasks::execute_for_session_async(
                "TaskStop",
                json!({"task_id":shell_job_id}),
                store.data_dir(),
                &session_id,
            )
            .await?;
        }
        let output = tokio::select! {
            result=&mut done => result?,
            _=&mut caller_gone => {
                crate::tools::tasks::execute_for_session_async("TaskStop",json!({"task_id":shell_job_id}),store.data_dir(),&session_id).await?;
                done.await?
            }
        };
        let ended_at = chrono::Utc::now().to_rfc3339();
        let inputs_valid = inputs.iter().all(|i| i.verify().is_ok());
        let (streams, parsed) = observer.evidence();
        let mut log = review::redacted_body(
            &json!({"stdout":output["stdout"],"stderr":output["stderr"],"error":output["error"],"streams":streams}),
        );
        let (outcome, reason, counts, named_check) = run_result(
            &output,
            hook_allowed,
            inputs_valid,
            parsed,
            &junit,
            &check.expected,
            &mut log,
        );
        let id = uuid::Uuid::new_v4();
        let log = serde_json::to_vec(&log)?;
        let receipt = RunReceipt {
            id,
            task_id: task.task_id.clone(),
            spec_version: task.spec_version,
            round: task.review_round,
            session_id,
            incarnation,
            job_id,
            command_ref: digest(&serde_json::to_vec(&check)?),
            check,
            versions: pinned,
            started_at,
            ended_at,
            exit_code: output["exit_code"].as_i64(),
            signal: output["signal"].as_i64(),
            outcome,
            isolation,
            shell_job_id,
            executable,
            counts,
            executed: counts.executed(),
            named_check,
            reason,
            log_sha256: digest(&log),
        };
        let current = store.get_task(&task.task_id)?.context("Task disappeared")?;
        ensure!(
            confirm_inputs(store.data_dir(), &current, receipt.check.stage)? == receipt.versions,
            "Candidate changed during run"
        );
        let encoded = serde_json::to_vec(&receipt)?;
        store.write_artifact(&task.task_id, &format!("test-{id}.log"), &log)?;
        store.write_artifact(&task.task_id, &format!("test-{id}.json"), &encoded)?;
        store.run_tx("record host test run", |tx| {
            let current = load_record_conn(tx, &task.task_id)?.context("Task disappeared")?;
            verify_binding(tx, &current, &receipt)?;
            claim_operation(
                tx,
                &format!("tester.run.{id}"),
                "tester.run",
                &task.task_id,
                &digest(&encoded),
            )
        })?;
        Ok::<_, anyhow::Error>(receipt)
    });
    let result = executor.wait_pinned_shell(started, post, owner).await?;
    drop(keep_running);
    result
}
/// Prefer the console's case counts when XML describes the same run. A suite
/// failure from either source is authoritative, even if the shell exited zero.
fn run_result(
    output: &serde_json::Value,
    allowed: bool,
    inputs_valid: bool,
    parsed: (Option<Counts>, Option<String>),
    junit: &JunitFiles,
    expected: &Option<OutputMatch>,
    log: &mut serde_json::Value,
) -> (RunOutcome, Option<String>, Counts, Option<String>) {
    use RunOutcome::*;
    let (cli, parse_error) = parsed;
    let mut counts = cli.unwrap_or_default();
    let mut named_check = None;
    let evidence = (|| -> Result<()> {
        ensure!(inputs_valid, "Pinned inputs changed");
        let mut xml = Counts::default();
        let reports = junit.read(&mut xml);
        if cli.is_none() {
            counts = xml;
        }
        counts.suite_failed |= xml.suite_failed || xml.failed > 0;
        log["reports"] = reports?;
        if let Some(error) = parse_error {
            bail!("{error}");
        }
        if cli.is_none() && log["reports"].as_array().is_some_and(Vec::is_empty) {
            let mut parser = super::formats::Parser::new(expected)?;
            for stream in log["streams"].as_array().context("Missing log streams")? {
                if let Some(line) = stream["matched_line"].as_str() {
                    parser.line(line)?;
                }
            }
            named_check = parser.witness;
        }
        Ok(())
    })();
    let outcome = if !inputs_valid {
        InvalidEvidence
    } else if !allowed || output["cancelled"] == true {
        Cancelled
    } else if output["timed_out"] == true {
        TimedOut
    } else if output["exit_code"].as_i64() != Some(0)
        || output["signal"].is_i64()
        || counts.suite_failed
        || counts.failed > 0
    {
        Failed
    } else if evidence.is_ok() && (counts.passed > 0 || named_check.is_some()) {
        Passed
    } else {
        InvalidEvidence
    };
    let reason = evidence.err().map(|e| e.to_string()).or_else(|| {
        (outcome == InvalidEvidence).then(|| {
            "Run a non-skipped case or supply a matching named check for an unrecognised runner"
                .into()
        })
    });
    (outcome, reason, counts, named_check)
}

fn verify_binding(c: &rusqlite::Connection, task: &TaskRecord, r: &RunReceipt) -> Result<()> {
    ensure!(
        task.task_id == r.task_id
            && task.spec_version == r.spec_version
            && task.review_round == r.round
            && task.tester.session_id.as_ref() == Some(&r.session_id)
            && versions(task, r.check.stage)? == r.versions,
        "Stale Tester receipt"
    );
    ensure!(c.prepare("SELECT 1 FROM deepseek_code_sa_member_sessions m JOIN deepseek_code_conversations v
        ON (v.id,v.incarnation)=(m.session_id,m.incarnation) JOIN deepseek_code_sa_member_sessions p ON p.task_id=m.task_id
        JOIN deepseek_code_conversations router ON (router.id,router.incarnation)=(p.session_id,p.incarnation)
        WHERE m.task_id=?1 AND m.role='tester' AND m.session_id=?2 AND m.incarnation=?3 AND v.archived=0
        AND p.role='router' AND router.id=?4 AND router.archived=0")?.exists([&task.task_id,&r.session_id,&r.incarnation,&task.router_session_id])?,
        "Receipt producer is no longer the admitted Tester");
    Ok(())
}
pub(crate) fn verify_report(
    c: &rusqlite::Connection,
    root: &Path,
    task: &TaskRecord,
    report: &TestReport,
) -> Result<()> {
    let artifacts = artifacts(root, task);
    let plan = load_plan(c, root, task, report.stage, &report.plan_id)?;
    ensure!(
        report
            .acceptance_results
            .iter()
            .map(|row| row.tests.len())
            .sum::<usize>()
            == plan.checks.len(),
        "Report omits planned tests"
    );
    for row in &report.acceptance_results {
        for test in &row.tests {
            if test.result == ReportedTestResult::NotRun {
                let check = plan
                    .checks
                    .iter()
                    .find(|ch| ch.test_id == test.test_id && ch.criterion == row.criterion)
                    .context("Unknown unexecuted check")?;
                ensure!(
                    report.verdict == super::super::model::TestVerdict::Fail
                        && test.command_ref == digest(&serde_json::to_vec(check)?)
                        && test.evidence_ref.is_empty()
                        && test.reason.as_ref().is_some_and(|s| !s.trim().is_empty()),
                    "Explain each planned check not run in a FAIL report"
                );
                continue;
            }
            let id = uuid::Uuid::parse_str(&test.evidence_ref)?;
            let (kind, owner, hash) = operation_row(c, &format!("tester.run.{id}"))?
                .context("Missing host test receipt")?;
            ensure!(
                kind == "tester.run" && owner == task.task_id,
                "Foreign receipt"
            );
            let raw = fs::read(artifacts.join(format!("test-{id}.json")))?;
            ensure!(digest(&raw) == hash, "Receipt artifact changed");
            let r: RunReceipt = serde_json::from_slice(&raw)?;
            verify_binding(c, task, &r)?;
            snapshot::verify(root, &task.task_id, &r.check.snapshot_files)?;
            let result = match r.outcome {
                RunOutcome::Passed
                    if r.exit_code == Some(0) && (r.executed > 0 || r.named_check.is_some()) =>
                {
                    ReportedTestResult::Pass
                }
                RunOutcome::Failed | RunOutcome::Cancelled | RunOutcome::TimedOut => {
                    ReportedTestResult::Fail
                }
                _ => bail!("Run has no passing or failing evidence"),
            };
            ensure!(
                plan.checks.contains(&r.check)
                    && r.id == id
                    && r.check.stage == report.stage
                    && r.check.plan_id == report.plan_id
                    && r.check.criterion == row.criterion
                    && r.check.test_id == test.test_id
                    && r.command_ref == test.command_ref
                    && result == test.result,
                "Test result or plan differs from receipt"
            );
            ensure!(
                digest(&fs::read(artifacts.join(format!("test-{id}.log")))?) == r.log_sha256,
                "Test log changed"
            );
        }
    }
    confirm_inputs(root, task, report.stage)?;
    for defect in &report.defects {
        ensure!(
            report
                .acceptance_results
                .iter()
                .any(|row| row.criterion == defect.criterion
                    && row.tests.iter().any(|test| test.test_id == defect.test_id
                        && test.evidence_ref == defect.evidence_ref)),
            "Defect evidence differs from its failed test"
        );
    }
    Ok(())
}
