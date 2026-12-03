//! Prepare caller-typed CLI prompts before crossing a worker or durable queue boundary.
use super::{RuntimePaths, SessionStore};
use crate::images;
use anyhow::Result;
use deepseek_code_core::{
    db::session_store::Admission,
    services::input_queue::{self, QueueMode, QueueOrigin},
    skills::aliases,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct UserSubmission {
    pub alias: Option<String>,
    pub images: Vec<PathBuf>,
}

impl UserSubmission {
    pub(super) fn prepare(
        data: &Path,
        workspace: &Path,
        typed: &str,
        pasted: Option<Vec<PathBuf>>,
    ) -> Result<Self> {
        Ok(Self {
            alias: aliases::resolve(data, workspace, typed)?,
            images: pasted
                .map(|paths| images::image_paths_with_pasted(workspace, typed, paths))
                .unwrap_or_default(),
        })
    }
}

pub(crate) fn enqueue_prompt(
    paths: &RuntimePaths,
    store: &SessionStore,
    id: &str,
    typed: &str,
    mode: QueueMode,
) -> Result<Admission> {
    let shard = store.db.open_session(id)?;
    if aliases::invoked_name(typed).is_some() {
        let workspace = store.workspace(id, &paths.data_dir.join("data/workspaces"))?;
        let pasted = input_queue::pasted_images(&paths.data_dir, id, typed);
        let submission = UserSubmission::prepare(&paths.data_dir, &workspace, typed, Some(pasted))?;
        if let Some(text) = submission.alias {
            let content = if !submission.images.is_empty() {
                images::content_from_paths(&workspace, &text, &submission.images)?
            } else {
                Value::String(text)
            };
            return shard.enqueue_cli_alias(typed, &content, mode);
        }
    }
    let content = input_queue::content_with_images(&paths.data_dir, id, typed)
        .map(Value::Array)
        .unwrap_or_else(|| Value::String(typed.into()));
    shard.enqueue(
        &format!("cli-send:{}", uuid::Uuid::new_v4()),
        &content,
        mode,
        QueueOrigin::User,
    )
}
