//! Tester stages run at the existing implementation and final review boundaries.
use super::*;
use crate::db::session_store::WorkerDirectory;
use crate::services::background_sessions::{self, Job, JobSnapshot};
use crate::super_agent::store::TaskDatabase;
use crate::super_agent::{
    model::{TestReport, TestStage, TestVerdict},
    tester::{assignment::Assignment, promote_test_range, TestPatch, TesterTurn},
    MemberRole,
};

impl Orchestrator {
    pub(super) fn member_job(&self, task: &TaskRecord, role: MemberRole) -> Result<Option<Job>> {
        let Some(session) = task.member(role).session_id.as_deref() else {
            return Ok(None);
        };
        let Some(id) = self.context.db.child_owner(session)?.and_then(|o| o.job_id) else {
            return Ok(None);
        };
        let JobSnapshot::Present(job) =
            background_sessions::inspect(&self.context.paths.data_dir, &id)?
        else {
            anyhow::bail!(
                "Restore the missing {} job {id} before continuing",
                role.as_str()
            )
        };
        ensure!(
            job.id == id
                && job.session_id == session
                && job.parent_session_id == task.router_session_id,
            "Restore the original {} job for this task",
            role.as_str()
        );
        Ok(Some(job))
    }

    pub(in crate::super_agent) async fn adopt_tester_reservation(
        &self,
        task: &TaskRecord,
    ) -> Result<bool> {
        use crate::super_agent::launcher::LaunchKind;
        if !self.config.agents.tester.enabled
            || task.status != Status::Running
            || !matches!(task.phase, Phase::Reviewing | Phase::FinalReview)
        {
            return Ok(false);
        }
        let launcher = self.launcher();
        for kind in [LaunchKind::Initial, LaunchKind::Resume] {
            if let Some(op) = launcher
                .find_operation(&task.task_id, MemberRole::Tester, kind)?
                .filter(|op| {
                    op.handle.is_none()
                        && op.spec_version == task.spec_version
                        && op.review_round == task.review_round
                        && op.purpose.starts_with("tester-")
                })
            {
                let scope: crate::super_agent::tester::assignment::Scope = self
                    .context
                    .db
                    .task_state(&op.purpose)?
                    .context("Restore the reserved Tester stage")?;
                scope.check(task)?;
                ensure!(
                    scope.purpose()? == op.purpose,
                    "Restore the original Tester reservation"
                );
                crate::foreground::check()?;
                match kind {
                    LaunchKind::Initial => launcher.launch_tester(task).await?,
                    LaunchKind::Resume => launcher.resume_tester(task, scope.turn).await?,
                };
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) async fn test_before_review(
        &self,
        store: &TaskStore,
        task: &TaskRecord,
        tick: &mut TickReport,
    ) -> Result<bool> {
        let final_stage = task.phase == Phase::FinalReview;
        let stage = if final_stage {
            TestStage::FinalDelivery
        } else {
            TestStage::Submission
        };
        if !self.config.agents.tester.enabled && task.tester.session_id.is_none() {
            return Ok(true);
        }
        if task.status != Status::Running {
            return Ok(false);
        }
        if self
            .member_job(task, MemberRole::Coder)?
            .is_some_and(|j| j.finished_ms.is_none())
        {
            return Ok(false);
        }
        if self.adopt_tester_reservation(task).await? {
            return Ok(false);
        }
        let job = self.member_job(task, MemberRole::Tester)?;
        if job.as_ref().is_some_and(|j| j.finished_ms.is_none()) {
            return Ok(false);
        }
        let reports = store.reports(&task.task_id)?;
        let events = store.events(&task.task_id)?;
        let submitted = |kind, stage: Option<TestStage>| {
            reports.iter().rev().find(|r| {
                r.kind == kind
                    && !r.invalidated
                    && r.spec_version == task.spec_version
                    && r.round == task.review_round
                    && stage.is_none_or(|s| r.body["stage"] == serde_json::json!(s))
                    && events.iter().any(|e| {
                        e.causation_id.as_ref() == Some(&r.report_id)
                            && e.session_id.as_ref() == task.tester.session_id.as_ref()
                            && e.run_id.as_deref() == r.body["assignment"]["job"].as_str()
                    })
            })
        };
        if let Some(result) = submitted(ReportKind::Test, Some(stage)) {
            let job = job
                .as_ref()
                .context("Restore the Tester job that submitted the result")?;
            let assignment: Assignment = serde_json::from_value(result.body["assignment"].clone())?;
            assignment.scope.check(task)?;
            ensure!(
                job.id == assignment.job.to_string()
                    && job.status == "completed"
                    && job.exit_code == Some(0),
                "Resume the Tester and submit a result from a successfully finished job"
            );
            let body: TestReport = serde_json::from_value(result.body.clone())?;
            body.validate(task)?;
            store.db().task_read(|conn| {
                crate::super_agent::tester::verify_report(
                    conn,
                    store.data_dir(),
                    task,
                    &body,
                    Some(&job.id),
                )
            })?;
            if body.verdict == TestVerdict::Pass {
                return Ok(true);
            }
            let capped = task.review_round >= self.policy().max_rounds;
            let reason = if capped {
                "Repair limit reached. Inspect the failing checks and revise the task specification before continuing"
            } else {
                "Repair the failed acceptance checks and submit a new implementation"
            };
            store.apply_event(&task.task_id, NewEvent {
                event_type: EventType::ReviewCompleted, session_id: None, run_id: None,
                operation_id: format!("tester-repair-{}", result.report_id), causation_id: Some(result.report_id.clone()),
                payload: serde_json::json!({"verdict":"CHANGES_REQUESTED","stage":if final_stage {"FINAL_DELIVERY"} else {"IMPLEMENTATION"},
                    "test_report_id":result.report_id,"reason":reason,"coder_session":task.coder.session_id,"defects":body.defects}),
            }, &self.policy())?;
            if capped {
                tick.blocked.push(format!(
                    "{} reached its repair limit. Inspect Tester report {} and its defects",
                    task.task_id, result.report_id
                ));
            }
            return Ok(false);
        }

        let patch = submitted(ReportKind::TestPatch, None);
        let turn = if let Some(patch) = patch {
            let plan = submitted(ReportKind::TestPlan, None)
                .context("Submit a test plan before its patch")?;
            ensure!(
                patch.body["plan_id"] == plan.report_id,
                "Submit a patch for the current test plan"
            );
            if final_stage {
                TesterTurn::RunFinal {
                    plan_id: plan.report_id.clone(),
                    patch_id: patch.report_id.clone(),
                }
            } else {
                let promoted = format!("tester.promoted.{}", patch.report_id);
                if store.db().task_state::<bool>(&promoted)?.is_none() {
                    let ranges = task
                        .repositories
                        .iter()
                        .map(|repo| {
                            Ok(TestPatch {
                                repository_id: repo.repository_id.clone(),
                                tip: patch.body["ranges"][&repo.repository_id]["tip"]
                                    .as_str()
                                    .context("Patch omits a repository tip")?
                                    .to_owned(),
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if !ranges.is_empty() {
                        promote_test_range(store, &task.task_id, &ranges)?;
                    }
                    store.db().reserve_task_state(&promoted, true)?;
                    return Ok(false);
                }
                TesterTurn::RunSubmission {
                    plan_id: plan.report_id.clone(),
                    patch_id: patch.report_id.clone(),
                }
            }
        } else {
            ensure!(
                !final_stage,
                "Submit the Tester plan and patch before final review"
            );
            TesterTurn::Author
        };
        let scope = crate::super_agent::tester::assignment::Scope::new(task, turn.clone())?;
        if let Some(job) = job {
            let previous: Assignment = store
                .db()
                .task_state(&format!("tester.turn.{}", job.id))?
                .context("Restore the Tester assignment")?;
            ensure!(previous.scope != scope,
                "Tester job {} ended {} without its required report. Supply a runnable test command, then resume this task", job.id, job.status);
        }
        ensure!(
            self.config.agents.tester.enabled,
            "Enable superAgent.agents.tester.enabled to continue the assigned verification"
        );
        crate::foreground::check()?;
        let launcher = self.launcher();
        let outcome = if task.tester.session_id.is_some() {
            launcher.resume_tester(task, turn).await?
        } else {
            launcher.launch_tester(task).await?
        };
        if outcome.fresh {
            tick.launched
                .push(format!("{} tester {}", task.task_id, outcome.session_id));
        }
        Ok(false)
    }
}
