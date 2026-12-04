//! Model-facing fields are limited to the plan, proposed tips and observed receipt IDs.
use super::{
    assignment::{self, Assignment, Scope},
    *,
};
use crate::db::session_store::TaskState;
use crate::native_engine::tool_loop::ToolLoopExecutor;
use crate::super_agent::store::TaskDatabase;
use crate::super_agent::{
    crp::ToolRuntime,
    isolation,
    model::{Report, ReportKind, TestDefect, TestVerdict, TestedVersion},
    TaskStore,
};
use anyhow::bail;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, time::Duration};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlanRow {
    criterion: String,
    test_id: String,
    target: String,
    command: String,
    assertion: String,
    #[serde(default)]
    setup: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TestPlan {
    checks: Vec<PlanRow>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchSubmission {
    plan_id: String,
    repositories: Vec<PatchRow>,
    #[serde(default)]
    snapshot_files: Vec<snapshot::Source>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchRow {
    repository_id: String,
    base: String,
    tip: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unrun {
    test_id: String,
    reason: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportedRun {
    receipt_id: uuid::Uuid,
    result: crate::super_agent::model::TestVerdict,
    quote: Option<String>,
    count: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultSubmission {
    #[serde(default)]
    not_run: Vec<Unrun>,
    verdict: TestVerdict,
    receipts: Vec<ReportedRun>,
    #[serde(default)]
    defects: Vec<TestDefect>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    test_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    kind: String,
    payload: Value,
}

fn decode<T: serde::de::DeserializeOwned>(value: Value, hint: &str) -> Result<T> {
    serde_json::from_value(value).with_context(|| format!("Correct {hint}"))
}

fn checks(plan: &TestPlan, task: &TaskRecord, scope: &Scope, plan_id: &str) -> Result<Vec<Check>> {
    let criteria: BTreeSet<_> = task
        .spec
        .acceptance_criteria
        .iter()
        .map(|ac| ac.id.as_str())
        .collect();
    let mut seen = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut result = Vec::new();
    for row in &plan.checks {
        ensure!(
            criteria.contains(row.criterion.as_str()),
            "Use a criterion ID from the Task Specification; unknown criterion {}",
            row.criterion
        );
        ensure!(
            !row.test_id.trim().is_empty() && ids.insert(&row.test_id),
            "Give each check a unique nonempty test_id"
        );
        ensure!(
            !row.command.trim().is_empty() && !row.assertion.trim().is_empty(),
            "Provide the command and expected assertion for {}",
            row.test_id
        );
        seen.insert(row.criterion.as_str());
        let target = scope
            .pins
            .iter()
            .find_map(|version| match version {
                TestedVersion::Git { repository_id, .. } if repository_id == &row.target => {
                    Some(InputTarget::Repository(repository_id.clone()))
                }
                TestedVersion::Snapshot { target_id, .. }
                    if target_id.to_str() == Some(row.target.as_str()) =>
                {
                    Some(InputTarget::Snapshot(target_id.clone()))
                }
                _ => None,
            })
            .context("Use a target ID listed in this Tester assignment")?;
        result.push(Check {
            plan_id: plan_id.into(),
            criterion: row.criterion.clone(),
            test_id: row.test_id.clone(),
            stage: scope.turn.stage(),
            target,
            command: row.command.clone(),
            shell: None,
            snapshot_files: Default::default(),
        });
    }
    ensure!(
        !seen.is_empty() && seen == criteria,
        "Include at least one check for every acceptance criterion"
    );
    Ok(result)
}

fn plan_report(store: &TaskStore, task: &TaskRecord, id: &str) -> Result<Report> {
    store
        .reports(&task.task_id)?
        .into_iter()
        .find(|r| {
            r.report_id == id
                && r.kind == ReportKind::TestPlan
                && !r.invalidated
                && r.spec_version == task.spec_version
                && r.round == task.review_round
        })
        .context("Use the test_plan report_id from this task, specification and round")
}
fn patch_files(
    store: &TaskStore,
    task: &TaskRecord,
    scope: &Scope,
) -> Result<BTreeMap<PathBuf, snapshot::Files>> {
    let id = scope
        .turn
        .patch()
        .context("Select the submitted test_patch for verification")?;
    let patch = store
        .reports(&task.task_id)?
        .into_iter()
        .find(|r| {
            r.report_id == id
                && r.kind == ReportKind::TestPatch
                && !r.invalidated
                && r.spec_version == task.spec_version
                && r.round == task.review_round
        })
        .context("Use a current test_patch report_id from this task")?;
    ensure!(
        patch.body["plan_id"].as_str() == scope.turn.plan(),
        "Choose the test_patch submitted for this plan"
    );
    if matches!(scope.turn, TesterTurn::RunSubmission { .. }) {
        for repo in &task.repositories {
            ensure!(
                patch.body["ranges"][&repo.repository_id]["tip"].as_str()
                    == repo.submitted_commit.as_deref(),
                "Promote the submitted test_patch before verifying this candidate"
            );
        }
    }
    Ok(serde_json::from_value(
        patch.body["snapshot_files"].clone(),
    )?)
}
pub(super) fn plan_checks(
    store: &TaskStore,
    task: &TaskRecord,
    b: &Assignment,
) -> Result<Vec<Check>> {
    let id = b
        .scope
        .turn
        .plan()
        .context("Run checks in a verification turn after submitting test_patch")?;
    let report = plan_report(store, task, id)?;
    let plan: TestPlan = decode(report.body["plan"].clone(), "test_plan.checks")?;
    let files = patch_files(store, task, &b.scope)?;
    let mut checks = checks(&plan, task, &b.scope, &b.origin(store)?.to_string())?;
    for check in &mut checks {
        if let InputTarget::Snapshot(path) = &check.target {
            check.snapshot_files = files.get(path).cloned().unwrap_or_default();
        }
    }
    Ok(checks)
}
pub(crate) fn turn_prompt(
    store: &TaskStore,
    task: &TaskRecord,
    scope: &Scope,
    workspace: &Path,
) -> Result<String> {
    runner::confirm_inputs(store.data_dir(), task, scope.turn.stage())?;
    let mut locations = Vec::new();
    for (i, n) in task.non_git_targets.iter().enumerate() {
        let manifest =
            crate::super_agent::review::verify_pinned_submission(store.data_dir(), task, n)?;
        let dir = workspace.join(format!("snapshot-{}-{i}", scope.purpose()?));
        if !dir.exists() {
            let tmp = tempfile::tempdir_in(workspace)?;
            let copy = tmp.path().join("copy");
            let source = n
                .submission
                .as_ref()
                .context("Pin the snapshot before launch")?;
            let copied = isolation::create_snapshot(&source.directory.join("payload"), &copy)?;
            ensure!(
                copied.is_complete() && copied.entries == manifest.entries,
                "Tester snapshot copy differs from pin"
            );
            if let Err(e) = fs::rename(copy, &dir) {
                if !dir.is_dir() {
                    return Err(e.into());
                }
            }
        }
        let copy = isolation::verify_snapshot_payload(&dir)?;
        ensure!(
            copy.entries == manifest.entries,
            "Tester snapshot differs from pin"
        );
        locations.push(dir.join("payload"));
    }
    let instruction = if let Some(id) = scope.turn.plan() {
        patch_files(store, task, scope)?;
        let plan = plan_report(store, task, id)?;
        format!("Read checkouts.json for the private repository paths. Run each test_id in this approved plan with CrpRunTest, then submit test with the receipts, results, counts and quotes.\n{}",plan.body["plan"])
    } else {
        "Read checkouts.json in this workspace for the private repository paths. Submit test_plan covering every criterion. Commit test-only changes there and submit every repository's base and tip, including unchanged repositories. For snapshot targets submit new test sources in snapshot_files (target, path, content).".into()
    };
    Ok(format!(
        "{instruction}\nTargets: {}\nSnapshot copies: {}",
        serde_json::to_string(&scope.pins)?,
        serde_json::to_string(&locations)?
    ))
}

/// Publish the private repository map after typed binding and before the child can run.
pub(crate) fn prepare_workspace(
    store: &TaskStore,
    task_id: &str,
    job: &str,
    workspace: &Path,
) -> Result<()> {
    let b: Assignment = store
        .db()
        .task_state(&format!("tester.turn.{job}"))?
        .context("Missing Tester assignment")?;
    let task = store.get_task(task_id)?.context("Missing Tester task")?;
    b.scope.check(&task)?;
    let mut paths = BTreeMap::new();
    for (repo, version) in task.repositories.iter().zip(&b.scope.pins) {
        let path = if matches!(b.scope.turn, TesterTurn::Author) {
            prepare_test_checkout(
                store,
                task_id,
                &repo.repository_id,
                b.origin(store)?,
                &TestPathPolicy::default(),
            )?
        } else {
            let TestedVersion::Git {
                tested_commit_sha, ..
            } = version
            else {
                bail!("Missing Git pin")
            };
            let dest = workspace.join(digest(repo.repository_id.as_bytes()));
            if !dest.try_exists()? {
                let tmp = tempfile::tempdir_in(workspace)?;
                let copy = tmp.path().join("copy");
                isolated_checkout(&repo.worktree_path, &copy, tested_commit_sha, None)?;
                if let Err(e) = fs::rename(copy, &dest) {
                    if !dest.is_dir() {
                        return Err(e.into());
                    }
                }
            }
            ensure!(
                git(&dest, &["rev-parse", "HEAD"])? == *tested_commit_sha,
                "Tester checkout moved"
            );
            clean(&dest)?;
            dest
        };
        paths.insert(&repo.repository_id, path);
    }
    let mut file = tempfile::NamedTempFile::new_in(workspace)?;
    serde_json::to_writer_pretty(&mut file, &paths)?;
    file.persist(workspace.join("checkouts.json"))?;
    Ok(())
}

pub(crate) fn submit(runtime: &ToolRuntime, input: Value, call: &str) -> Result<Value> {
    let (task, b) = assignment::authority(runtime)?;
    submit_bound(runtime, &task, &b, input, call)
}
pub(super) fn submit_bound(
    runtime: &ToolRuntime,
    task: &TaskRecord,
    b: &Assignment,
    input: Value,
    call: &str,
) -> Result<Value> {
    ensure!(!call.trim().is_empty(), "Use a tool call ID for submission");
    b.scope.check(task)?;
    ensure!(
        runner::confirm_inputs(&runtime.data_dir, task, b.scope.turn.stage())? == b.scope.pins,
        "The candidate changed. Resume testing from the current pins"
    );
    let store = runtime.store();
    let request: Submission = decode(input, "CrpSubmit: supply only kind and payload")?;
    let mut locations = BTreeMap::new();
    let (kind, body) = match (request.kind.as_str(), &b.scope.turn) {
        ("test_plan", TesterTurn::Author) => {
            let plan: TestPlan = decode(
                request.payload,
                "test_plan: supply checks with criterion, test_id, target, command and assertion",
            )?;
            for check in checks(&plan, task, &b.scope, "author")? {
                runner::relative_command(&store, task, &check.command)?;
            }
            for repo in &task.repositories {
                let path = prepare_test_checkout(
                    &store,
                    &task.task_id,
                    &repo.repository_id,
                    b.origin(&store)?,
                    &TestPathPolicy::default(),
                )?;
                locations.insert(&repo.repository_id, path);
            }
            (ReportKind::TestPlan, json!({"plan":plan,"assignment":b}))
        }
        ("test_patch", TesterTurn::Author) => {
            let patch: PatchSubmission = decode(
                request.payload,
                "test_patch: supply plan_id and repositories with repository_id, base and tip",
            )?;
            let plan = plan_report(&store, task, &patch.plan_id)?;
            let author: Assignment = serde_json::from_value(plan.body["assignment"].clone())?;
            ensure!(
                author.scope == b.scope
                    && author.session == b.session
                    && author.incarnation == b.incarnation
                    && author.origin(&store)? == b.origin(&store)?,
                "Use the plan_id submitted during this authoring turn"
            );
            let mut ranges = BTreeMap::new();
            for row in patch.repositories {
                let repo = task
                    .repositories
                    .iter()
                    .find(|r| r.repository_id == row.repository_id)
                    .context("Use a repository_id from this task")?;
                ensure!(
                    repo.submitted_commit.as_ref() == Some(&row.base),
                    "Use the pinned base for {}",
                    row.repository_id
                );
                let policy = TestPathPolicy::default();
                let path = prepare_test_checkout(
                    &store,
                    &task.task_id,
                    &row.repository_id,
                    b.origin(&store)?,
                    &policy,
                )?;
                let range =
                    validate_test_range(&path, &repo.task_branch, &row.base, &row.tip, &policy)
                        .context(
                        "Commit only allowed test files and supply the clean private branch tip",
                    )?;
                ensure!(
                    ranges.insert(row.repository_id, range).is_none(),
                    "Include each repository exactly once"
                );
            }
            ensure!(
                ranges.len() == task.repositories.len(),
                "Include base and tip for every repository, including unchanged ones"
            );
            (
                ReportKind::TestPatch,
                json!({"plan_id":patch.plan_id,"ranges":ranges,"snapshot_files":snapshot::capture(&store,task,patch.snapshot_files)?,"assignment":b}),
            )
        }
        ("test", TesterTurn::RunSubmission { .. } | TesterTurn::RunFinal { .. }) => {
            let result: ResultSubmission = decode(
                request.payload,
                "test: supply verdict and receipts with receipt_id, result, count and a quoted log line for each pass; include defects for failures",
            )?;
            let mut rows = BTreeMap::<String, Vec<Value>>::new();
            if !result.not_run.is_empty() {
                ensure!(
                    result.verdict == TestVerdict::Fail,
                    "Only FAIL may list a planned check as not run"
                );
                let planned = plan_checks(&store, task, b)?;
                for unrun in result.not_run {
                    ensure!(
                        !unrun.reason.trim().is_empty(),
                        "Give a reason for each check not run"
                    );
                    let check = planned
                        .iter()
                        .find(|c| c.test_id == unrun.test_id)
                        .context("Use a planned test_id for each check not run")?;
                    rows.entry(check.criterion.clone()).or_default().push(json!({"test_id":check.test_id,"result":"NOT_RUN","reason":unrun.reason,"command_ref":digest(&serde_json::to_vec(check)?),"evidence_ref":""}));
                }
            }
            for claim in result.receipts {
                let id = claim.receipt_id;
                let bytes = fs::read(
                    store
                        .data_dir()
                        .join("tasks/super-agent")
                        .join(&task.task_id)
                        .join("artifacts")
                        .join(format!("test-{id}.json")),
                )
                .context("Use a receipt ID returned by CrpRunTest for this turn")?;
                let r: RunReceipt = serde_json::from_slice(&bytes)?;
                let same_turn = store.db().task_read(|c| {
                    assignment::origin_job(c, &task.task_id, &r.job_id.to_string())
                })? == b.origin(&store)?.to_string();
                ensure!(
                    same_turn
                        && r.id == id
                        && r.session_id == b.session
                        && r.incarnation == b.incarnation,
                    "Use receipts from this Tester job"
                );
                rows.entry(r.check.criterion).or_default().push(json!({"test_id":r.check.test_id,"command_ref":r.command_ref,"result":claim.result,"evidence_ref":id,
                    "quote":claim.quote.as_deref().map(str::trim),"count":claim.count,"log_path":r.log_path}));
            }
            let rows = rows
                .into_iter()
                .map(|(criterion, tests)| json!({"criterion":criterion,"tests":tests}))
                .collect::<Vec<_>>();
            (
                ReportKind::Test,
                json!({"verdict":result.verdict,"spec_version":task.spec_version,"round":task.review_round,"stage":b.scope.turn.stage(),"plan_id":b.origin(&store)?,"test_plan_report_id":b.scope.turn.plan(),"test_patch_report_id":b.scope.turn.patch(),"assignment":b,"tested_versions":b.scope.pins,"acceptance_results":rows,"defects":result.defects}),
            )
        }
        _ => bail!("Use test_plan or test_patch during authoring and test during verification"),
    };
    let key = format!(
        "tester-submit-{}",
        digest(&serde_json::to_vec(&(b.job, call))?)
    );
    let report=store.record_report(&key,&task.task_id,kind,task.spec_version,task.review_round,body,Some(crate::super_agent::store::ReportProducer::Tester(b)))
        .context("Correct the submission to cover every planned test with its matching receipt and defect evidence")?;
    Ok(json!({"report_id":report.report_id,"kind":kind,"checkouts":locations}))
}

/// Collect durable work for a stopped predecessor; the recovery prompt names only host facts.
pub(crate) fn recovery_work(store: &TaskStore, task: &TaskRecord, job: &str) -> Result<Value> {
    let b: Assignment = store
        .db()
        .task_state(&format!("tester.turn.{job}"))?
        .context("Missing interrupted Tester assignment")?;
    b.scope.check(task)?;
    let origin = b.origin(store)?;
    let mut repositories = Vec::new();
    if b.scope.turn == TesterTurn::Author {
        for repo in &task.repositories {
            let path = prepare_test_checkout(
                store,
                &task.task_id,
                &repo.repository_id,
                origin,
                &TestPathPolicy::default(),
            )?;
            let tip = git(&path, &["rev-parse", "HEAD"])?;
            let base = repo
                .submitted_commit
                .as_deref()
                .context("Missing authoring pin")?;
            validate_test_range(
                &path,
                &repo.task_branch,
                base,
                &tip,
                &TestPathPolicy::default(),
            )
            .context("Inspect the interrupted Tester checkout before resuming")?;
            repositories.push(json!({"repository_id":repo.repository_id,"base":base,"tip":tip}));
        }
    }
    let plan = store.reports(&task.task_id)?.into_iter().rev().find(|r| {
        !r.invalidated
            && r.kind == ReportKind::TestPlan
            && r.body["assignment"]["scope"] == json!(b.scope)
    });
    let receipts = store.db().task_read(|c| {
        let mut sql = c.prepare("SELECT operation_id,payload_hash FROM deepseek_code_sa_operations WHERE task_id=?1 AND kind='tester.run' ORDER BY rowid")?;
        let mut receipts = Vec::new();
        for row in sql.query_map([&task.task_id], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
            let (op,hash) = row?;
            let id: uuid::Uuid = op.strip_prefix("tester.run.").context("Invalid receipt operation")?.parse()?;
            let raw = fs::read(runner::artifacts(store.data_dir(),task).join(format!("test-{id}.json")))?;
            ensure!(digest(&raw) == hash, "Restore the damaged Tester receipt {id}");
            let r: RunReceipt = serde_json::from_slice(&raw)?;
            if r.check.plan_id == origin.to_string() && r.versions == b.scope.pins {
                receipts.push(run_output(&r)?);
            }
        }
        Ok(receipts)
    })?;
    Ok(
        json!({"plan_id":plan.map(|p|p.report_id), "repositories":repositories,"finished_checks":receipts}),
    )
}

pub(crate) const RUN_TIMEOUT: Duration = Duration::from_secs(24 * 3600);

pub(crate) fn run<'a>(
    runtime: &'a ToolRuntime,
    executor: &'a mut ToolLoopExecutor,
    input: Value,
) -> futures::future::BoxFuture<'a, Result<Value>> {
    Box::pin(run_selected(runtime, executor, input))
}

async fn run_selected(
    runtime: &ToolRuntime,
    executor: &mut ToolLoopExecutor,
    input: Value,
) -> Result<Value> {
    let (task, b) = assignment::authority(runtime)?;
    let selector: Selection = decode(input, "CrpRunTest: supply only the planned test_id")?;
    let store = runtime.store();
    let checks = plan_checks(&store, &task, &b)?;
    let check = checks
        .iter()
        .find(|c| c.test_id == selector.test_id)
        .context("Use a test_id from the approved plan")?;
    reserve_test_plan(&store, &task.task_id, &checks)?;
    let receipt = run_pinned(&store, executor, &task.task_id, b.job, check, RUN_TIMEOUT).await?;
    assignment::authorize_tool(runtime, "CrpRunTest", &serde_json::Value::Null)?;
    run_output(&receipt)
}

pub(super) fn run_output(receipt: &RunReceipt) -> Result<Value> {
    let mut response = json!({
        "receipt_id": receipt.id, "test_id": receipt.check.test_id,
        "criterion": receipt.check.criterion, "command": receipt.check.command,
        "versions": receipt.versions, "outcome": receipt.outcome,
        "exit_code": receipt.exit_code, "duration_ms": receipt.duration_ms,
        "log_path": receipt.log_path
    });
    // The artifact holds the complete output. Keep the tool response short.
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(&receipt.log_path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(3200)))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    let tail = String::from_utf8_lossy(&tail);
    let start = tail.char_indices().rev().nth(799).map_or(0, |(i, _)| i);
    response["excerpt"] = json!(&tail[start..]);
    Ok(response)
}
