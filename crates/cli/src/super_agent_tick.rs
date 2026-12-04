//! The host-owned Super Agent tick for the interactive CLI.
//!
//! The Router model only appends events and reports. This module runs the
//! deterministic orchestrator between turns, so tasks are prepared once,
//! Coder plan approval is requested from the configured policy, and the same
//! Coder is resumed only after that approval. Desktop runs the same core tick
//! from its own host loop.
use crate::session::Session;
use anyhow::Result;
use deepseek_code_core::super_agent::config::SuperAgentConfig;
use deepseek_code_core::super_agent::orchestrator::Orchestrator;

pub async fn tick(session: &Session, previous: &mut Vec<TaskStatus>) -> Result<()> {
    let router = session.selected_session()?;
    let role = deepseek_code_core::super_agent::role::load(&router, router.id())?;
    if !role.is_router() {
        return Ok(());
    }
    let context = crate::services::context(&session.paths)?;
    let config = SuperAgentConfig::load(&context)?;
    let provider = session
        .engine
        .resolved_provider(&session.binding_state().provider_id, &session.binding_state().model)
        .await?;
    let orchestrator = Orchestrator::new(
        context,
        config,
        provider,
        session.permission_mode().to_owned(),
        None,
    );
    let report = orchestrator.tick_watched_session(&router).await?;
    let mut current =
        deepseek_code_core::super_agent::status::for_router(&orchestrator.context, &router)?;
    for task in &mut current {
        if task.tester.wait_reason.is_none() {
            task.tester.wait_reason = report
                .waiting
                .iter()
                .filter_map(|line| line.split_once(' '))
                .find(|(id, _)| *id == task.task_id)
                .map(|(_, reason)| reason.to_owned());
        }
        if !previous.contains(task) {
            command_eprintln!("{}", lines(task));
        }
    }
    *previous = current;
    if report.is_empty() {
        return Ok(());
    }
    for line in &report.launched {
        command_eprintln!("Super Agent: started {line}");
    }
    for approval in &report.approvals {
        command_eprintln!(
            "Super Agent: plan approval {approval} is waiting for you. Tell the Router whether to approve the plan."
        );
    }
    for warning in &report.warnings {
        command_eprintln!("Super Agent: {warning}");
    }
    for blocked in &report.blocked {
        command_eprintln!("Super Agent: task blocked: {blocked}");
    }
    Ok(())
}

use deepseek_code_core::{
    db::session_store::SessionDb,
    runtime::RuntimePaths,
    super_agent::{model::TestedVersion, status::TaskStatus},
};

pub(crate) fn tasks(paths: &RuntimePaths, owner: &SessionDb) -> Result<Vec<TaskStatus>> {
    if !deepseek_code_core::super_agent::role::load(owner, owner.id())?.is_router() {
        return Ok(Vec::new());
    }
    deepseek_code_core::super_agent::status::for_router(&crate::services::context(paths)?, owner)
}

pub(crate) fn lines(task: &TaskStatus) -> String {
    use std::fmt::Write;
    let tester = &task.tester;
    let mut text = format!(
        "{} · {} · {} {}\nCoder {} · Reviewer {}\nTester {} · {} · spec {} round {}",
        task.task_id,
        task.title,
        task.phase,
        task.status,
        task.coder,
        task.reviewer,
        tester.stage,
        tester.state,
        task.spec,
        task.round
    );
    if let Some(reason) = &tester.wait_reason {
        let _ = write!(text, "\nWaiting: {reason}");
    }
    if !tester.report_current && !tester.pinned_versions.is_empty() {
        text.push_str("\nPinned candidate");
        write_versions(&mut text, &tester.pinned_versions);
    }
    if let Some(report) = &tester.report {
        let label = if tester.report_current {
            "Result"
        } else {
            "Previous result"
        };
        let _ = write!(
            text,
            "\n{label}: {} · {} · spec {} round {}",
            report.verdict, report.stage, report.spec_version, report.round
        );
        write_versions(&mut text, &report.tested_versions);
        for criterion in &report.acceptance_results {
            for check in &criterion.tests {
                let _ = write!(
                    text,
                    "\n{} / {} · {}",
                    criterion.criterion, check.test_id, check.result
                );
                if let Some(n) = check.count {
                    let _ = write!(text, " · {n} {}", if n == 1 { "test" } else { "tests" });
                }
                if let Some(reason) = &check.reason {
                    let _ = write!(text, " · {reason}");
                }
                if let Some(quote) = &check.quote {
                    let _ = write!(text, "\n  {quote}");
                }
                if let Some(log) = &check.log_path {
                    let _ = write!(text, "\n  {}", log.display());
                }
            }
        }
    }
    crate::background_commands::safe_output(&text)
}

fn write_versions(text: &mut String, versions: &[TestedVersion]) {
    use std::fmt::Write;
    for pin in versions {
        match pin {
            TestedVersion::Git {
                repository_id,
                tested_commit_sha,
            } => {
                let _ = write!(text, "\n{repository_id} {tested_commit_sha}");
            }
            TestedVersion::Snapshot {
                target_id,
                artifact_id,
                ..
            } => {
                let _ = write!(text, "\n{} {artifact_id}", target_id.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_core::super_agent::{
        model::AgentStatus, status::TesterStatus, Phase, Status,
    };

    #[test]
    fn tester_status_lines() {
        let task = TaskStatus {
            task_id: "task-001".into(),
            title: "Example".into(),
            phase: Phase::Reviewing,
            status: Status::Blocked,
            spec: 2,
            round: 1,
            coder: AgentStatus::Idle,
            reviewer: AgentStatus::Idle,
            tester: TesterStatus {
                session_id: None,
                agent_status: AgentStatus::Idle,
                stage: "SUBMISSION",
                state: "DISABLED",
                wait_reason: Some("Enable Tester".into()),
                pinned_versions: vec![TestedVersion::Git {
                    repository_id: "repo".into(),
                    tested_commit_sha: "0123456789abcdef0123456789abcdef01234567".into(),
                }],
                report_id: None,
                report: None,
                report_current: false,
            },
        };
        let text = lines(&task);
        for expected in [
            "Coder IDLE",
            "Reviewer IDLE",
            "Tester SUBMISSION · DISABLED",
            "spec 2 round 1",
            "Waiting: Enable Tester",
            "Pinned candidate\nrepo 0123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(text.contains(expected), "{text}");
        }
    }
}
