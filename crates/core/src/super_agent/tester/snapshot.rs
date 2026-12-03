//! Non-Git test sources travel with the accepted patch, separately from the product snapshot.
use super::*;
use crate::super_agent::{isolation::SnapshotKind, review, TaskStore};
use std::{collections::BTreeMap, fs, io::Write};

pub(super) type Files = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    target: PathBuf,
    path: String,
    content: String,
    #[serde(default)]
    base64: bool,
}
pub(super) fn capture(
    store: &TaskStore,
    task: &TaskRecord,
    sources: Vec<Source>,
) -> Result<BTreeMap<PathBuf, Files>> {
    let mut targets = BTreeMap::<PathBuf, Vec<Source>>::new();
    for source in sources {
        targets
            .entry(source.target.clone())
            .or_default()
            .push(source);
    }
    let mut result = BTreeMap::new();
    for (id, sources) in targets {
        let target = task
            .non_git_targets
            .iter()
            .find(|n| n.path == id)
            .context("Use a snapshot target ID from this assignment")?;
        let manifest = review::verify_pinned_submission(store.data_dir(), task, target)?;
        // Track directories as well as leaves to reject case and file/directory aliases.
        let mut paths = BTreeMap::new();
        for entry in manifest.entries {
            let path = entry.path.replace(std::path::MAIN_SEPARATOR, "/");
            let key = path
                .split('/')
                .map(|s| s.trim_end_matches(['.', ' ']).to_lowercase())
                .collect::<Vec<_>>()
                .join("/");
            ensure!(
                paths
                    .insert(key, (path, entry.kind == SnapshotKind::Directory))
                    .is_none(),
                "Ambiguous pinned snapshot paths"
            );
        }
        let mut files = Files::new();
        for source in sources {
            ensure!(
                TestPathPolicy::default().permits(&source.path),
                "Use an allowed relative test file path"
            );
            let content = if source.base64 {
                use base64::Engine;
                ensure!(
                    fixture_path(&source.path),
                    "Use binary content only in a fixture directory"
                );
                base64::engine::general_purpose::STANDARD
                    .decode(source.content)
                    .context("Supply valid base64 fixture content")?
            } else {
                ensure!(
                    !source.content.contains('\0') || fixture_path(&source.path),
                    "Provide a text test source"
                );
                source.content.into_bytes()
            };
            ensure!(content.len() <= MAX_TEST_FILE_BYTES, "Test file too large");
            for end in source
                .path
                .match_indices('/')
                .map(|(end, _)| end)
                .chain([source.path.len()])
            {
                let prefix = &source.path[..end];
                let directory = end < source.path.len();
                if let Some((prior, was_directory)) =
                    paths.insert(prefix.to_ascii_lowercase(), (prefix.to_owned(), directory))
                {
                    ensure!(directory && was_directory && prior==prefix,"Use a new test path without replacing or redirecting a pinned input: {prefix}");
                }
            }
            let hash = digest(&content);
            store.write_artifact(&task.task_id, &format!("test-source-{hash}"), &content)?;
            files.insert(source.path, hash);
        }
        result.insert(id, files);
    }
    Ok(result)
}

fn bytes(root: &Path, task_id: &str, hash: &str) -> Result<Vec<u8>> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid snapshot test digest"
    );
    let data = fs::read(
        root.join("tasks/super-agent")
            .join(task_id)
            .join("artifacts")
            .join(format!("test-source-{hash}")),
    )?;
    ensure!(digest(&data) == hash, "Snapshot test source changed");
    Ok(data)
}

pub(super) fn verify(root: &Path, task_id: &str, files: &Files) -> Result<()> {
    for hash in files.values() {
        bytes(root, task_id, hash)?;
    }
    Ok(())
}

pub(super) fn materialize(root: &Path, task_id: &str, files: &Files, payload: &Path) -> Result<()> {
    for (name, hash) in files {
        ensure!(
            TestPathPolicy::default().permits(name),
            "Unsafe snapshot test path"
        );
        let data = bytes(root, task_id, hash)?;
        let mut directory = payload.to_owned();
        let mut parts = name.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(directory.join(part))
                    .context("Snapshot test collides with a pinned input")?
                    .write_all(&data)?;
                break;
            }
            directory.push(part);
            if directory.try_exists()? {
                ensure!(
                    directory.symlink_metadata()?.is_dir()
                        && directory.canonicalize()? == directory,
                    "Snapshot test directory redirected"
                );
            } else {
                fs::create_dir(&directory)?;
            }
        }
    }
    Ok(())
}
