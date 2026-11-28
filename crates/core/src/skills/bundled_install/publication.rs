//! The lock names the private sibling directory until publication is durable.
//! Recovery also runs when the live record already matches (e.g. death after rename).
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use walkdir::WalkDir;

mod directories;

pub(super) fn pending(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(meta.is_file(), "Invalid bundled install lock");
            Ok(meta.len() != 0)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn lock(path: &Path) -> Result<File> {
    let mut options = File::options();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    ensure!(super::safe_component(path), "Invalid bundled install lock");
    let file = options.open(path)?;
    ensure!(file.metadata()?.is_file(), "Invalid bundled install lock");
    file.lock()?;
    Ok(file)
}

pub(super) fn begin(parent: &Path, template: Option<&Path>, lock: &mut File) -> Result<PathBuf> {
    use std::io::Seek;
    let id = Uuid::new_v4();
    let stage = parent.join(format!(".bundled-stage-{id}"));
    directories::create(&stage, template)?;
    lock.rewind()?;
    if let Err(error) = lock.write_all(id.as_bytes()) {
        fs::remove_dir(&stage)?;
        return Err(error.into());
    }
    Ok(stage)
}

pub(super) fn recover(parent: &Path, lock: &mut File) -> Result<()> {
    use std::io::Seek;
    lock.rewind()?;
    if lock.metadata()?.len() == 0 {
        return Ok(());
    }
    // A short intent can only describe an empty, unpublished scratch directory.
    if lock.metadata()?.len() < 16 {
        lock.set_len(0)?;
        return Ok(());
    }
    let mut id = [0; 16];
    lock.read_exact(&mut id)?;
    ensure!(
        lock.metadata()?.len() == 16,
        "Invalid bundled install transaction"
    );
    let stage = parent.join(format!(".bundled-stage-{}", Uuid::from_bytes(id)));
    // After a swap this name holds the previous tree. Finish the namespace
    // barrier before removing it, including on retry after a failed fsync.
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    match fs::remove_dir_all(&stage) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        #[cfg(unix)]
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            use std::os::unix::fs::PermissionsExt;
            // A retained user directory may be read-only. Its old directory
            // inode is private after the swap; its linked files are still live.
            for entry in WalkDir::new(&stage).follow_root_links(false) {
                let entry = entry?;
                if entry.file_type().is_dir() {
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    check_mount(entry.path())?;
                    let permissions = entry.metadata()?.permissions();
                    let mode = permissions.mode();
                    if mode & 0o700 != 0o700 {
                        fs::set_permissions(
                            entry.path(),
                            fs::Permissions::from_mode(mode | 0o700),
                        )?;
                    }
                }
            }
            fs::remove_dir_all(&stage)?;
        }
        Err(e) => return Err(e.into()),
    }
    lock.set_len(0)?;
    Ok(())
}

/// An editor can replace a file while an upgrade is preparing its private copy.
/// Check both file stamps and directory stamps (adds, removals and renames)
/// immediately before exchanging the trees. Manager edits also hold our lock.
pub(super) struct Snapshot(Vec<(PathBuf, fs::Metadata)>);

impl Snapshot {
    pub(super) fn verify(&self) -> Result<()> {
        for (path, before) in &self.0 {
            let now = fs::symlink_metadata(path)?;
            ensure!(
                now.file_type() == before.file_type()
                    && now.len() == before.len()
                    && now.modified()? == before.modified()?,
                "Bundled skill entry changed during installation: {}",
                path.display()
            );
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn check_mount(path: &Path) -> Result<()> {
    use rustix::fs::{statx, AtFlags, StatxAttributes, StatxFlags, CWD};
    let st = statx(
        CWD,
        path,
        AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::BASIC_STATS,
    )?;
    ensure!(
        !st.stx_attributes.contains(StatxAttributes::MOUNT_ROOT),
        "Cannot replace a mounted bundled skill entry: {}",
        path.display()
    );
    Ok(())
}

/// Link retained inodes, including symlinks, without following them. All edits
/// in the private tree unlink or replace a name, never modify a linked inode.
pub(super) fn snapshot(live: &Path, stage: &Path) -> Result<Snapshot> {
    let mut stamps = Vec::new();
    for entry in WalkDir::new(live).follow_root_links(false) {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(path)?;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        check_mount(path)?;
        #[cfg(unix)]
        if entry.file_type().is_dir() {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.dev() == fs::metadata(path.parent().unwrap())?.dev(),
                "Cannot replace mounted directory {}",
                path.display()
            );
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            ensure!(
                meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
                "Cannot safely stage reparse point {}",
                path.display()
            );
        }
        let to = stage.join(path.strip_prefix(live)?);
        if entry.file_type().is_dir() {
            if path != live {
                directories::create(&to, Some(path))?;
            }
        } else {
            fs::hard_link(path, &to)
                .with_context(|| format!("Preserving bundled skill entry {}", path.display()))?;
        }
        stamps.push((path.to_owned(), meta));
    }
    for (path, meta) in stamps.iter().rev().filter(|(_, m)| m.is_dir()) {
        directories::finish(path, &stage.join(path.strip_prefix(live)?), meta)?;
    }
    Ok(Snapshot(stamps))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn flush(stage: &Path) -> Result<()> {
    rustix::fs::syncfs(File::open(stage)?)?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn flush(stage: &Path) -> Result<()> {
    for entry in WalkDir::new(stage).contents_first(true) {
        let entry = entry?;
        #[cfg(windows)]
        if entry.file_type().is_file() {
            File::options().write(true).open(entry.path())?.sync_all()?;
        }
        #[cfg(unix)]
        if entry.file_type().is_file() || entry.file_type().is_dir() {
            File::open(entry.path())?.sync_all()?;
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn publish(stage: &Path, live: &Path, existing: bool) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        let mode = if existing {
            RenameFlags::EXCHANGE
        } else {
            RenameFlags::NOREPLACE
        };
        renameat_with(CWD, stage, CWD, live, mode)?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    {
        ensure!(!existing, "This filesystem lacks atomic directory exchange");
        Ok(fs::rename(stage, live)?)
    }
}

#[cfg(windows)]
pub(super) fn publish(stage: &Path, live: &Path, existing: bool) -> Result<()> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CommitTransaction, CreateTransaction, MoveFileExW, MoveFileTransactedW,
        MOVEFILE_WRITE_THROUGH,
    };
    let source = HSTRING::from(stage);
    let destination = HSTRING::from(live);
    if !existing {
        unsafe { MoveFileExW(&source, &destination, MOVEFILE_WRITE_THROUGH)? };
        return Ok(());
    }
    // Windows has no directory exchange flag. Commit all three moves
    // together. Closing an uncommitted transaction rolls the moves back.
    let previous = HSTRING::from(stage.with_extension("previous").as_path());
    let transaction = unsafe {
        CreateTransaction(
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            PCWSTR::null(),
        )?
    };
    let result = (|| unsafe {
        MoveFileTransactedW(
            &destination,
            &previous,
            None,
            None,
            MOVEFILE_WRITE_THROUGH,
            transaction,
        )?;
        MoveFileTransactedW(
            &source,
            &destination,
            None,
            None,
            MOVEFILE_WRITE_THROUGH,
            transaction,
        )?;
        MoveFileTransactedW(
            &previous,
            &source,
            None,
            None,
            MOVEFILE_WRITE_THROUGH,
            transaction,
        )?;
        CommitTransaction(transaction)
    })();
    unsafe { CloseHandle(transaction)? };
    Ok(result?)
}
