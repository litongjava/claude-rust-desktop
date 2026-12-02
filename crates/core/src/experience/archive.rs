use super::{file_header, header, open_scope, scope_roots, SafeDir, MAX_FILE_BYTES};
use crate::memory::files::{content_hash, valid_filename, MemoryFileError};
use crate::services::memory_maintenance::{Candidate, Scope, LIMIT};
use anyhow::{ensure, Result};
use std::{io::Read, path::Path, time::SystemTime};

// Ignore unrelated (including non-UTF-8) filenames. All content reads and
// moves use the pinned directory, never paths from this listing.
fn filenames(dir: &SafeDir) -> Result<impl Iterator<Item = String>> {
    Ok(std::fs::read_dir(dir.path())?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|ty| ty.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|s| valid_filename(s)))
}

/// Unlike the combined prompt index, count files before deduplicating display names.
/// Oldest edited first, then filename for a stable tie-breaker.
fn ranked_overflow(dir: &SafeDir) -> Result<Vec<Candidate>> {
    let files: Vec<_> = filenames(dir)?.collect();
    if files.len() <= LIMIT {
        return Ok(Vec::new());
    }
    let mut candidates = Vec::new();
    for filename in files {
        let Ok(file) = dir.open_read(&filename) else {
            continue;
        };
        let metadata = file.metadata()?;
        if metadata.len() > MAX_FILE_BYTES as u64 {
            continue;
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok((name, description)) = header(&bytes) else {
            continue;
        };
        candidates.push((
            metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            Candidate {
                filename,
                name,
                description,
                version: content_hash(&bytes),
            },
        ));
    }
    if candidates.len() <= LIMIT {
        return Ok(Vec::new());
    }
    candidates
        .sort_unstable_by(|(ta, a), (tb, b)| ta.cmp(tb).then_with(|| a.filename.cmp(&b.filename)));
    Ok(candidates
        .into_iter()
        .map(|(_, candidate)| candidate)
        .collect())
}

/// Read-only discovery. Missing directories are not initialized.
pub(crate) fn overflow_scopes(workspace: &Path) -> Result<Vec<Scope>> {
    let workspace = workspace.canonicalize()?;
    let root = SafeDir::root(&workspace)?;
    let mut scopes = Vec::new();
    for directory in scope_roots(&workspace) {
        let Some(dir) = open_scope(&root, &workspace, &directory) else {
            continue;
        };
        let candidates = match ranked_overflow(&dir) {
            Ok(candidates) => candidates,
            Err(error) => {
                tracing::warn!(%error, "Skipping unreadable experience directory");
                continue;
            }
        };
        if !candidates.is_empty() {
            scopes.push(Scope {
                directory,
                kind: "experience".into(),
                candidates,
            });
        }
    }
    Ok(scopes)
}

/// `selected` contains zero-based indices into the original snapshot. Never
/// interpret a model-generated name or version as a destination path.
pub(crate) fn archive_selected(
    workspace: &Path,
    scope: &Scope,
    selected: &[usize],
    permit: &dyn Fn(&Path) -> bool,
) -> Result<usize> {
    ensure!(scope.kind == "experience", "Not an experience scope");
    let workspace = workspace.canonicalize()?;
    ensure!(
        scope_roots(&workspace).contains(&scope.directory),
        "Unknown experience directory"
    );
    let root = SafeDir::root(&workspace)?;
    let Some(dir) = open_scope(&root, &workspace, &scope.directory) else {
        return Ok(0);
    };
    let bucket = uuid::Uuid::new_v4().to_string();
    let archive_path = dir.path().join("archive");
    let destination = archive_path.join(&bucket);
    let selected: Vec<_> = selected
        .iter()
        .filter_map(|&i| scope.candidates.get(i))
        .collect();
    ensure!(
        permit(&archive_path)
            && permit(&archive_path.join("lock"))
            && permit(&destination)
            && selected.iter().all(|entry| {
                valid_filename(&entry.filename)
                    && permit(&dir.path().join(&entry.filename))
                    && permit(&destination.join(&entry.filename))
            }),
        "Experience archive paths not authorized"
    );
    let mut archived = 0;
    let mut lock = None;
    for expected in selected {
        let Ok(Some(bytes)) = dir.read(&expected.filename, MAX_FILE_BYTES) else {
            continue;
        };
        let version = content_hash(&bytes);
        if version != expected.version || header(&bytes).is_err() {
            continue;
        };
        if lock.is_none() {
            if filenames(&dir)?.nth(LIMIT).is_none() {
                break;
            }
            // Serialize hosts applying different selections to the same directory.
            // The lock lives outside the active index (and is never deleted).
            let archive = dir.child("archive")?;
            let file = archive.lock_file(false)?;
            crate::fs::try_lock_file(&file)?;
            archive.verify_file("lock", &file)?;
            lock = Some(file);
        }
        // External editors need not hold our lock. Recount just enough valid
        // headers before each move; do not rehash and sort the entire scope.
        if filenames(&dir)?
            .filter(|name| file_header(&dir, name).is_ok())
            .nth(LIMIT)
            .is_none()
        {
            break;
        }
        let dest = dir.child("archive")?.child(&bucket)?;
        match dir.move_version(&dest, &expected.filename, &version, MAX_FILE_BYTES) {
            Ok(()) => archived += 1,
            Err(MemoryFileError::Conflict(_)) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(archived)
}

#[cfg(test)]
mod tests;
