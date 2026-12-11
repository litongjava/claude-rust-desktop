//! Shared read-only discovery and bounded YAML for repository Markdown records.
use crate::memory::files::{format, SafeDir};
use serde_yaml::{Mapping, Value};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) fn roots(workspace: &Path, directory: &str) -> Vec<PathBuf> {
    let mut children: Vec<_> = std::fs::read_dir(workspace)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            !e.file_name().to_string_lossy().starts_with('.')
                && e.file_type().is_ok_and(|t| t.is_dir())
        })
        .map(|e| e.path().join(directory))
        .collect();
    children.sort();
    std::iter::once(workspace.join(directory))
        .chain(children)
        .collect()
}

pub(crate) fn open_scope(
    root: &Arc<SafeDir>,
    workspace: &Path,
    directory: &Path,
) -> Option<Arc<SafeDir>> {
    let mut dir = Arc::clone(root);
    for component in directory.strip_prefix(workspace).ok()?.components() {
        let std::path::Component::Normal(name) = component else {
            return None;
        };
        dir = dir.child_existing(name.to_str()?).ok()?;
    }
    Some(dir)
}

pub(crate) fn visit(
    workspace: &Path,
    directory: &str,
    mut read: impl FnMut(&SafeDir, &str, &Path) -> Result<(), String>,
) -> Vec<(PathBuf, String)> {
    let mut skipped = Vec::new();
    let Some(pinned) = workspace
        .canonicalize()
        .ok()
        .and_then(|p| SafeDir::root(&p).ok())
    else {
        return skipped;
    };
    for root in roots(workspace, directory)
        .into_iter()
        .take(crate::experience::MAX_SCAN_DIRS)
    {
        let Some(dir) = open_scope(&pinned, workspace, &root) else {
            continue;
        };
        for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            let Ok(ty) = entry.file_type() else { continue };
            let result = if ty.is_symlink() {
                Err("symlink".into())
            } else if ty.is_file() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                read(&dir, &name, &entry.path())
            } else {
                continue;
            };
            if let Err(reason) = result {
                tracing::debug!(path = %entry.path().display(), %reason, "Skipped project record");
                skipped.push((entry.path(), reason));
            }
        }
    }
    skipped
}

pub(crate) fn mapping(yaml: &str) -> Result<Mapping, String> {
    format::yaml_subset(yaml).map_err(|e| e.to_string())?;
    let value: Value = serde_yaml::from_str(yaml).map_err(|_| "invalid frontmatter YAML")?;
    format::validate_value(&value, 0).map_err(|e| e.to_string())?;
    match value {
        Value::Mapping(map) => Ok(map),
        _ => Err("frontmatter must be a mapping".into()),
    }
}

pub(crate) fn field<'a>(
    map: &'a Mapping,
    key: &str,
    max_chars: usize,
    max_bytes: Option<usize>,
) -> Result<&'a str, String> {
    let value = map
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing/string field: {key}"))?;
    if value.trim().is_empty()
        || value.chars().count() > max_chars
        || value.chars().any(char::is_control)
    {
        return Err(format!("invalid {key}"));
    }
    if let Some(max) = max_bytes.filter(|max| value.len() > *max) {
        return Err(format!("{key} exceeds {max} bytes"));
    }
    Ok(value)
}
