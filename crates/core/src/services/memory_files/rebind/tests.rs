use super::*;
use crate::runtime::{RuntimePaths, SessionStore};
use crate::services::{memory_files::FileMemory, EnvironmentCredentials};
use std::{fs, process::Command, sync::Arc};

#[test]
fn selecting_one_child_git_root_changes_only_session_memory() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let context = ServiceContext::open(
        RuntimePaths::new(root.join("data"))?,
        Arc::new(EnvironmentCredentials),
    )?;
    let workspace = root.join("workspace");
    fs::create_dir(&workspace)?;
    let sessions = SessionStore::new(context.db.clone());
    let id = sessions.create(&workspace, "fixture", "fixture")?;
    let other = sessions.create(&workspace, "fixture", "fixture")?;
    let shard = context.db.open_session(&id)?;
    let original = FileMemory::session(&context, &id)?;
    original.store(false)?;
    let original_index = original.directory.join("MEMORY.md");
    fs::write(&original_index, "original project notes")?;
    let first = workspace.join("first");
    let second = workspace.join("second");
    for child in [&first, &second] {
        assert!(Command::new("git")
            .args(["init", "--quiet"])
            .arg(child)
            .status()?
            .success());
    }
    let preview = rebind_session(&context, &id, &first, None)?;
    let token = preview["confirmation"].as_str().unwrap();
    let new_dir = context
        .paths
        .data_dir
        .join("data/memory/projects")
        .join(preview["new_scope"].as_str().unwrap());
    assert_eq!(preview["old_scope"], original.scope.key());
    assert_eq!(preview["applied"], false);
    assert!(rebind_session(&context, &id, &second, Some(token)).is_err());
    assert!(rebind_session(&context, &other, &first, Some(token)).is_err());
    assert!(rebind_session(&context, &id, &root, None).is_err());
    assert!(shard.read(|r| r.setting(SELECTED))?.is_none());
    assert_eq!(FileMemory::session(&context, &id)?.scope, original.scope);
    let sibling_preview = rebind_session(&context, &id, &second, None)?;
    assert_eq!(
        rebind_session(&context, &id, &first, Some(token))?["applied"],
        true
    );
    assert!(rebind_session(
        &context,
        &id,
        &second,
        sibling_preview["confirmation"].as_str()
    )
    .is_err());
    assert!(!new_dir.exists());
    assert_eq!(fs::read_to_string(&original_index)?, "original project notes");
    assert_eq!(shard.workspace()?.canonicalize()?, workspace);
    let project = shard.repository().workspace_project()?.unwrap();
    assert_eq!(
        shard.read(|r| r.setting(SELECTED))?,
        Some((project.id, first.clone()))
    );
    assert_eq!(
        FileMemory::session(&context, &id)?.scope.key(),
        preview["new_scope"].as_str().unwrap()
    );
    assert_eq!(FileMemory::session(&context, &other)?.scope, original.scope);
    assert_eq!(
        selected_root(&shard, &Some("another-project".into()))?,
        None
    );
    fs::rename(&first, workspace.join("moved"))?;
    assert!(crate::services::memory_files::suspension_warning(&context, &id)?.is_some());
    assert!(FileMemory::session(&context, &id).is_err());
    Ok(())
}

#[test]
fn refuses_external_gitdir_private_root_and_redirected_paths() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let workspace = root.join("workspace");
    let roots = std::slice::from_ref(&workspace);
    fs::create_dir(&workspace)?;
    assert_eq!(checked_path(&workspace, roots)?, workspace);
    assert!(checked_path(&workspace, &[]).is_err());
    if let Some(home) = dirs::home_dir() {
        assert!(checked_path(&home, std::slice::from_ref(&home)).is_err());
    }
    let child = workspace.join("child");
    fs::create_dir(&child)?;
    #[cfg(unix)]
    {
        let link = workspace.join("link");
        std::os::unix::fs::symlink(&child, &link)?;
        assert!(checked_path(&link, roots).is_err());
    }
    assert!(Command::new("git")
        .args(["init", "--quiet", "--separate-git-dir"])
        .arg(root.join("outside.git"))
        .arg(&child)
        .status()?
        .success());
    assert!(target(&child, roots).is_err());
    Ok(())
}
