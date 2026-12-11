//! Per-call recovery files, independent of the head/tail capture and managed task logs.
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tempfile::NamedTempFile;

pub(crate) const DISK_CAP: usize = 64 * 1024 * 1024;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedStream {
    pub(crate) file: String,
    pub(crate) bytes: usize,
    pub(crate) capped: bool,
}

struct Stream {
    directory: PathBuf,
    cap: usize,
    total: usize,
    prefix: Vec<u8>,
    file: Option<NamedTempFile>,
}

impl Stream {
    fn open(&mut self) -> io::Result<&mut NamedTempFile> {
        if self.file.is_none() {
            std::fs::create_dir_all(&self.directory)?;
            let mut file = tempfile::Builder::new()
                .prefix("bash-")
                .suffix(".txt")
                .tempfile_in(&self.directory)?;
            file.write_all(&self.prefix)?;
            self.prefix.clear();
            self.file = Some(file);
        }
        Ok(self.file.as_mut().unwrap())
    }

    fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        let keep = bytes.len().min(self.cap.saturating_sub(self.total));
        self.total = self.total.saturating_add(bytes.len());
        if keep != 0 {
            // An ordinary uncut result never needs a temporary file.
            if self.file.is_none()
                && self.prefix.len() + keep <= crate::performance::MODEL_TOOL_OUTPUT_BYTES
            {
                self.prefix.extend_from_slice(&bytes[..keep]);
            } else {
                self.open()?.write_all(&bytes[..keep])?;
            }
        }
        Ok(())
    }

    fn save(mut self) -> io::Result<SavedStream> {
        self.open()?;
        let (_, path) = self.file.unwrap().keep()?;
        Ok(SavedStream {
            file: path.file_name().unwrap().to_str().unwrap().to_owned(),
            bytes: self.total.min(self.cap),
            capped: self.total > self.cap,
        })
    }
}

type Slot = Mutex<Option<Stream>>;

// Pipe readers can outlive the foreground call on promotion. They must not
// keep its temporary files alive or continue spooling once it returns.
#[derive(Clone, Default)]
pub(super) struct Writer(Weak<Slot>);

impl Writer {
    pub(super) fn push(&self, bytes: &[u8]) {
        if let Some(slot) = self.0.upgrade() {
            let mut slot = slot.lock().unwrap();
            if let Some(Err(error)) = slot.as_mut().map(|s| s.push(bytes)) {
                tracing::warn!(%error, "Could not spool Bash output");
                *slot = None;
            }
        }
    }
}

tokio::task_local! { static WRITERS: [Writer; 2]; }

pub(super) fn writers() -> [Writer; 2] {
    WRITERS.try_with(Clone::clone).unwrap_or_default()
}

pub(super) fn inherit<F: std::future::Future>(
    future: F,
) -> impl std::future::Future<Output = F::Output> {
    WRITERS.scope(writers(), future)
}

pub(crate) struct Pending([Arc<Slot>; 2]);

impl Pending {
    pub(crate) fn new(root: &Path, cap: usize) -> Self {
        Self(std::array::from_fn(|_| {
            Arc::new(Mutex::new(Some(Stream {
                directory: root.join("cache/tool-outputs"),
                cap,
                total: 0,
                prefix: Vec::new(),
                file: None,
            })))
        }))
    }

    pub(crate) async fn scope<F: std::future::Future>(&self, future: F) -> F::Output {
        WRITERS
            .scope(self.0.each_ref().map(|s| Writer(Arc::downgrade(s))), future)
            .await
    }

    pub(crate) fn save(self) -> [Option<SavedStream>; 2] {
        self.0.map(|slot| {
            let stream = slot.lock().unwrap().take().filter(|s| s.total > 0)?;
            stream
                .save()
                .inspect_err(|e| tracing::warn!(%e, "Could not save Bash output"))
                .ok()
        })
    }
}
