//! Test-only executable fixtures. Never open their inode for writing in the
//! multithreaded test process: an unrelated fork can retain that writer even
//! after close (and rename), causing exec to fail with ETXTBSY. Only a dedicated
//! child opens the destination; waiting for it also waits for its writer to close.
#![allow(dead_code)]

#[cfg(unix)]
use std::process::{Command, Stdio};
use std::{io, path::Path};

pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        let mut child = Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\"", "fixture-writer"])
            .arg(path.as_ref())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().expect("piped fixture input");
        let written = input.write_all(contents.as_ref());
        drop(input);
        // Reap the child even if writing to its pipe failed.
        let output = child.wait_with_output()?;
        written?;
        check(output)?;
        Ok(())
    }
    #[cfg(not(unix))]
    std::fs::write(path, contents)
}

pub fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let metadata = std::fs::metadata(from.as_ref())?;
        let output = Command::new("/bin/sh")
            .args(["-c", "cat < \"$1\" > \"$2\"", "fixture-copy"])
            .arg(from.as_ref())
            .arg(to.as_ref())
            .stdin(Stdio::null())
            .output()?;
        check(output)?;
        std::fs::set_permissions(to, metadata.permissions())?;
        Ok(metadata.len())
    }
    #[cfg(not(unix))]
    std::fs::copy(from, to)
}

#[cfg(unix)]
fn check(output: std::process::Output) -> io::Result<()> {
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "fixture writer exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}
