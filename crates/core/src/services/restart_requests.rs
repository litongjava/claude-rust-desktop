//! A model-requested CLI restart, queued and executed by the interactive host
//! once the current turn finishes (equivalent to the user running `/restart`).
use crate::{db::session_store::settings, tools::ToolDefinition};
use anyhow::{ensure, Result};
use serde_json::json;

pub fn definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some("Restart the interactive dcl CLI after the current turn finishes".into()),
        name: "Restart".into(),
        description: "Queue a restart of the interactive `dcl` process after the current turn finishes, resuming this same session (equivalent to `/restart`). Useful after building and installing a new `dcl` binary so the running CLI picks up the updated executable. It does not interrupt the current turn; finish your response normally and the host will relaunch `dcl` immediately afterward. Only available in an interactive main CLI session.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "maxLength": 500,
                    "description": "Optional short reason for restarting dcl."
                }
            },
            "additionalProperties": false
        }),
    }
}

pub fn request(
    db: &impl crate::db::session_store::SessionAccess,
    session: &str,
    reason: Option<&str>,
) -> Result<String> {
    let note = reason.map(str::trim).unwrap_or("");
    ensure!(
        note.chars().count() <= 500,
        "reason must contain at most 500 characters"
    );
    let stored = note.to_owned();
    db.select_session(session)?
        .set_preference(settings::RESTART_REQUEST, Some(&stored))?;
    Ok("Restart queued. The interactive dcl host will restart and resume this session once the current turn finishes. Complete your response normally.".into())
}

pub fn take(
    db: &impl crate::db::session_store::SessionAccess,
    session: &str,
) -> Result<Option<String>> {
    let repo = db.select_session(session)?;
    let pending = repo.preference(settings::RESTART_REQUEST)?;
    if pending.is_some() {
        repo.set_preference(settings::RESTART_REQUEST, None)?;
    }
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RuntimePaths, SessionStore};
    use crate::services::customization::{default_loading, is_core_tool, ToolLoading};

    #[test]
    fn restart_tool_is_on_demand_and_roundtrips_request() {
        assert!(!is_core_tool("Restart"));
        assert_eq!(
            default_loading("Restart"),
            ToolLoading {
                enabled: false,
                on_demand: true,
            }
        );
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let stores = paths.open_database().unwrap();
        let session_store = SessionStore::new(stores.clone());
        let id = session_store.create(&workspace, "test-model", "test-provider").unwrap();

        assert_eq!(take(&*stores, &id).unwrap(), None);
        let msg = request(&*stores, &id, Some("installed updated dcl")).unwrap();
        assert!(msg.contains("Restart queued"));
        assert_eq!(take(&*stores, &id).unwrap().as_deref(), Some("installed updated dcl"));
        assert_eq!(take(&*stores, &id).unwrap(), None);
    }
}
