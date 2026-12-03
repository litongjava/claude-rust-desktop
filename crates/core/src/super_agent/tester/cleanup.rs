//! Release only journaled private checkouts. Reports and host receipts remain in artifacts/.
use super::*;
use crate::db::session_store::TaskState;
use crate::super_agent::{launcher::LaunchOperation, model::TestedVersion, TaskStore};
use std::{collections::BTreeMap, fs};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Assets {
    // Paths relative to the task directory and the exact commits they must contain.
    checkouts: BTreeMap<PathBuf, String>,
    anchors: BTreeSet<String>,
    artifacts: BTreeMap<String, String>,
}

impl Assets {
    pub(crate) fn collect(store: &TaskStore, task: &TaskRecord, directory: &Path) -> Result<Self> {
        let mut assets = Self::default();
        if task.tester.session_id.is_none() {
            return Ok(assets);
        }
        let repo = &task.repositories[0];
        for (path, range) in promotion::promoted_checkouts(store, task, repo)? {
            ensure!(oid(&range.tip), "Invalid promoted Tester commit");
            assets
                .checkouts
                .insert(path.strip_prefix(directory)?.into(), range.tip.clone());
            if range.base != range.tip {
                assets.anchors.insert(range.tip);
            }
        }
        for (_, raw) in store
            .db()
            .task_state_rows(&format!("super-agent.launch-op.{}.tester.", task.task_id))?
        {
            let op: LaunchOperation = serde_json::from_str(&raw)?;
            let b: assignment::Assignment = store
                .db()
                .task_state(&format!("tester.turn.{}", op.job_id))?
                .context("Missing Tester assignment at cleanup")?;
            ensure!(
                b.scope.task == task.task_id
                    && Some(&b.session) == task.tester.session_id.as_ref()
                    && b.job.to_string() == op.job_id
                    && b.session == op.session_id,
                "Tester launch ownership changed"
            );
            if b.scope.turn != TesterTurn::Author {
                let [TestedVersion::Git {
                    repository_id,
                    tested_commit_sha,
                }] = b.scope.pins.as_slice()
                else {
                    anyhow::bail!("Expected a single pinned Tester repository")
                };
                ensure!(
                    repository_id == &repo.repository_id && oid(tested_commit_sha),
                    "Invalid Tester cleanup pin"
                );
                let workspace = PathBuf::from("tester-verify").join(b.scope.purpose()?);
                let path = workspace.join(digest(repository_id.as_bytes()));
                assets.checkouts.insert(path, tested_commit_sha.clone());
            }
        }
        ensure!(
            !assets.checkouts.is_empty(),
            "Restore the Tester checkout manifest before cleanup"
        );
        use crate::super_agent::store::TaskDatabase;
        assets.artifacts = store.db().task_read(|c| {
            let mut hashes = BTreeMap::new();
            let mut query = c.prepare("SELECT operation_id,payload_hash FROM deepseek_code_sa_operations WHERE task_id=?1 AND kind='tester.run'")?;
            for row in query.query_map([&task.task_id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
                let (op,hash)=row?;
                let id:uuid::Uuid = op.strip_prefix("tester.run.").context("Invalid Tester run identity")?.parse()?;
                let name=format!("test-{id}.json");
                let raw=fs::read(directory.join("artifacts").join(&name))?;
                ensure!(digest(&raw)==hash,"Restore damaged Tester receipt {id}");
                let receipt:RunReceipt=serde_json::from_slice(&raw)?;
                let log=format!("test-{id}.log");
                ensure!(receipt.id==id && receipt.task_id==task.task_id && receipt.log_path==directory.join("artifacts").join(&log),"Foreign Tester log path");
                hashes.insert(log,receipt.log_sha256);
                hashes.insert(name,hash);
            }
            Ok(hashes)
        })?;
        Ok(assets)
    }

    fn verify_artifacts(&self, dir: &Path) -> Result<()> {
        for (name, expected) in &self.artifacts {
            let path = dir.join("artifacts").join(name);
            ensure!(
                path.symlink_metadata()?.is_file()
                    && crate::super_agent::isolation::hash_file(&path)? == *expected,
                "Restore the archived Tester evidence {name} before cleanup"
            );
        }
        Ok(())
    }

    pub(crate) fn remove(
        &self,
        store: &TaskStore,
        task: &TaskRecord,
        dir: &Path,
        hook: &mut dyn FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        if self.checkouts.is_empty() {
            return Ok(());
        }
        let repo = &task.repositories[0];
        ensure!(
            dir.canonicalize()?
                == store
                    .data_dir()
                    .canonicalize()?
                    .join("tasks/super-agent")
                    .join(&task.task_id),
            "Tester asset directory redirected"
        );
        self.verify_artifacts(dir)?;
        let mut parents = BTreeSet::new();
        for path in self.checkouts.keys() {
            parents.extend(
                path.ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_owned),
            );
        }
        // Verify the complete set before touching the first asset. Unknown entries remain for inspection.
        let mut fences = Vec::new();
        for parent in &parents {
            let root = dir.join(parent);
            if !root.try_exists()? {
                continue;
            }
            ensure!(
                root.symlink_metadata()?.is_dir()
                    && root.canonicalize()? == dir.canonicalize()?.join(parent),
                "Tester workspace redirected"
            );
            fences.push(crate::super_agent::HeldFileLock(
                store.db().hold_worktree_removal(&root)?,
            ));
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                let rel = parent.join(entry.file_name());
                if entry.file_name() == "checkouts.json" {
                    ensure!(
                        entry.file_type()?.is_file(),
                        "Tester checkout map redirected"
                    );
                    let map: BTreeMap<String, PathBuf> =
                        serde_json::from_slice(&fs::read(entry.path())?)?;
                    let path = map
                        .get(&repo.repository_id)
                        .context("Missing Tester checkout in map")?;
                    let leaf = path.file_name().context("Missing Tester checkout name")?;
                    ensure!(
                        map.len() == 1
                            && path
                                .parent()
                                .context("Missing Tester checkout parent")?
                                .canonicalize()?
                                == root.canonicalize()?
                            && self.checkouts.contains_key(&parent.join(leaf)),
                        "Foreign Tester checkout map"
                    );
                } else {
                    ensure!(
                        parents.contains(&rel) || self.checkouts.contains_key(&rel),
                        "Preserve unowned Tester workspace entry {}",
                        entry.path().display()
                    );
                }
            }
        }
        for (rel, tip) in &self.checkouts {
            let path = dir.join(rel);
            if !path.try_exists()? {
                ensure!(
                    store
                        .db()
                        .task_state::<bool>(&removal_key(task, rel))?
                        .is_some(),
                    "Tester checkout missing without removal intent"
                );
                continue;
            }
            fences.push(crate::super_agent::HeldFileLock(
                store.db().hold_worktree_removal(&path)?,
            ));
            verify_checkout(&path, tip, &repo.task_branch)?;
        }
        for tip in &self.anchors {
            let reference = format!("refs/deepseek-code/tester/{}/{tip}", task.task_id);
            let actual = git(
                &repo.repo_root,
                &[
                    "for-each-ref",
                    "--format=%(objectname) %(symref)",
                    &reference,
                ],
            )?;
            ensure!(
                actual.is_empty() || actual.trim() == tip,
                "Tester promotion ref changed"
            );
        }
        for (rel, tip) in &self.checkouts {
            let path = dir.join(rel);
            let key = removal_key(task, rel);
            if !path.try_exists()? {
                store.db().save_task_state(&key, &true)?;
                continue;
            }
            ensure!(
                store.db().task_state::<bool>(&key)? != Some(true),
                "Removed Tester checkout was recreated"
            );
            store.db().reserve_task_state(&key, false)?;
            hook("before-tester-remove")?;
            self.verify_artifacts(dir)?;
            verify_checkout(&path, tip, &repo.task_branch)?;
            fs::remove_dir_all(&path)?;
            hook("after-tester-remove")?;
            store.db().save_task_state(&key, &true)?;
        }
        for parent in parents.iter().rev() {
            let path = dir.join(parent);
            if !path.try_exists()? {
                continue;
            }
            let map = path.join("checkouts.json");
            if map.try_exists()? {
                fs::remove_file(map)?;
            }
            fs::remove_dir(path)?;
        }
        for tip in &self.anchors {
            let reference = format!("refs/deepseek-code/tester/{}/{tip}", task.task_id);
            if !git(
                &repo.repo_root,
                &["for-each-ref", "--format=%(objectname)", &reference],
            )?
            .is_empty()
            {
                git(
                    &repo.repo_root,
                    &["update-ref", "--no-deref", "-d", &reference, tip],
                )?;
            }
        }
        Ok(())
    }
}
fn removal_key(task: &TaskRecord, path: &Path) -> String {
    format!(
        "tester.cleanup.{}.{}",
        task.task_id,
        digest(path.as_os_str().as_encoded_bytes())
    )
}
fn verify_checkout(path: &Path, tip: &str, branch: &str) -> Result<()> {
    private_checkout(path)?;
    clean(path)?;
    ensure!(
        git(path, &["rev-parse", "HEAD"])? == tip,
        "Tester checkout has unarchived commits"
    );
    let refs = git(path, &["for-each-ref", "--format=%(refname) %(objectname)"])?;
    ensure!(
        refs.is_empty() || refs == format!("refs/heads/{branch} {tip}"),
        "Tester checkout contains additional refs"
    );
    Ok(())
}
