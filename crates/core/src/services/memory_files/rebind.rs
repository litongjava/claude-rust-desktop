use super::{private_roots, MemoryScope, ServiceContext};
use crate::db::session_store::{settings, SessionDb};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

const SELECTED: settings::Setting<(String, PathBuf)> =
    settings::Setting::new("memory.selected-root");

fn canonical_directory(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute() && path.is_dir(),
        "Expected an existing absolute project directory"
    );
    let canonical = path.canonicalize()?;
    ensure!(
        dunce::simplified(&canonical) == dunce::simplified(path),
        "Project path is redirected or not canonical: {}",
        path.display()
    );
    Ok(canonical)
}

fn checked_path(path: &Path, roots: &[PathBuf]) -> Result<PathBuf> {
    ensure!(
        !private_roots(roots),
        "Private workspace memory cannot be rebound"
    );
    let path = canonical_directory(path)?;
    let mut within = false;
    for root in roots {
        within |= path.starts_with(canonical_directory(root)?);
    }
    ensure!(
        within,
        "Selected path is outside the session's trusted project roots"
    );
    Ok(path)
}

pub(super) fn selected_root(
    shard: &SessionDb,
    project_id: &Option<String>,
) -> Result<Option<PathBuf>> {
    let saved = shard.read(|r| r.setting(SELECTED))?;
    Ok(saved
        .filter(|(id, _)| Some(id) == project_id.as_ref())
        .map(|(_, path)| path))
}

pub(super) fn target(path: &Path, roots: &[PathBuf]) -> Result<(PathBuf, MemoryScope)> {
    let selected = checked_path(path, roots)?;
    let scope = MemoryScope::project(std::slice::from_ref(&selected), true)?;
    ensure!(
        scope.git_directory_is_within(&selected, roots)?,
        "Git directory is outside the session's trusted project roots"
    );
    Ok((selected, scope))
}

/// Recompute the preview on confirmation. Never open a catalog, move notes, or change workspace.
pub fn rebind_session(
    context: &ServiceContext,
    id: &str,
    path: &Path,
    confirmation: Option<&str>,
) -> Result<Value> {
    let shard = context.db.open_session(id)?;
    let _guard = shard.hold_incarnation()?;
    // Resolving a projectless workspace would bootstrap its private directory.
    ensure!(
        shard.repository().workspace_project()?.is_some(),
        "Private workspace memory cannot be rebound"
    );
    let (_, project, _) = shard.scoped_stores().engine_workspace(
        &context.paths.data_dir.join("data/workspaces"),
        id,
        None,
    )?;
    let project = project.context("Private workspace memory cannot be rebound")?;
    let roots: Vec<_> = project
        .folders
        .iter()
        .map(|f| PathBuf::from(&f.path))
        .collect();
    let (selected, scope) = target(path, &roots)?;
    let (old, previous_selection) =
        shard.read(|r| Ok((r.setting(settings::MEMORY_SCOPE)?, r.setting(SELECTED)?)))?;
    let token = crate::memory::files::content_hash(&serde_json::to_vec(&(
        "memory.rebind.v1",
        id,
        shard.incarnation(),
        &project.id,
        &roots,
        &old,
        &previous_selection,
        &selected,
        scope.key(),
    ))?);
    if let Some(confirm) = confirmation {
        ensure!(
            confirm == token,
            "Memory rebind preview changed or confirmation is invalid; preview again"
        );
        shard.write(|w| {
            ensure!(
                w.setting(settings::MEMORY_SCOPE)? == old
                    && w.setting(SELECTED)? == previous_selection
                    && target(path, &roots)? == (selected.clone(), scope.clone()),
                "Memory rebind preview changed; preview again"
            );
            w.set_setting(SELECTED, &(project.id.clone(), selected.clone()))?;
            w.set_setting(
                settings::MEMORY_SCOPE,
                &(Some(project.id.clone()), scope.key().to_owned()),
            )
        })?;
    }
    Ok(
        json!({"session": id, "project_id": project.id, "project_path": selected,
        "old_scope": old.map(|(_, key)| key), "new_scope": scope.key(), "confirmation": token, "applied": confirmation.is_some()}),
    )
}
