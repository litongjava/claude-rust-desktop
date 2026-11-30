//! Publish the embedded skill generation in one namespace operation.
use super::bundled_resources::FILES;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
    sync::LazyLock,
};

const RECORD_FILE: &str = ".bundled-version";

/// `CARGO_PKG_VERSION` plus a digest of every embedded skill file.
static TREE_VERSION: LazyLock<String> = LazyLock::new(|| {
    let mut hasher = Sha256::new();
    for (skill, relative, bytes) in FILES {
        update_field(&mut hasher, skill.as_bytes());
        update_field(&mut hasher, relative.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    format!("{}+{}", env!("CARGO_PKG_VERSION"), hex(&hasher.finalize()))
});

fn update_field(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub(super) fn install(bundled: &Path) -> Result<()> {
    install_with(bundled, |_| Ok(()))
}

mod directories;
mod publication;

pub(super) fn visible_entry(entry: &walkdir::DirEntry) -> bool {
    entry.depth() != 1
        || !entry.file_name().to_str().is_some_and(|name| {
            name.strip_prefix(".bundled-stage-")
                .or_else(|| name.strip_prefix(".bundled-retired-"))
                .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
        })
}

/// Fence edits through the manager against copying and replacing a bundled tree.
pub(super) fn lock_edits(parent: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(parent)?;
    publication::lock(&parent.join(".bundled-install.lock"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Recorded,
    Created,
    Staged,
    Published,
}

fn current(live: &Path) -> Result<bool> {
    let path = live.join(RECORD_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= 256 => (),
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    let installed = fs::read(path)?;
    let Ok(version) = std::str::from_utf8(&installed) else {
        return Ok(false);
    };
    Ok(version == *TREE_VERSION
        || version.rsplit_once('+').is_some_and(|(_, hash)| {
            TREE_VERSION
                .rsplit_once('+')
                .is_some_and(|(_, current)| hash == current)
        }))
}

fn install_with(live: &Path, step: impl Fn(Phase) -> Result<()>) -> Result<()> {
    if matches!(fs::symlink_metadata(live), Ok(m) if !m.is_dir()) {
        return Ok(());
    }
    let parent = live.parent().context("Missing bundled skill parent")?;
    if current(live)? && !publication::pending(&parent.join(".bundled-install.lock"))? {
        return Ok(());
    }
    let mut lock = lock_edits(parent)?;
    publication::recover(parent, &mut lock)?;
    let existing = match fs::symlink_metadata(live) {
        Ok(m) if m.is_dir() => true,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if existing && current(live)? {
        return Ok(());
    }
    let stage = publication::record_stage(parent, &mut lock)?;
    step(Phase::Recorded)?;
    publication::create_stage(&stage)?;
    // Linux samples s_wb_err when opening the file description (fs/open.c).
    // syncfs checks errors since that sample (fs/sync.c). Open before any write.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let stage_fd = fs::File::open(&stage)?;
    step(Phase::Created)?;
    for &(skill, relative, bytes) in FILES {
        // The build-time manifest supplies relative paths in a new private tree.
        let file = stage.join(skill).join(relative);
        fs::create_dir_all(file.parent().context("Missing embedded skill directory")?)?;
        let mut options = fs::File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .write(true)
            .create_new(true)
            .open(file)?
            .write_all(bytes)?;
    }
    fs::write(stage.join(RECORD_FILE), TREE_VERSION.as_bytes())?;
    if existing {
        directories::preserve(live, &stage)?;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    rustix::fs::syncfs(&stage_fd)?;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    publication::flush(&stage)?;
    step(Phase::Staged)?;
    publication::publish(&stage, live, existing)?;
    step(Phase::Published)?;
    publication::recover(parent, &mut lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn upgrade_preserves_private_and_read_only_directories() -> Result<()> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempfile::tempdir()?;
        let live = tmp.path().join("bundled");
        let user = tmp.path().join("personal");
        fs::create_dir(&user)?;
        fs::write(user.join("notes"), "keep")?;
        symlink("absent", user.join("link"))?;
        install(&live)?;
        fs::write(live.join(RECORD_FILE), "stale")?;
        let nested = live.join("skill-creator/references");
        for (dir, mode) in [(&user, 0o500), (&nested, 0o550), (&live, 0o510)] {
            fs::set_permissions(dir, fs::Permissions::from_mode(mode))?;
        }
        install(&live)?;
        for (dir, mode) in [(&live, 0o510), (&nested, 0o550), (&user, 0o500)] {
            assert_eq!(fs::metadata(dir)?.permissions().mode() & 0o7777, mode);
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        assert_generation(&live)?;
        assert_eq!(fs::read(user.join("notes"))?, b"keep");
        assert_eq!(fs::read_link(user.join("link"))?, Path::new("absent"));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn upgrade_preserves_named_access_and_default_acls() -> Result<()> {
        use rustix::fs::{getxattr, setxattr, XattrFlags};
        let tmp = tempfile::tempdir()?;
        let live = tmp.path().join("bundled");
        install(&live)?;
        fs::write(live.join(RECORD_FILE), "stale")?;
        let nested = live.join("skill-creator/references");
        // Linux POSIX ACL xattr, version 2, with a named user and an explicit mask.
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, perms, id) in [
            (1u16, 5u16, u32::MAX),
            (2, 5, 65534),
            (4, 0, u32::MAX),
            (16, 5, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(perms.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        let attrs = ["system.posix_acl_access", "system.posix_acl_default"];
        for dir in [&live, &nested] {
            for attr in attrs {
                setxattr(dir, attr, &acl, XattrFlags::empty())?;
            }
        }
        install(&live)?;
        for dir in [&live, &nested] {
            for attr in attrs {
                let mut bytes = vec![0; acl.len()];
                assert_eq!(getxattr(dir, attr, bytes.as_mut_slice())?, acl.len());
                assert_eq!(bytes, acl);
            }
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    #[test]
    fn recovery_retires_an_interrupted_empty_stage() -> Result<()> {
        for stop in [Phase::Recorded, Phase::Created] {
            let tmp = tempfile::tempdir()?;
            let live = tmp.path().join("bundled");
            install_with(&live, |phase| {
                if phase == stop {
                    anyhow::bail!("interrupted");
                }
                Ok(())
            })
            .unwrap_err();
            let intent = fs::read(tmp.path().join(".bundled-install.lock"))?;
            let id = uuid::Uuid::from_slice(&intent)?;
            let stage = tmp.path().join(format!(".bundled-stage-{id}"));
            assert_eq!(stage.exists(), stop == Phase::Created);
            if stage.exists() {
                assert_eq!(fs::read_dir(&stage)?.count(), 0);
            }
            assert!(!live.exists());
            install(&live)?;
            assert_generation(&live)?;
            assert!(!stage.exists());
        }
        Ok(())
    }

    #[test]
    fn readers_skip_the_unpublished_stage() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("skills");
        let live = root.join("bundled");
        let manager = super::super::SkillsManager::with_path(root.clone());
        install_with(&live, |phase| {
            if phase == Phase::Staged {
                let skills = manager.scan_skills_dir(&root, super::super::SkillSource::User)?;
                assert!(skills.is_empty());
                let (commands, invalid) = super::super::discovery::discover_runtime_from(
                    temp.path(),
                    &temp.path().join("workspace"),
                );
                assert!(commands.is_empty() && invalid.is_empty());
            }
            Ok(())
        })
    }

    #[test]
    fn interrupted_publication_exposes_one_complete_generation_and_retries() -> Result<()> {
        for existing in [false, true] {
            for fail in [Phase::Staged, Phase::Published] {
                let temp = tempfile::tempdir()?;
                let live = temp.path().join("bundled");
                let user = temp.path().join("my-skill/SKILL.md");
                fs::create_dir(user.parent().unwrap())?;
                fs::write(&user, "user")?;
                if existing {
                    fs::create_dir_all(live.join("code-review"))?;
                    fs::write(live.join("code-review/SKILL.md"), "old")?;
                    fs::write(live.join("retired"), "retired")?;
                }
                let error = install_with(&live, |phase| {
                    anyhow::ensure!(phase != fail, "interrupted");
                    Ok(())
                })
                .unwrap_err();
                assert!(error.to_string().contains("interrupted"));
                if fail == Phase::Staged {
                    assert_eq!(live.exists(), existing);
                    assert!(!live.join(RECORD_FILE).exists());
                    if existing {
                        assert_eq!(fs::read(live.join("code-review/SKILL.md"))?, b"old");
                        assert!(live.join("retired").is_file());
                    }
                } else {
                    assert_generation(&live)?;
                }
                install(&live)?;
                assert_generation(&live)?;
                if existing {
                    let archive = fs::read_dir(temp.path())?
                        .filter_map(|e| e.ok())
                        .find(|e| {
                            e.file_name()
                                .to_string_lossy()
                                .starts_with(".bundled-retired-")
                        })
                        .expect("unowned content retained");
                    assert_eq!(fs::read(archive.path().join("retired"))?, b"retired");
                }
                assert_eq!(fs::read(&user)?, b"user");
                assert!(fs::read_dir(temp.path())?.all(|e| !e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".bundled-stage-")));
            }
        }
        Ok(())
    }

    fn assert_generation(live: &Path) -> Result<()> {
        assert_eq!(fs::read(live.join(RECORD_FILE))?, TREE_VERSION.as_bytes());
        for &(skill, relative, bytes) in FILES {
            assert_eq!(
                fs::read(live.join(skill).join(relative))?,
                bytes,
                "{skill}/{relative}"
            );
        }
        assert!(!live.join("retired").exists());
        Ok(())
    }

    #[test]
    fn matching_version_or_tree_digest_skips_installation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = tmp.path().join("bundled");
        install(&live)?;
        let file = live.join("code-review/SKILL.md");
        fs::remove_file(&file)?;
        for version in [
            TREE_VERSION.clone(),
            format!("older+{}", TREE_VERSION.rsplit_once('+').unwrap().1),
        ] {
            fs::write(live.join(RECORD_FILE), &version)?;
            install_with(&live, |_| anyhow::bail!("unexpected installation"))?;
            assert_eq!(fs::read_to_string(live.join(RECORD_FILE))?, version);
            assert!(!file.exists());
        }
        fs::write(live.join(RECORD_FILE), "stale")?;
        install(&live)?;
        assert_generation(&live)
    }
}
