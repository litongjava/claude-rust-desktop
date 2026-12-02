//! Direct Markdown: neither the profile nor its optional detail files use a catalog.
use super::{
    hash, invalid, memory_filename, scoped_directory, ExpectedVersion, MemoryFileError, Result,
    MAX_FILE_BYTES,
};
use std::path::{Path, PathBuf};

const MAX_CHARS: usize = 2000;
const MAX_LINES: usize = 200;
const MAIN: &str = "MEMORY.md";

pub(crate) fn profile_path(root: &Path) -> PathBuf {
    crate::data_layout::DataLayout::from_root(root).profile_memory()
}

fn limit(name: &str) -> Result<usize> {
    if name == MAIN {
        Ok(MAX_CHARS * 4)
    } else {
        memory_filename(name)?;
        Ok(MAX_FILE_BYTES)
    }
}

fn validate(name: &str, text: &str) -> Result<()> {
    if name == MAIN && (text.chars().count() > MAX_CHARS || text.lines().count() > MAX_LINES) {
        return Err(invalid("Profile MEMORY.md allows at most 200 lines and 2000 Unicode characters, including references"));
    }
    if text.len() > limit(name)? {
        return Err(invalid("Profile file exceeds byte limit"));
    }
    Ok(())
}

pub(crate) fn read(root: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let limit = limit(name)?;
    let path = profile_path(root);
    let directory = match scoped_directory(root, path.parent().unwrap(), true) {
        Err(MemoryFileError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let bytes = directory.read(name, limit)?;
    if let Some(bytes) = &bytes {
        validate(
            name,
            std::str::from_utf8(bytes).map_err(|_| invalid("Profile is not UTF-8"))?,
        )?;
    }
    Ok(bytes)
}

pub(crate) fn read_profile(root: &Path) -> anyhow::Result<String> {
    Ok(String::from_utf8(read(root, MAIN)?.unwrap_or_default())?)
}

pub(crate) fn write(
    root: &Path,
    name: &str,
    text: &str,
    expected: ExpectedVersion,
) -> Result<String> {
    validate(name, text)?;
    let path = profile_path(root);
    let directory = scoped_directory(root, path.parent().unwrap(), false)?;
    let lock = directory.lock_file(false)?;
    crate::fs::try_lock_file(&lock).map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => MemoryFileError::Busy,
        std::fs::TryLockError::Error(e) => e.into(),
    })?;
    let result = (|| {
        directory.verify_file("lock", &lock)?;
        let before = directory.read(name, limit(name)?)?;
        expected.check(name, before.as_deref())?;
        directory.atomic_write(name, text.as_bytes())?;
        Ok(hash(text.as_bytes()))
    })();
    crate::fs::unlock_file(&lock)?;
    result
}
