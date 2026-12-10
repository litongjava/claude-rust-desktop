//! Manage the records polled by `ScheduledTaskScheduler`.
use crate::db::{session_store::Schedules, task_repo::ScheduledTaskRow};
use chrono::Utc;
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    #[error("Scheduled task not found")]
    Missing,
    #[error("{0}")]
    Invalid(String),
    #[error("System commands and webhooks require the server owner; they run outside the account workspace")]
    OwnerOnly,
    #[error(transparent)]
    Store(#[from] anyhow::Error),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateTask {
    name: String,
    description: Option<String>,
    cron_expression: String,
    task_type: String,
    task_config: String,
    conversation_id: Option<String>,
    is_enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateTask {
    name: Option<String>,
    description: Option<String>,
    cron_expression: Option<String>,
    task_type: Option<String>,
    task_config: Option<String>,
    conversation_id: Option<String>,
    is_enabled: Option<bool>,
}

pub(super) fn requires_owner(kind: &str) -> bool {
    matches!(kind, "system" | "webhook") && crate::runtime::confined_workspace().is_some()
}

fn validate(name: &str, kind: &str, config: &str) -> Result<(), TaskError> {
    if requires_owner(kind) {
        return Err(TaskError::OwnerOnly);
    }
    if name.trim().is_empty() || config.trim().is_empty() {
        return Err(TaskError::Invalid(
            "Task name and configuration are required".into(),
        ));
    }
    match kind {
        "prompt" | "report" | "system" => Ok(()),
        "webhook" => {
            let body = serde_json::from_str::<serde_json::Value>(config).ok();
            let url = body
                .as_ref()
                .and_then(|v| v["url"].as_str())
                .and_then(|s| reqwest::Url::parse(s).ok());
            if url.is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) {
                Ok(())
            } else {
                Err(TaskError::Invalid(
                    "Webhook configuration needs an HTTP(S) url".into(),
                ))
            }
        }
        _ => Err(TaskError::Invalid(format!("Unknown task type: {kind}"))),
    }
}

fn next_run(expression: &str) -> Result<String, TaskError> {
    if expression.len() > 512 {
        return Err(TaskError::Invalid("Cron expression is too long".into()));
    }
    crate::task::cron::calc_next_run_local(expression, &Utc::now())
        .map_err(|e| TaskError::Invalid(format!("Invalid schedule: {e}")))
}

pub fn get(db: &dyn Schedules, id: &str) -> Result<ScheduledTaskRow, TaskError> {
    db.get_scheduled_task(id)?.ok_or(TaskError::Missing)
}

pub fn create(db: &dyn Schedules, task: CreateTask) -> Result<ScheduledTaskRow, TaskError> {
    validate(&task.name, &task.task_type, &task.task_config)?;
    let next = next_run(&task.cron_expression)?;
    let now = Utc::now().to_rfc3339();
    let id = uuid::Uuid::new_v4().to_string();
    db.insert_scheduled_task(
        &id,
        &task.name,
        task.description.as_deref(),
        &task.cron_expression,
        &task.task_type,
        &task.task_config,
        task.conversation_id.as_deref(),
        task.is_enabled,
        Some(&next),
        &now,
        &now,
    )?;
    get(db, &id)
}

pub fn update(db: &dyn Schedules, id: &str, task: UpdateTask) -> Result<(), TaskError> {
    let old = get(db, id)?;
    validate(
        task.name.as_deref().unwrap_or(&old.name),
        task.task_type.as_deref().unwrap_or(&old.task_type),
        task.task_config.as_deref().unwrap_or(&old.task_config),
    )?;
    let next = task.cron_expression.as_deref().map(next_run).transpose()?;
    db.update_scheduled_task(
        id,
        task.name.as_deref(),
        task.description.as_deref(),
        task.cron_expression.as_deref(),
        task.task_type.as_deref(),
        task.task_config.as_deref(),
        task.conversation_id.as_deref(),
        task.is_enabled,
        next.as_deref(),
        &Utc::now().to_rfc3339(),
    )?;
    Ok(())
}
