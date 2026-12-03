use super::promotion::member;
use super::*;
use crate::super_agent::{
    isolation,
    model::{ReportedTestResult, TestStage, TestedVersion},
    review,
    store::{claim_operation, load_record_conn, operation_row, TaskDatabase},
    MemberRole, TaskStore, TestReport,
};
use anyhow::bail;
use serde_json::json;
use std::{fs, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputTarget {
    Repository(String),
    Snapshot(PathBuf),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckProtocol {
    /// Numbered, flat TAP version 13 with one complete plan and no skipped cases.
    Tap13,
    /// A directly executed comparison of two pinned files. Exit 1 means they differ.
    CompareFiles,
}
/// Host-approved check. A tool adapter may select its ID, but must obtain the
/// argv, plan and target from its trusted reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub plan_id: String,
    pub criterion: String,
    pub test_id: String,
    pub stage: TestStage,
    pub target: InputTarget,
    pub argv: Vec<String>,
    pub protocol: CheckProtocol,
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
    pub exit_code: i64,
    pub executed: u32,
    pub log_sha256: String,
}

fn versions(task: &TaskRecord, stage: TestStage) -> Result<Vec<TestedVersion>> {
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
fn confirm_inputs(root: &Path, task: &TaskRecord, stage: TestStage) -> Result<Vec<TestedVersion>> {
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
        clean(&repo.worktree_path)?;
    }
    for n in &task.non_git_targets {
        ensure!(
            review::verify_pinned_submission(root, task, n)?.is_complete(),
            "Incomplete snapshot"
        );
    }
    Ok(values)
}

fn check_plan(task: &TaskRecord, check: &Check) -> Result<()> {
    ensure!(
        task.spec
            .acceptance_criteria
            .iter()
            .any(|c| c.id == check.criterion)
            && !check.test_id.trim().is_empty()
            && !check.plan_id.trim().is_empty()
            && !check.argv.is_empty()
            && !check.argv[0].is_empty(),
        "Incomplete test plan entry"
    );
    if check.protocol == CheckProtocol::CompareFiles {
        ensure!(
            check.argv.len() == 3
                && check.argv[0] == "/usr/bin/cmp"
                && check.argv[1..].iter().all(|p| !p.starts_with('-')
                    && crate::super_agent::discovery::is_plain_relative_path(p)),
            "Expected direct comparison of two pinned files"
        );
    }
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

fn artifacts(root: &Path, task: &TaskRecord) -> PathBuf {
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
        check_plan(&task, check)?;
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

fn count_cases(check: &Check, code: i64, stdout: &str) -> Result<u32> {
    if check.protocol == CheckProtocol::CompareFiles {
        ensure!(matches!(code, 0 | 1), "Comparison failed to execute");
        return Ok(1);
    }
    ensure!(matches!(code, 0 | 1), "Unexpected TAP runner exit status");
    let mut lines = stdout.lines();
    ensure!(
        lines.next() == Some("TAP version 13"),
        "Missing TAP version"
    );
    let mut count = 0u32;
    let mut failed = false;
    let mut planned = None;
    for line in lines {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        ensure!(
            !line.contains('#') && !line.starts_with("Bail out!"),
            "Skipped, TODO or incomplete test"
        );
        if let Some(end) = line.strip_prefix("1..") {
            ensure!(
                planned.is_none() && (count == 0 || end.parse::<u32>()? == count),
                "Invalid TAP plan"
            );
            planned = Some(end.parse::<u32>()?);
        } else {
            let (pass, rest) = if let Some(rest) = line.strip_prefix("ok ") {
                (true, rest)
            } else {
                (
                    false,
                    line.strip_prefix("not ok ")
                        .context("Unexpected TAP record")?,
                )
            };
            let number = rest
                .split_once(" - ")
                .map_or(rest, |(id, _)| id)
                .parse::<u32>()?;
            count = count.checked_add(1).context("Test count overflow")?;
            ensure!(number == count, "Missing or repeated TAP case");
            failed |= !pass;
        }
    }
    ensure!(
        count > 0 && planned == Some(count) && failed == (code != 0),
        "Zero, incomplete or contradictory test result"
    );
    Ok(count)
}

pub async fn run_pinned(
    store: &TaskStore,
    task_id: &str,
    job_id: uuid::Uuid,
    check: &Check,
    timeout: Duration,
) -> Result<RunReceipt> {
    ensure!(
        cfg!(target_os = "linux"),
        "Pinned test execution is unavailable on this platform"
    );
    ensure!(
        !timeout.is_zero() && timeout <= Duration::from_secs(3600),
        "Invalid test timeout"
    );
    let task = store.get_task(task_id)?.context("Unknown task")?;
    check_plan(&task, check)?;
    let plan = store
        .db()
        .task_read(|conn| load_plan(conn, store.data_dir(), &task, check.stage, &check.plan_id))?;
    ensure!(
        plan.checks.contains(check),
        "Command differs from the approved plan"
    );
    let tester = member(store, &task, MemberRole::Tester)?;
    let _identity = tester.hold_incarnation()?;
    let pinned = confirm_inputs(store.data_dir(), &task, check.stage)?;
    let temp = tempfile::tempdir()?;
    let mut mounts = Vec::new();
    let mut selected = None;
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
        mounts.push(dir.join("payload"));
    }
    let selected = selected.context("Unknown working directory target")?;
    if check.protocol == CheckProtocol::CompareFiles {
        for rel in &check.argv[1..] {
            let file = mounts[selected].join(rel).canonicalize()?;
            ensure!(
                file.starts_with(mounts[selected].canonicalize()?) && file.is_file(),
                "Comparison operand outside pinned inputs"
            );
        }
    }
    let mut command = crate::tools::sandbox::pinned_command(&mounts, selected, &check.argv)?;
    let started_at = chrono::Utc::now().to_rfc3339();
    let output =
        crate::tools::bash_process::run_raw(&mut command, timeout, 1024 * 1024, None).await?;
    let ended_at = chrono::Utc::now().to_rfc3339();
    ensure!(
        output["timed_out"] == false
            && output["stdout_truncated"] == false
            && output["stderr_truncated"] == false,
        "Interrupted or truncated test run"
    );
    let code = output["exit_code"]
        .as_i64()
        .context("Test command has no exit status")?;
    let stdout = output["stdout"].as_str().context("Missing test output")?;
    let stderr = output["stderr"]
        .as_str()
        .context("Missing test diagnostics")?;
    ensure!(
        !stderr.lines().any(|l| l.starts_with("bwrap:")),
        "Sandbox setup failed: {stderr}"
    );
    let executed = count_cases(check, code, stdout)?;
    let log = serde_json::to_vec(&review::redacted_body(
        &json!({"stdout":stdout,"stderr":stderr}),
    ))?;
    let id = uuid::Uuid::new_v4();
    let receipt = RunReceipt {
        id,
        task_id: task_id.into(),
        spec_version: task.spec_version,
        round: task.review_round,
        session_id: tester.id().into(),
        incarnation: tester.incarnation().into(),
        job_id,
        check: check.clone(),
        command_ref: digest(&serde_json::to_vec(&check)?),
        versions: pinned,
        started_at,
        ended_at,
        exit_code: code,
        executed,
        log_sha256: digest(&log),
    };
    let current = store.get_task(task_id)?.context("Task disappeared")?;
    ensure!(
        confirm_inputs(store.data_dir(), &current, check.stage)? == receipt.versions,
        "Input changed during run"
    );
    let encoded = serde_json::to_vec(&receipt)?;
    store.write_artifact(task_id, &format!("test-{id}.log"), &log)?;
    store.write_artifact(task_id, &format!("test-{id}.json"), &encoded)?;
    store.run_tx("record host test run", |tx| {
        let current = load_record_conn(tx, task_id)?.context("Task disappeared")?;
        verify_binding(tx, &current, &receipt)?;
        claim_operation(
            tx,
            &format!("tester.run.{id}"),
            "tester.run",
            task_id,
            &digest(&encoded),
        )
    })?;
    Ok(receipt)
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
            let result = if r.exit_code == 0 {
                ReportedTestResult::Pass
            } else {
                ReportedTestResult::Fail
            };
            ensure!(
                plan.checks.contains(&r.check)
                    && r.id == id
                    && r.check.stage == report.stage
                    && r.check.plan_id == report.plan_id
                    && r.check.criterion == row.criterion
                    && r.check.test_id == test.test_id
                    && r.command_ref == test.command_ref
                    && r.executed > 0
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
