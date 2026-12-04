//! Host provenance for the independent final reports. The existing operation
//! journal keeps reservations, candidate changes and the completion seal in the
//! same transaction as the records they describe.
use super::*;
use crate::services::background_sessions::{self, JobOwners, JobSnapshot};
use crate::super_agent::{delivery, launcher::LaunchOperation, MemberRole, ReviewStage};

pub(super) fn generation(conn: &Connection, task: &str) -> rusqlite::Result<u64> {
    conn.query_row("SELECT count(*) FROM deepseek_code_sa_operations WHERE task_id=?1 AND kind='candidate.changed'", [task], |r| r.get(0))
}

fn matches_claim(
    conn: &Connection,
    id: &str,
    kind: &str,
    task: &TaskRecord,
    hash: &str,
) -> Result<bool, StoreError> {
    Ok(operation_row(conn, id)?
        .is_some_and(|(k, t, h)| k == kind && t == task.task_id && h == hash))
}

pub(super) fn revoke(conn: &Connection, task: &TaskRecord, cause: &str) -> Result<(), StoreError> {
    if task.tester.session_id.is_none() {
        return Ok(());
    }
    if task.status.is_terminal() {
        return Err(StoreError::Invalid(
            "The terminal task has sealed its candidate".into(),
        ));
    }
    let op = format!("candidate-change.{cause}");
    if !matches_claim(conn, &op, "candidate.changed", task, "")? {
        claim_operation(conn, &op, "candidate.changed", &task.task_id, "")?;
        conn.execute("UPDATE deepseek_code_sa_reports SET invalidated=1 WHERE task_id=?1
            AND kind IN ('REVIEW','HARNESS','TEST') AND json_extract(body_json,'$.stage')='FINAL_DELIVERY'", [&task.task_id])?;
    }
    Ok(())
}

pub(super) fn has_tester(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.prepare(
        "SELECT 1 FROM deepseek_code_sa_tasks WHERE task_id=?1 AND tester_session_id IS NOT NULL",
    )?
    .exists([id])
}

pub(super) fn before_target_write(
    conn: &Connection,
    id: &str,
    changed: impl FnOnce(&TaskRecord) -> bool,
) -> Result<(), StoreError> {
    if has_tester(conn, id)? {
        let task = load_record_conn(conn, id)?.context("Missing task")?;
        if task.status.is_terminal() || changed(&task) {
            revoke(conn, &task, &uuid::Uuid::new_v4().to_string())?;
        }
    }
    Ok(())
}

fn turn_hash(task: &TaskRecord, role: &str, session: &str) -> String {
    let repositories: Vec<_> = task
        .repositories
        .iter()
        .map(|r| {
            (
                &r.repository_id,
                &r.repo_root,
                &r.git_common_dir,
                &r.target_branch,
                &r.task_branch,
                &r.submitted_commit,
                &r.reviewed_commit,
                &r.integrated_commit,
            )
        })
        .collect();
    let snapshots: Vec<_> = task
        .non_git_targets
        .iter()
        .map(|t| {
            (
                &t.path,
                t.submission
                    .as_ref()
                    .map(|p| (&p.artifact_id, &p.content_hash)),
            )
        })
        .collect();
    hash_json(&json!([
        task.task_id,
        repositories,
        snapshots,
        task.spec,
        task.spec_version,
        task.review_round,
        task.candidate_generation,
        role,
        session
    ]))
}

pub(in crate::super_agent) fn admit_turn(
    conn: &Connection,
    draft: &TaskRecord,
    op: &LaunchOperation,
) -> Result<(), StoreError> {
    let task = load_record_conn(conn, &draft.task_id)?.context("Missing task for member turn")?;
    if task.tester.session_id.is_none() {
        return Ok(());
    }
    if task.status.is_terminal() {
        return Err(StoreError::Invalid("The task has already finished".into()));
    }
    claim_operation(
        conn,
        &format!("member-job.{}", op.job_id),
        "member.job",
        &task.task_id,
        &op.session_id,
    )?;
    if op.role == "coder" && op.delivery.is_none() {
        return revoke(conn, &task, &op.job_id);
    }
    if op.role == "tester"
        || (op.role == "reviewer"
            && matches!(op.purpose.as_str(), "final-delivery" | "final-completion"))
    {
        if (
            task.spec_version,
            task.review_round,
            task.candidate_generation,
        ) != (
            draft.spec_version,
            draft.review_round,
            draft.candidate_generation,
        ) {
            return Err(StoreError::Invalid(
                "Reserve a fresh member turn for the current candidate".into(),
            ));
        }
        claim_operation(
            conn,
            &format!("final-turn.{}", op.job_id),
            "final.turn",
            &task.task_id,
            &turn_hash(&task, &op.role, &op.session_id),
        )?;
    }
    Ok(())
}

struct MemberJob {
    session: String,
    incarnation: String,
    parent: String,
    job: String,
}

fn member_job(conn: &Connection, task: &TaskRecord, role: MemberRole) -> AnyResult<MemberJob> {
    let session = task
        .member(role)
        .session_id
        .as_deref()
        .context("Bind the missing task member")?;
    conn.query_row("SELECT c.id,c.incarnation,p.incarnation,json_extract(o.record,'$.job_id')
        FROM deepseek_code_sa_member_sessions m JOIN deepseek_code_conversations c ON (c.id,c.incarnation)=(m.session_id,m.incarnation)
        JOIN deepseek_code_sa_member_sessions r ON r.task_id=m.task_id AND r.role='router'
        JOIN deepseek_code_conversations p ON (p.id,p.incarnation)=(r.session_id,r.incarnation)
        JOIN deepseek_code_child_owners o ON (o.child_incarnation,o.parent_incarnation)=(c.incarnation,p.incarnation)
        WHERE m.task_id=?1 AND m.role=?2 AND c.id=?3 AND p.id=?4 AND c.archived=0 AND p.archived=0",
        params![task.task_id,role.as_str(),session,task.router_session_id],|r| Ok(MemberJob {session:r.get(0)?,incarnation:r.get(1)?,parent:r.get(2)?,job:r.get(3)?}))
        .with_context(|| format!("Restore the bound {} session and its Router-owned job", role.as_str()))
}

fn signing_hash(task: &TaskRecord, report: &Report, role: &str, member: &MemberJob) -> String {
    hash_json(&json!([
        turn_hash(task, role, &member.session),
        member.incarnation,
        member.parent,
        member.job,
        report.report_id,
        report.kind,
        report.spec_version,
        report.round,
        report.body
    ]))
}

pub(super) fn sign(
    conn: &Connection,
    task: &TaskRecord,
    report: &Report,
    role: &str,
    session: &str,
    job: &str,
) -> Result<(), StoreError> {
    if role == "reviewer"
        && (!matches!(report.kind, ReportKind::Review | ReportKind::Harness)
            || !matches!(task.phase, Phase::FinalReview | Phase::Finalizing))
    {
        return Err(StoreError::Invalid(
            "Submit the final Reviewer reports during final delivery review".into(),
        ));
    }
    let member = member_job(
        conn,
        task,
        if role == "tester" {
            MemberRole::Tester
        } else {
            MemberRole::Reviewer
        },
    )?;
    if member.session != session
        || member.job != job
        || !matches_claim(
            conn,
            &format!("final-turn.{job}"),
            "final.turn",
            task,
            &turn_hash(task, role, session),
        )?
    {
        return Err(StoreError::Invalid(format!(
            "Resume the reserved final {role} job for this candidate"
        )));
    }
    claim_operation(
        conn,
        &format!("final-report.{}", report.report_id),
        "final.report",
        &task.task_id,
        &signing_hash(task, report, role, &member),
    )
}

fn observe(root: &Path, task: &TaskRecord, role: MemberRole, member: &MemberJob) -> AnyResult<()> {
    let JobSnapshot::Present(job) = background_sessions::inspect(root, &member.job)? else {
        anyhow::bail!("Recover the missing or unreadable {} job", role.as_str());
    };
    let owners =
        JobOwners::load(root, &job)?.context("Restore the job's recorded owner incarnations")?;
    ensure!(
        owners.parent == member.parent
            && owners.execution == member.incarnation
            && job.id == member.job
            && job.session_id == member.session
            && job.parent_session_id == task.router_session_id,
        "Recover the original Router-owned {} job",
        role.as_str()
    );
    ensure!(
        job.launched
            && job.finished_ms.is_some()
            && matches!(job.status.as_str(), "completed" | "failed" | "cancelled"),
        "Wait for the {} job to finish",
        role.as_str()
    );
    if role != MemberRole::Coder {
        ensure!(
            job.status == "completed" && job.exit_code == Some(0),
            "Repeat the failed final {} job",
            role.as_str()
        );
    }
    Ok(())
}

fn collect_signatures(
    conn: &Connection,
    root: &Path,
    task: &TaskRecord,
    reports: &[Report],
    evidence: &mut GateEvidence,
    roles: &[MemberRole],
) -> AnyResult<()> {
    for &role in roles {
        let member = match member_job(conn, task, role).and_then(|m| {
            observe(root, task, role, &m)?;
            Ok(m)
        }) {
            Ok(m) => m,
            Err(error) => {
                evidence
                    .final_evidence_errors
                    .push(Unmet::FinalJobUnverified {
                        role: role.as_str().into(),
                        reason: format!("{error:#}"),
                    });
                continue;
            }
        };
        let kinds: &[ReportKind] = match role {
            MemberRole::Tester => &[ReportKind::Test],
            MemberRole::Reviewer => &[ReportKind::Review, ReportKind::Harness],
            _ => &[],
        };
        for kind in kinds {
            // Insertion order supplies the current decision even on a host whose clock moved back.
            let id: Option<String> = conn
                .query_row(
                    "SELECT r.report_id FROM deepseek_code_sa_reports r JOIN deepseek_code_sa_operations o
                    ON o.operation_id='final-report.' || r.report_id AND o.kind='final.report' AND o.task_id=r.task_id
                    WHERE r.task_id=?1 AND r.kind=?2 ORDER BY r.rowid DESC LIMIT 1",
                    params![task.task_id, kind.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(report) = reports
                .iter()
                .find(|r| !r.invalidated && Some(&r.report_id) == id.as_ref())
            else {
                continue;
            };
            if !matches_claim(
                conn,
                &format!("final-report.{}", report.report_id),
                "final.report",
                task,
                &signing_hash(task, report, role.as_str(), &member),
            )? {
                evidence
                    .final_evidence_errors
                    .push(Unmet::FinalProducerUnverified { kind: *kind });
                continue;
            }
            if *kind == ReportKind::Test {
                let body: crate::super_agent::TestReport =
                    serde_json::from_value(report.body.clone())?;
                ensure!(
                    body.stage == crate::super_agent::model::TestStage::FinalDelivery,
                    "Run the final delivery test plan"
                );
                if let Err(error) = crate::super_agent::tester::verify_report(
                    conn,
                    root,
                    task,
                    &body,
                    Some(&member.job),
                ) {
                    evidence
                        .final_evidence_errors
                        .push(Unmet::InvalidTestEvidence {
                            reason: format!("{error:#}"),
                        });
                    continue;
                }
                for (kind, field) in [
                    (ReportKind::TestPlan, "test_plan_report_id"),
                    (ReportKind::TestPatch, "test_patch_report_id"),
                ] {
                    ensure!(
                        reports.iter().any(|r| r.kind == kind
                            && !r.invalidated
                            && r.spec_version == task.spec_version
                            && r.round == task.review_round
                            && Some(r.report_id.as_str()) == report.body[field].as_str()
                            && (kind != ReportKind::TestPatch
                                || r.body["plan_id"] == report.body["test_plan_report_id"])),
                        "Restore the {kind} selected for the final Tester run"
                    );
                }
            }
            evidence
                .final_reports
                .insert(kind.as_str().into(), report.report_id.clone());
        }
    }
    Ok(())
}

pub(in crate::super_agent) fn delivery_signoffs(
    conn: &Connection,
    root: &Path,
    task: &TaskRecord,
    decision: &str,
) -> AnyResult<Option<delivery::TesterSignoffs>> {
    if task.tester.session_id.is_none() {
        return Ok(None);
    }
    let reports = load_reports_conn(conn, &task.task_id)?;
    let mut evidence = GateEvidence::default();
    collect_signatures(
        conn,
        root,
        task,
        &reports,
        &mut evidence,
        &[MemberRole::Reviewer, MemberRole::Tester],
    )?;
    ensure!(
        evidence.final_evidence_errors.is_empty(),
        "Restore current signed delivery reports: {:?}",
        evidence.final_evidence_errors
    );
    let signed = |kind: &str| {
        evidence
            .final_reports
            .get(kind)
            .with_context(|| format!("Obtain the current final {kind} report"))
    };
    let review = signed("REVIEW")?;
    let harness = signed("HARNESS")?;
    let test = signed("TEST")?;
    let events = load_events_conn(conn, &task.task_id)?;
    ensure!(
        events
            .iter()
            .rev()
            .find(|e| e.processed && e.event_type == EventType::ReviewCompleted)
            .is_some_and(|e| e.event_id == decision
                && e.payload["verdict"] == "APPROVED"
                && e.payload["stage"] == "FINAL_DELIVERY"
                && e.payload["review_report_id"].as_str() == Some(review)
                && e.payload["harness_report_id"].as_str() == Some(harness)),
        "Obtain final Reviewer approval and Harness for this candidate before delivery"
    );
    let body: super::super::TestReport = serde_json::from_value(
        reports
            .iter()
            .find(|r| &r.report_id == test)
            .context("Missing Tester report")?
            .body
            .clone(),
    )?;
    body.validate(task)?;
    ensure!(
        body.verdict == super::super::model::TestVerdict::Pass,
        "Repair the failing Tester checks before delivery"
    );
    Ok(Some(delivery::TesterSignoffs {
        generation: task.candidate_generation,
        review: review.clone(),
        harness: harness.clone(),
        test: test.clone(),
        receipts: body
            .acceptance_results
            .into_iter()
            .flat_map(|r| r.tests)
            .map(|t| {
                let (_, _, hash) = operation_row(conn, &format!("tester.run.{}", t.evidence_ref))?
                    .context("Missing verified receipt digest")?;
                Ok((t.evidence_ref, hash))
            })
            .collect::<AnyResult<_>>()?,
    }))
}

pub(in crate::super_agent) fn check_plan(
    conn: &Connection,
    root: &Path,
    plan: &DeliveryPlan,
) -> AnyResult<()> {
    if !has_tester(conn, &plan.task_id)? && plan.tester_signoffs.is_none() {
        return Ok(());
    }
    let task = load_record_conn(conn, &plan.task_id)?.context("Missing delivery task")?;
    if let Some(reason) = crate::super_agent::delivery::verify_plan_binding_events(
        &task,
        plan,
        &load_events_conn(conn, &plan.task_id)?,
    ) {
        anyhow::bail!("{reason}");
    }
    ensure!(
        plan.repositories
            .iter()
            .all(|p| p.review_stage == ReviewStage::FinalDelivery
                && p.new_oid == p.integrated_commit
                && p.old_oid == p.baseline_commit
                && task
                    .repositories
                    .iter()
                    .any(|r| r.repository_id == p.repository_id
                        && r.repo_root == p.repo_root
                        && r.git_common_dir == p.git_common_dir
                        && r.target_branch == p.target_branch
                        && p.target_ref == format!("refs/heads/{}", r.target_branch))),
        "Use the exact repository roots and target refs in the signed delivery"
    );
    ensure!(
        delivery_signoffs(conn, root, &task, &plan.review_event_id)? == plan.tester_signoffs,
        "Prepare a new delivery plan with the current Reviewer and Tester signoffs"
    );
    Ok(())
}

pub(super) fn collect(
    conn: &Connection,
    root: &Path,
    task: &TaskRecord,
    reports: &[Report],
    evidence: &mut GateEvidence,
    request: Option<&Event>,
) -> AnyResult<()> {
    // A reserved successor may not have published its session ownership yet.
    let mut jobs = conn.prepare("SELECT operation_id,payload_hash FROM deepseek_code_sa_operations WHERE task_id=?1 AND kind='member.job'")?;
    for row in jobs.query_map([&task.task_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (op, session) = row?;
        let id = op
            .strip_prefix("member-job.")
            .context("Recover the reserved member job identity")?;
        crate::super_agent::cleanup::require_stopped(
            root,
            id,
            &session,
            Some(&task.router_session_id),
        )
        .with_context(|| {
            format!("Wait for reserved member job {id} to finish or recover its missing state")
        })?;
    }
    if let Some(event) = request {
        check_request(conn, task, event)?;
        ensure!(
            event.payload.is_object(),
            "Request completion with a JSON object"
        );
        ensure!(
            event
                .session_id
                .as_ref()
                .is_none_or(|id| id == &task.router_session_id),
            "Request completion from this task's Router"
        );
        let plan = evidence.delivery.as_ref().map(|d| d.operation_id.as_str());
        ensure!(
            event.payload.get("plan_operation_id").is_none()
                || event.payload["plan_operation_id"].as_str() == plan,
            "Request completion for the verified delivery plan"
        );
    }
    collect_signatures(
        conn,
        root,
        task,
        reports,
        evidence,
        &[MemberRole::Coder, MemberRole::Reviewer, MemberRole::Tester],
    )?;
    let events = load_events_conn(conn, &task.task_id)?;
    let latest = |kind| {
        events.iter().rev().find(|e| {
            e.event_type == kind
                && e.processed
                && e.spec_version == task.spec_version
                && e.review_round == task.review_round
                && e.payload["stage"] == ReviewStage::FinalDelivery.as_str()
        })
    };
    let review = evidence.final_reports.get("REVIEW").map(String::as_str);
    let harness = evidence.final_reports.get("HARNESS").map(String::as_str);
    ensure!(
        review.is_some()
            && harness.is_some()
            && latest(EventType::ReviewCompleted)
                .is_some_and(|e| e.payload["verdict"] == "APPROVED"
                    && e.payload["review_report_id"].as_str() == review
                    && e.payload["harness_report_id"].as_str() == harness)
            && latest(EventType::HarnessAnalysisCompleted)
                .is_some_and(|e| e.payload["report_id"].as_str() == harness
                    && e.payload["review_report_id"].as_str() == review),
        "Record the final Reviewer decision and Harness analysis for the current report IDs"
    );
    if let Some(plan) = &evidence.delivery {
        let plan = load_delivery_plan_conn(conn, &task.task_id, &plan.operation_id)?
            .context("Missing delivery plan")?;
        ensure!(
            matches_claim(
                conn,
                &format!("candidate-plan.{}", plan.operation_id),
                "candidate.plan",
                task,
                &task.candidate_generation.to_string()
            )?,
            "Prepare a delivery plan for the current candidate generation"
        );
        if plan
            .repositories
            .iter()
            .any(|p| p.review_stage == ReviewStage::FinalDelivery)
        {
            ensure!(
                latest(EventType::ReviewCompleted)
                    .is_some_and(|e| e.event_id == plan.review_event_id),
                "Prepare the delivery plan using the current final Reviewer decision"
            );
        }
        check_plan(conn, root, &plan)?;
        let observed = if task.status == Status::Completed {
            delivery::verify_delivery_for_cleanup(task, &plan)?
        } else {
            delivery::verify_delivery(task, &plan)?
        };
        ensure!(
            observed.complete,
            "Verify every delivered target: {}",
            observed.failures.join(", ")
        );
    }
    if task.status == Status::Completed {
        let event = events
            .iter()
            .find(|e| e.processed && e.event_type == EventType::TaskCompleted)
            .context("Restore the processed completion event")?;
        ensure!(
            event.payload["plan_operation_id"].as_str()
                == evidence.delivery.as_ref().map(|d| d.operation_id.as_str()),
            "Restore the sealed delivery plan identity"
        );
        ensure!(
            matches_claim(
                conn,
                &format!("completion.seal.{}", task.task_id),
                "completion.seal",
                task,
                &seal_hash(conn, task, evidence, event)?
            )?,
            "Restore the original sealed completion evidence before cleanup"
        );
    }
    Ok(())
}

fn seal_hash(
    conn: &Connection,
    task: &TaskRecord,
    evidence: &GateEvidence,
    event: &Event,
) -> rusqlite::Result<String> {
    let mut query = conn.prepare("SELECT session_id,incarnation,content_revision FROM deepseek_code_sa_completion_evidence WHERE event_id=?1 ORDER BY session_id")?;
    let captured = query
        .query_map([&event.event_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(hash_json(&json!([
        event.event_id,
        captured,
        task.candidate_generation,
        evidence.final_reports,
        evidence.delivery.as_ref().map(|d| &d.operation_id)
    ])))
}
pub(super) fn seal(
    conn: &Connection,
    task: &TaskRecord,
    evidence: &GateEvidence,
    event: &Event,
) -> Result<(), StoreError> {
    let plan = evidence.delivery.as_ref().map(|d| d.operation_id.as_str());
    if let Some(plan) = plan {
        conn.execute("UPDATE deepseek_code_sa_events SET payload_json=json_set(payload_json,'$.plan_operation_id',?2) WHERE event_id=?1",
            params![event.event_id,plan])?;
    }
    claim_operation(
        conn,
        &format!("completion.seal.{}", task.task_id),
        "completion.seal",
        &task.task_id,
        &seal_hash(conn, task, evidence, event)?,
    )
}
pub(super) fn stamp_request(
    conn: &Connection,
    task: &TaskRecord,
    event: &Event,
) -> Result<(), StoreError> {
    claim_operation(
        conn,
        &format!("completion.request.{}", event.event_id),
        "completion.request",
        &task.task_id,
        &task.candidate_generation.to_string(),
    )
}
fn check_request(conn: &Connection, task: &TaskRecord, event: &Event) -> Result<(), StoreError> {
    if !matches_claim(
        conn,
        &format!("completion.request.{}", event.event_id),
        "completion.request",
        task,
        &task.candidate_generation.to_string(),
    )? {
        return Err(StoreError::Invalid(
            "Request completion again for the current candidate".into(),
        ));
    }
    Ok(())
}
