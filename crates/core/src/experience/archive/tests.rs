use super::*;
use crate::experience::{scan, DIRECTORY};
use std::{fs, path::PathBuf};

fn archive_selected(workspace: &Path, scope: &Scope, selected: &[usize]) -> Result<usize> {
    super::archive_selected(workspace, scope, selected, &|_| true)
}

fn fill(workspace: &Path, count: usize) -> PathBuf {
    let dir = workspace.join(DIRECTORY);
    fs::create_dir_all(&dir).unwrap();
    for n in 0..count {
        fs::write(
            dir.join(format!("e{n:03}.md")),
            format!("---\nname: item-{n}\ndescription: symptom\n---\nbody\n"),
        )
        .unwrap();
    }
    dir
}

#[test]
fn counts_each_physical_directory_before_prompt_deduplication() {
    let ws = tempfile::tempdir().unwrap();
    let root = fill(ws.path(), 100);
    let child = fill(&ws.path().join("子 project"), 100);
    fill(&ws.path().join("second"), 2);
    // Empty siblings do not consume another physical directory's archive quota.
    for i in 0..100 {
        fs::create_dir(ws.path().join(format!("empty-{i}"))).unwrap();
    }
    fs::write(root.join("invalid.md"), "invalid").unwrap();
    fs::create_dir(child.join("not-a-file.md")).unwrap();
    assert!(overflow_scopes(ws.path()).unwrap().is_empty());
    for dir in [&child, &root] {
        fs::write(
            dir.join("extra.md"),
            "---\nname: item-0\ndescription: same name, different file\n---\n",
        )
        .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(dir.join("extra.md"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
    }
    let scopes = overflow_scopes(ws.path()).unwrap();
    assert_eq!(scopes.len(), 2);
    for (scope, dir) in scopes.iter().zip([root, child]) {
        assert_eq!(scope.directory, dir.canonicalize().unwrap());
        assert_eq!(scope.candidates.len(), 101);
        assert_eq!(scope.candidates[0].filename, "extra.md");
        assert_eq!(scope.candidates[0].description, "same name, different file");
    }
}

#[test]
fn archives_exact_bytes_and_preserves_older_version_with_same_filename() {
    let ws = tempfile::tempdir().unwrap();
    let dir = fill(ws.path(), 100);
    let filename = "selected.md";
    for body in ["first", "second"] {
        let bytes = format!("---\r\nname: chosen\r\ndescription: symptom\r\n---\r\n{body}  ");
        fs::write(dir.join(filename), bytes.as_bytes()).unwrap();
        let scope = overflow_scopes(ws.path()).unwrap().remove(0);
        let i = scope
            .candidates
            .iter()
            .position(|c| c.filename == filename)
            .unwrap();
        let version = content_hash(bytes.as_bytes());
        assert_eq!(scope.candidates[i].version, version);
        assert_eq!(archive_selected(ws.path(), &scope, &[i, i, 0]).unwrap(), 1);
        assert!(walkdir::WalkDir::new(dir.join("archive"))
            .into_iter()
            .flatten()
            .any(|e| e.file_name() == filename && fs::read(e.path()).unwrap() == bytes.as_bytes()));
        assert!(!dir.join(filename).exists());
    }
    assert!(overflow_scopes(ws.path()).unwrap().is_empty());
    assert_eq!(scan(ws.path()).entries.len(), 100);
    assert_eq!(
        walkdir::WalkDir::new(dir.join("archive"))
            .into_iter()
            .flatten()
            .filter(|e| e.file_name() == filename)
            .count(),
        2
    );
}

#[test]
fn denied_destination_keeps_entire_batch_unchanged() {
    let ws = tempfile::tempdir().unwrap();
    let dir = fill(ws.path(), 102);
    let scope = overflow_scopes(ws.path()).unwrap().remove(0);
    let denied = &scope.candidates[1].filename;
    let archive = scope.directory.join("archive");
    let permit = |path: &Path| !path.starts_with(&archive) || !path.ends_with(denied);
    assert!(super::archive_selected(ws.path(), &scope, &[0, 1], &permit).is_err());
    assert!(!dir.join("archive").exists());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 102);
}

#[test]
fn refuses_stale_versions_foreign_directories_and_exhausted_overflow() {
    let ws = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let dir = fill(ws.path(), 101);
    let scope = overflow_scopes(ws.path()).unwrap().remove(0);
    assert!(archive_selected(other.path(), &scope, &[0]).is_err());
    let selected = dir.join(&scope.candidates[0].filename);
    let replacement = "---\nname: replaced\ndescription: symptom\n---\nnew body";
    fs::write(&selected, replacement).unwrap();
    assert_eq!(archive_selected(ws.path(), &scope, &[0]).unwrap(), 0);
    assert_eq!(fs::read_to_string(&selected).unwrap(), replacement);
    fs::remove_file(&selected).unwrap();
    assert_eq!(archive_selected(ws.path(), &scope, &[1]).unwrap(), 0);
    assert!(dir.join(&scope.candidates[1].filename).is_file());
    assert!(!dir.join("archive").exists());
}

#[cfg(unix)]
#[test]
fn refuses_redirected_source_archive_and_scope_components() {
    use std::os::unix::fs::symlink;
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let child = ws.path().join("child");
    let dir = fill(&child, 102);
    let scope = overflow_scopes(ws.path()).unwrap().remove(0);
    let selected = dir.join(&scope.candidates[0].filename);
    let external = outside.path().join("private");
    fs::rename(&selected, &external).unwrap();
    symlink(&external, &selected).unwrap();
    assert_eq!(archive_selected(ws.path(), &scope, &[0]).unwrap(), 0);
    symlink(outside.path(), dir.join("archive")).unwrap();
    assert!(archive_selected(ws.path(), &scope, &[1]).is_err());
    assert!(dir.join(&scope.candidates[1].filename).is_file());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    fs::rename(child.join(".agents"), outside.path().join("source")).unwrap();
    symlink(outside.path().join("source"), child.join(".agents")).unwrap();
    assert!(overflow_scopes(ws.path()).unwrap().is_empty());
    assert!(scan(ws.path()).entries.is_empty());
    assert_eq!(archive_selected(ws.path(), &scope, &[1]).unwrap(), 0);
}
