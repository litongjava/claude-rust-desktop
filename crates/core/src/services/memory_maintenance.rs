//! Only the host resolves a scope and moves originals. The child selects indices.
use super::memory_files::FileMemory;
use crate::experience;
use anyhow::{ensure, Result};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(crate) const LIMIT: usize = 100;

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct Candidate {
    pub filename: String,
    pub name: String,
    pub description: String,
    pub version: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Scope {
    pub directory: PathBuf,
    pub kind: String,
    pub candidates: Vec<Candidate>,
}

fn experience_enabled(memory: &FileMemory, workspace: &Path) -> Result<bool> {
    Ok(experience::try_enabled(&memory.context)?
        && !experience::is_internal_workspace(
            workspace,
            &memory.context.paths.layout().workspaces(),
        ))
}

pub(crate) fn pending(memory: &FileMemory, workspace: &Path) -> Result<Vec<Scope>> {
    let mut scopes = memory.overflow_scopes()?;
    if experience_enabled(memory, workspace)? {
        scopes.extend(experience::overflow_scopes(workspace)?);
    }
    Ok(scopes)
}

pub(crate) fn apply(
    memory: &FileMemory,
    workspace: &Path,
    scope: &Scope,
    selected: &[usize],
    permit: &dyn Fn(&Path) -> bool,
) -> Result<usize> {
    let count = scope.candidates.len();
    ensure!(
        count > LIMIT && selected.len() == count - LIMIT,
        "Wrong number of archive candidates"
    );
    let mut seen = HashSet::new();
    ensure!(
        selected.iter().all(|&i| i < count && seen.insert(i)),
        "Invalid or duplicate archive candidate"
    );
    if scope.kind == "experience" {
        ensure!(
            experience_enabled(memory, workspace)?,
            "Experience maintenance is disabled"
        );
        experience::archive_selected(workspace, scope, selected, permit)
    } else {
        memory.archive_selected(scope, selected, permit)
    }
}
