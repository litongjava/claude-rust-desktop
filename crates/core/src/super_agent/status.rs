//! Read-only Router view shared by CRP tools and terminal inspection.
use super::{
    model::{
        AgentStatus, EventType, Phase, Report, ReportKind, TestReport, TestStage, TestedVersion,
    },
    role,
    tester::assignment::Assignment,
    tester::TesterTurn,
    Status, SuperAgentConfig, TaskRecord, TaskStore,
};
use crate::db::session_store::{SessionDb, TaskState, WorkerDirectory};
use crate::services::{background_sessions as jobs, ServiceContext};
use anyhow::Result;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TesterStatus {
    pub session_id: Option<String>,
    pub agent_status: AgentStatus,
    pub stage: &'static str,
    pub state: &'static str,
    pub wait_reason: Option<String>,
    pub pinned_versions: Vec<TestedVersion>,
    pub report_id: Option<String>,
    pub report: Option<TestReport>,
    pub report_current: bool,
}

pub(crate) fn project(
    store: &TaskStore,
    task: &TaskRecord,
    config: &SuperAgentConfig,
    reports: &[Report],
) -> Result<TesterStatus> {
    let final_stage = matches!(
        task.phase,
        Phase::FinalReview | Phase::DeliveryPending | Phase::Finalizing
    );
    let stage = if final_stage {
        TestStage::FinalDelivery
    } else {
        TestStage::Submission
    };
    let latest = reports.iter().rev().find(|r| r.kind == ReportKind::Test);
    let report: Option<TestReport> = latest
        .map(|r| serde_json::from_value(r.body.clone()))
        .transpose()?;
    let current = latest.is_some_and(|r| {
        !r.invalidated && r.round == task.review_round && r.spec_version == task.spec_version
    }) && report
        .as_ref()
        .is_some_and(|r| r.stage == stage && r.validate(task).is_ok());
    let session = task.tester.session_id.as_deref();
    let mut active = None;
    let mut member_wait = None;
    for (role, member) in [
        (super::MemberRole::Tester, &task.tester),
        (super::MemberRole::Coder, &task.coder),
        (super::MemberRole::Reviewer, &task.reviewer),
    ] {
        let Some(session) = member.session_id.as_deref() else {
            continue;
        };
        if task.status.is_terminal() {
            break;
        }
        let Some(id) = store
            .db()
            .child_owner(session)?
            .and_then(|owner| owner.job_id)
        else {
            continue;
        };
        let jobs::JobSnapshot::Present(job) = jobs::inspect(store.data_dir(), &id)? else {
            continue;
        };
        if job.session_id != session
            || job.parent_session_id != task.router_session_id
            || job.finished_ms.is_some()
        {
            continue;
        }
        if role == super::MemberRole::Tester {
            active = store
                .db()
                .task_state::<Assignment>(&format!("tester.turn.{id}"))?
                .filter(|a| {
                    a.scope.task == task.task_id && a.session == session && a.job.to_string() == id
                });
        }
        if member_wait.is_none() {
            member_wait = super::watcher::waiting_reason(store, task, member, &job)?
                .map(|reason| format!("{}: {reason}", role.as_str()));
        }
    }
    let disabled = !config.agents.tester.enabled;
    let wait_reason = match task.status {
        Status::Blocked | Status::Paused | Status::Recovering => store
            .events(&task.task_id)?
            .iter()
            .rev()
            .filter(|e| {
                e.processed
                    && e.spec_version == task.spec_version
                    && matches!(
                        e.event_type,
                        EventType::TaskBlocked
                            | EventType::TaskPaused
                            | EventType::SessionInterrupted
                            | EventType::ReviewCompleted
                    )
            })
            .find_map(|e| e.payload["reason"].as_str().map(String::from))
            .or_else(|| Some(format!("Task is {}", task.status))),
        Status::WaitingUser => {
            let pending = store
                .approvals(&task.task_id)?
                .into_iter()
                .find(|a| a.status == super::model::ApprovalStatus::Pending);
            Some(pending.map_or_else(
                || "Answer the outstanding approval request in the Router session".into(),
                |a| {
                    format!(
                        "Answer {} approval {} in the Router session",
                        a.request_type, a.approval_id
                    )
                },
            ))
        }
        _ if task.phase == Phase::DeliveryPending && !config.delivery.enabled => {
            Some("Delivery is disabled (superAgent.delivery.enabled)".into())
        }
        _ if disabled
            && session.is_some()
            && !task.status.is_terminal()
            && !current
            && active.is_none() =>
        {
            Some("Enable superAgent.agents.tester.enabled to continue verification".into())
        }
        _ => member_wait,
    };
    let active_stage = active.as_ref().map(|a| match a.scope.turn {
        TesterTurn::Author => "AUTHOR",
        TesterTurn::RunSubmission { .. } => "SUBMISSION",
        TesterTurn::RunFinal { .. } => "FINAL_DELIVERY",
    });
    let state = if task.status == Status::Recovering
        && task.tester.agent_status == AgentStatus::Interrupted
    {
        "RECOVERING"
    } else if current {
        report.as_ref().unwrap().verdict.as_str()
    } else if active.is_some() {
        "ACTIVE"
    } else if disabled {
        "DISABLED"
    } else if report.is_some() {
        "STALE"
    } else if session.is_none() && task.status.is_terminal() {
        "NOT_ASSIGNED"
    } else {
        "PENDING"
    };
    let authoring = !reports.iter().any(|r| {
        r.kind == ReportKind::TestPatch
            && !r.invalidated
            && r.spec_version == task.spec_version
            && r.round == task.review_round
    });
    Ok(TesterStatus {
        session_id: session.map(String::from),
        agent_status: task.tester.agent_status,
        stage: active_stage.unwrap_or(if final_stage {
            "FINAL_DELIVERY"
        } else if authoring {
            "AUTHOR"
        } else {
            "SUBMISSION"
        }),
        state,
        wait_reason,
        // A task may be waiting for its first candidate. Active turns already have immutable pins.
        pinned_versions: active.map_or_else(
            || super::tester::versions(task, stage).unwrap_or_default(),
            |a| a.scope.pins,
        ),
        report_id: latest.map(|r| r.report_id.clone()),
        report,
        report_current: current,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStatus {
    pub task_id: String,
    pub title: String,
    pub phase: Phase,
    pub status: Status,
    pub spec: u32,
    pub round: u32,
    pub coder: AgentStatus,
    pub reviewer: AgentStatus,
    pub tester: TesterStatus,
}

pub fn for_router(context: &ServiceContext, router: &SessionDb) -> Result<Vec<TaskStatus>> {
    let _selected = router.hold_incarnation()?;
    if !role::load(router, router.id())?.is_router() {
        return Ok(Vec::new());
    }
    let store = TaskStore::from_context(context).for_router(router);
    let config = SuperAgentConfig::load(context)?;
    store
        .list_tasks(router.id(), None)?
        .into_iter()
        .map(|task| {
            let reports = store.reports(&task.task_id)?;
            let tester = project(&store, &task, &config, &reports)?;
            Ok(TaskStatus {
                task_id: task.task_id,
                title: task.title,
                phase: task.phase,
                status: task.status,
                spec: task.spec_version,
                round: task.review_round,
                coder: task.coder.agent_status,
                reviewer: task.reviewer.agent_status,
                tester,
            })
        })
        .collect()
}
