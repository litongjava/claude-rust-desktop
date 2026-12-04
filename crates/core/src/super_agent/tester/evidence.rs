use super::*;
use crate::tools::bash_process::ShellObserver;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufReader, BufWriter, Seek, Write},
    sync::Mutex,
};
use tokio::sync::oneshot;

pub(super) struct Observer {
    output_dir: PathBuf,
    streams: Mutex<io::Result<[fs::File; 2]>>,
    done: Mutex<Option<oneshot::Sender<Value>>>,
}
impl Observer {
    pub fn new(dir: PathBuf) -> Result<(Self, oneshot::Receiver<Value>)> {
        fs::create_dir(&dir)?;
        let (tx, rx) = oneshot::channel();
        Ok((
            Self {
                output_dir: dir,
                streams: Mutex::new(Ok([tempfile::tempfile()?, tempfile::tempfile()?])),
                done: Mutex::new(Some(tx)),
            },
            rx,
        ))
    }
    pub fn write_log(&self, file: &mut fs::File) -> io::Result<()> {
        let mut streams = self.streams.lock().unwrap();
        let mut out = BufWriter::new(file);
        let mut line = Vec::new();
        for stream in streams
            .as_mut()
            .map_err(|e| io::Error::other(e.to_string()))?
        {
            stream.rewind()?;
            let mut reader = BufReader::new(stream);
            while reader.read_until(b'\n', &mut line)? != 0 {
                let text = super::super::review::redact_text(&String::from_utf8_lossy(&line));
                out.write_all(text.as_bytes())?;
                if !line.ends_with(b"\n") {
                    out.write_all(b"\n")?;
                }
                line.clear();
            }
        }
        out.flush()
    }
}
impl ShellObserver for Observer {
    fn output_dir(&self) -> &Path {
        &self.output_dir
    }
    fn bytes(&self, stderr: bool, bytes: &[u8]) {
        let mut streams = self.streams.lock().unwrap();
        if let Ok(files) = streams.as_mut() {
            if let Err(error) = files[usize::from(stderr)].write_all(bytes) {
                *streams = Err(error);
            }
        }
    }
    fn finished(&self, result: &Value) {
        if let Some(done) = self.done.lock().unwrap().take() {
            let _ = done.send(result.clone());
        }
    }
}

/// Hash the working bytes for the host-enumerated pinned paths. Ignore new
/// build products, but never trust a post-command Git index or a rewritten manifest.
#[derive(PartialEq, Eq)]
pub(super) struct InputFiles {
    root: PathBuf,
    entries: BTreeMap<PathBuf, (u32, Vec<u8>)>,
}
impl InputFiles {
    pub fn capture(root: &Path, paths: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let root = root.canonicalize()?;
        let entries = paths
            .into_iter()
            .map(|path| Ok((path.clone(), file_identity(&root, &path)?)))
            .collect::<Result<_>>()?;
        Ok(Self { root, entries })
    }
    pub fn verify(&self) -> Result<()> {
        ensure!(
            self.root.canonicalize()? == self.root,
            "Pinned checkout moved"
        );
        for (rel, expected) in &self.entries {
            ensure!(
                &file_identity(&self.root, rel)? == expected,
                "Pinned input changed: {}",
                rel.display()
            );
        }
        Ok(())
    }
}

fn file_identity(root: &Path, rel: &Path) -> Result<(u32, Vec<u8>)> {
    ensure!(
        rel.components()
            .all(|p| matches!(p, std::path::Component::Normal(_))),
        "Unsafe input path"
    );
    let file = root.join(rel);
    ensure!(
        file.parent().context("Missing parent")?.canonicalize()? == file.parent().unwrap(),
        "Pinned input parent redirected"
    );
    let metadata = file.symlink_metadata()?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::MetadataExt;
        metadata.mode()
    };
    #[cfg(not(unix))]
    let mode = u32::from(metadata.permissions().readonly());
    let mut hash = Sha256::new();
    if metadata.is_file() {
        hash.update(b"file");
        std::io::copy(&mut fs::File::open(file)?, &mut hash)?;
    } else if metadata.is_symlink() {
        ensure!(
            file.canonicalize()?.starts_with(root),
            "Pinned symlink escapes checkout"
        );
        hash.update(b"link");
        hash.update(fs::read_link(file)?.as_os_str().as_encoded_bytes());
    } else {
        ensure!(metadata.is_dir(), "Unsupported pinned input");
        hash.update(b"directory");
    }
    Ok((mode, hash.finalize().to_vec()))
}
