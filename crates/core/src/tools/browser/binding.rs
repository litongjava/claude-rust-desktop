use super::Backend;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Serialize, Deserialize)]
struct Binding {
    base: String,
    id: i64,
}

pub(super) fn number(v: &Value) -> Result<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| *n > 0)
        .context("Expected a positive numeric dsb task ID")
}

pub(super) fn bind(
    root: &Path,
    session: &str,
    backend: &Backend,
    explicit: Option<&Value>,
    starts: bool,
) -> Result<i64> {
    ensure!(!session.is_empty(), "Browser requires a session");
    let requested = explicit.map(number).transpose()?;
    if let (Some(host), Some(id)) = (backend.host_task, requested) {
        ensure!(id == host, "task_id conflicts with DSB_TASK_ID");
    }
    let requested = backend.host_task.or(requested);
    let directory = crate::data_layout::DataLayout::from_root(root).state_dir("browser-bindings");
    let path = directory.join(format!("{:x}.json", Sha256::digest(session.as_bytes())));
    let read = |bytes: &[u8]| -> Result<i64> {
        let bound: Binding =
            serde_json::from_slice(bytes).context("Invalid saved Browser binding")?;
        ensure!(
            bound.base == backend.base,
            "This session is bound to a different dsb endpoint"
        );
        ensure!(
            bound.id > 0 && requested.is_none_or(|id| id == bound.id),
            "This session is already bound to dsb task {}",
            bound.id
        );
        Ok(bound.id)
    };
    match fs::read(&path) {
        Ok(bytes) => return read(&bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    ensure!(
        requested.is_some() || starts,
        "No bound browser. Call start or specify your owned task_id"
    );
    // Stay inside the exact integer range of JS (ToolScript / provider clients).
    let id = requested
        .unwrap_or_else(|| ((uuid::Uuid::new_v4().as_u128() & ((1 << 52) - 1)) + 1) as i64);
    fs::create_dir_all(&directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(
        &mut file,
        &Binding {
            base: backend.base.clone(),
            id,
        },
    )?;
    match file.persist_noclobber(&path) {
        Ok(_) => Ok(id),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => read(&fs::read(path)?),
        Err(e) => Err(e.into()),
    }
}
