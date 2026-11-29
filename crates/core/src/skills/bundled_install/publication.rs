//! The lock names the private sibling directory until publication is durable.
//! Recovery also runs when the live record already matches (e.g. death after rename).
use anyhow::{ensure, Result};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use walkdir::WalkDir;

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
    pending(path)?;
    let file = options.open(path)?;
    ensure!(file.metadata()?.is_file(), "Invalid bundled install lock");
    file.lock()?;
    Ok(file)
}

pub(super) fn record_stage(parent: &Path, lock: &mut File) -> Result<PathBuf> {
    use std::io::Seek;
    let id = Uuid::new_v4();
    let stage = parent.join(format!(".bundled-stage-{id}"));
    match fs::symlink_metadata(&stage) {
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Ok(_) => anyhow::bail!("Bundled stage already exists"),
        Err(e) => return Err(e.into()),
    }
    lock.rewind()?;
    lock.write_all(id.as_bytes())?;
    Ok(stage)
}

pub(super) fn create_stage(stage: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    Ok(builder.create(stage)?)
}

pub(super) fn recover(parent: &Path, lock: &mut File) -> Result<()> {
    use std::io::Seek;
    lock.rewind()?;
    if lock.metadata()?.len() == 0 {
        return Ok(());
    }
    // A partial intent precedes stage creation.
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
    if stage.try_exists()? {
        #[cfg(unix)]
        let parent_device = std::os::unix::fs::MetadataExt::dev(&fs::metadata(parent)?);
        // A retired tree can contain links or mounted directories. Only remove
        // entries on this filesystem; never descend into another mount.
        for entry in WalkDir::new(&stage).follow_root_links(false) {
            let entry = entry?;
            #[cfg(any(target_os = "linux", target_os = "android"))]
            check_mount(entry.path())?;
            if entry.file_type().is_dir() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt};
                    let meta = entry.metadata()?;
                    ensure!(meta.dev() == parent_device, "Mounted bundled directory");
                    let mode = meta.mode();
                    if mode & 0o700 != 0o700 {
                        fs::set_permissions(
                            entry.path(),
                            fs::Permissions::from_mode(mode | 0o700),
                        )?;
                    }
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    ensure!(
                        entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
                        "Mounted bundled directory"
                    );
                }
            }
        }
        fs::remove_dir_all(&stage)?;
    }
    lock.set_len(0)?;
    Ok(())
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
