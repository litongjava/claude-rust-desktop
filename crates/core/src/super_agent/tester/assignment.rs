//! A Tester turn is a host reservation, never a role supplied by a tool caller.
use super::*;
use crate::db::session_store::TaskState;
use crate::services::background_sessions;
use crate::super_agent::{
    crp::ToolRuntime,
    launcher::LaunchOperation,
    model::{TestStage, TestedVersion},
    MemberRole, Phase, Status, TaskStore,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TesterTurn {
    Author,
    RunSubmission { plan_id: String, patch_id: String },
    RunFinal { plan_id: String, patch_id: String },
}
impl TesterTurn {
    pub(super) fn stage(&self) -> TestStage {
        match self {
            Self::RunFinal { .. } => TestStage::FinalDelivery,
            _ => TestStage::Submission,
        }
    }
    pub(super) fn patch(&self) -> Option<&str> {
        match self {
            Self::Author => None,
            Self::RunSubmission { patch_id, .. } | Self::RunFinal { patch_id, .. } => {
                Some(patch_id)
            }
        }
    }
    pub(super) fn plan(&self) -> Option<&str> {
        match self {
            Self::Author => None,
            Self::RunSubmission { plan_id, .. } | Self::RunFinal { plan_id, .. } => Some(plan_id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Scope {
    pub task: String,
    spec: String,
    version: u32,
    round: u32,
    pub(crate) phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<u64>,
    pub pins: Vec<TestedVersion>,
    pub turn: TesterTurn,
}
impl Scope {
    pub(crate) fn new(task: &TaskRecord, turn: TesterTurn) -> Result<Self> {
        ensure!(
            matches!(
                task.status,
                Status::Running | Status::Queued | Status::Recovering
            ),
            "Resume the task before starting Tester work"
        );
        ensure!(
            !task.spec.acceptance_criteria.is_empty(),
            "Ask the Router to define acceptance criteria before testing"
        );
        ensure!(match turn {
            TesterTurn::Author | TesterTurn::RunSubmission { .. } => matches!(task.phase, Phase::Implementing | Phase::Reviewing),
            TesterTurn::RunFinal { .. } => matches!(task.phase, Phase::Integrating | Phase::FinalReview),
        }, "Start submission testing on a submitted implementation, or final testing on integrated inputs");
        Ok(Self {
            task: task.task_id.clone(),
            spec: digest(&serde_json::to_vec(&task.spec)?),
            version: task.spec_version,
            round: task.review_round,
            phase: task.phase,
            generation: matches!(turn, TesterTurn::RunFinal { .. })
                .then_some(task.candidate_generation),
            pins: runner::versions(task, turn.stage())?,
            turn,
        })
    }
    pub(crate) fn purpose(&self) -> Result<String> {
        Ok(format!("tester-{}", digest(&serde_json::to_vec(self)?)))
    }
    pub(crate) fn check(&self, task: &TaskRecord) -> Result<()> {
        ensure!(Self::new(task,self.turn.clone())? == *self, "Tester assignment is stale. Ask the Router to resume testing against the current candidate");
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Assignment {
    pub scope: Scope,
    pub session: String,
    pub incarnation: String,
    pub job: uuid::Uuid,
}
/// A recovered process can finish the exact turn its predecessor reserved.
pub(crate) fn origin_job(c: &rusqlite::Connection, task: &str, job: &str) -> Result<String> {
    match crate::super_agent::store::operation_row(c, &format!("tester.recovered.{job}"))? {
        Some((kind, owner, origin)) => {
            ensure!(
                kind == "tester.recovered" && owner == task,
                "Tester recovery belongs to another task"
            );
            Ok(origin)
        }
        None => Ok(job.into()),
    }
}

impl Assignment {
    pub(super) fn origin(&self, store: &TaskStore) -> Result<uuid::Uuid> {
        use crate::super_agent::store::TaskDatabase;
        store
            .db()
            .task_read(|c| Ok(origin_job(c, &self.scope.task, &self.job.to_string())?.parse()?))
    }
}
pub(crate) fn bind_job(store: &TaskStore, task: &TaskRecord, op: &LaunchOperation) -> Result<()> {
    let scope: Scope = store
        .db()
        .task_state(&op.purpose)?
        .context("Missing reserved Tester stage")?;
    scope.check(task)?;
    // Preparation has created the owned child. launch_prepared_child binds
    // its typed member slot immediately before dispatching the process.
    let session = store.db().open_session(&op.session_id)?;
    let binding = Assignment {
        scope,
        session: op.session_id.clone(),
        incarnation: session.incarnation().into(),
        job: op.job_id.parse()?,
    };
    if let Some(old) = store
        .db()
        .task_state::<Assignment>(&format!("tester.predecessor.{}", op.purpose))?
    {
        ensure!(
            old.scope == binding.scope
                && old.session == binding.session
                && old.incarnation == binding.incarnation,
            "Recover the original Tester session and assignment"
        );
        let origin = old.origin(store)?.to_string();
        store.run_tx("bind recovered Tester job", |tx| {
            crate::super_agent::store::claim_operation(
                tx,
                &format!("tester.recovered.{}", op.job_id),
                "tester.recovered",
                &task.task_id,
                &origin,
            )
        })?;
    }
    let actual = store
        .db()
        .reserve_task_state(&format!("tester.turn.{}", op.job_id), binding.clone())?;
    ensure!(
        actual == binding,
        "Reserved Tester incarnation or stage changed"
    );
    Ok(())
}
pub(crate) fn check_reservation(
    store: &TaskStore,
    task: &TaskRecord,
    op: &LaunchOperation,
) -> Result<()> {
    let binding: Assignment = store
        .db()
        .task_state(&format!("tester.turn.{}", op.job_id))?
        .context("Missing reserved Tester assignment")?;
    binding.scope.check(task)?;
    ensure!(
        store.db().task_state::<Scope>(&op.purpose)?.as_ref() == Some(&binding.scope)
            && binding.scope.task == op.task_id
            && binding.session == op.session_id
            && binding.job.to_string() == op.job_id,
        "Tester job differs from its reserved stage"
    );
    store
        .db()
        .open_recorded(&binding.session, &binding.incarnation)?;
    Ok(())
}

tokio::task_local! {
    /// A ToolScript call can share the owning executor and its process environment.
    pub(crate) static NESTED_CALL: ();
}

pub(crate) fn tester_tool(name: &str, input: &serde_json::Value) -> bool {
    name == "CrpRunTest"
        || (name == "CrpSubmit"
            && matches!(
                input["kind"].as_str(),
                Some("test_plan" | "test_patch" | "test")
            ))
}

pub(crate) fn authorize_tool(
    runtime: &ToolRuntime,
    name: &str,
    input: &serde_json::Value,
) -> Result<()> {
    let (_, b) = authority(runtime)?;
    ensure!(
        match (&b.scope.turn, name, input["kind"].as_str()) {
            (TesterTurn::Author, "CrpSubmit", Some("test_plan" | "test_patch")) => true,
            (TesterTurn::RunSubmission { .. } | TesterTurn::RunFinal { .. }, "CrpRunTest", _) =>
                true,
            (
                TesterTurn::RunSubmission { .. } | TesterTurn::RunFinal { .. },
                "CrpSubmit",
                Some("test"),
            ) => true,
            _ => false,
        },
        "Use test_plan or test_patch during authoring, and CrpRunTest or test during verification"
    );
    Ok(())
}
pub(crate) fn authority(runtime: &ToolRuntime) -> Result<(TaskRecord, Assignment)> {
    ensure!(
        NESTED_CALL.try_with(|_| ()).is_err(),
        "Call this tool directly from the assigned Tester turn"
    );
    let dir = background_sessions::worker_directory(&runtime.data_dir, &runtime.session_id)?
        .context("Use the bound Tester's running job for this tool")?;
    let job = background_sessions::read_job(&dir)?;
    authorize_job(runtime, &job)
}
pub(super) fn authorize_job(
    runtime: &ToolRuntime,
    job: &background_sessions::Job,
) -> Result<(TaskRecord, Assignment)> {
    let binding: Assignment = runtime
        .db
        .task_state(&format!("tester.turn.{}", job.id))?
        .context("This job has no reserved Tester stage")?;
    ensure!(
        job.session_id == runtime.session_id
            && binding.session == runtime.session_id
            && binding.job.to_string() == job.id
            && job.finished_ms.is_none()
            && matches!(job.status.as_str(), "starting" | "running"),
        "Use the current running Tester job"
    );
    use crate::db::session_store::WorkerDirectory;
    let owner = runtime
        .db
        .child_owner(&runtime.session_id)?
        .context("Missing Tester child ownership")?;
    ensure!(
        owner.job_id.as_deref() == Some(&job.id)
            && owner.parent_session_id == job.parent_session_id,
        "Use the current Tester job for this session"
    );
    let store = runtime.store();
    let task = store
        .get_task(&binding.scope.task)?
        .context("Tester task disappeared")?;
    binding.scope.check(&task)?;
    let member = promotion::member(&store, &task, MemberRole::Tester)?;
    let router = runtime.db.open_session(&task.router_session_id)?;
    let execution = background_sessions::owned_execution(&runtime.data_dir, &router, job)?;
    ensure!(
        member.id() == binding.session
            && member.incarnation() == binding.incarnation
            && execution.id() == member.id()
            && execution.incarnation() == member.incarnation(),
        "Tester ownership changed. Resume the current bound session"
    );
    Ok((task, binding))
}
