use super::*;
use crate::db::session_store::{SessionDb, TaskState};
use crate::super_agent::{MemberRole, TaskStore};
use anyhow::bail;
use std::{collections::BTreeMap, fs, io::Write};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Author {
    task: String,
    spec: u32,
    round: u32,
    repo: String,
    base: String,
    coder: String,
    tester: String,
    job: uuid::Uuid,
    policy: TestPathPolicy,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestPatch {
    pub repository_id: String,
    pub tip: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Intent {
    author: Author,
    range: ValidatedRange,
}
fn author_key(task: &TaskRecord, repo: &str) -> String {
    format!(
        "tester.author.{}.{}.{}.{}",
        task.task_id,
        task.spec_version,
        task.review_round,
        digest(repo.as_bytes())
    )
}
fn checkout(store: &TaskStore, author: &Author) -> Result<PathBuf> {
    Ok(store
        .data_dir()
        .join("tasks/super-agent")
        .join(&author.task)
        .join("tester-author")
        .join(digest(&serde_json::to_vec(author)?)))
}
pub(super) fn member(store: &TaskStore, task: &TaskRecord, role: MemberRole) -> Result<SessionDb> {
    let id = task
        .member(role)
        .session_id
        .as_deref()
        .context("Missing task member")?;
    let incarnation = store.db().recorded_task_member(&task.task_id, role, id)?;
    ensure!(
        crate::super_agent::role::membership(store.db(), id)? == Some((task.task_id.clone(), role)),
        "Stale task member"
    );
    store.db().open_recorded(id, &incarnation)
}
pub fn prepare_test_checkout(
    store: &TaskStore,
    task_id: &str,
    repo_id: &str,
    job: uuid::Uuid,
    policy: &TestPathPolicy,
) -> Result<PathBuf> {
    let task = store.get_task(task_id)?.context("Unknown task")?;
    let repo = task
        .repositories
        .iter()
        .find(|r| r.repository_id == repo_id)
        .context("Unknown repository")?;
    managed_checkout(&task, repo)?;
    ensure!(
        policy.additional_paths.iter().all(|p| policy.permits(p)),
        "Invalid additional test path"
    );
    let base = repo
        .submitted_commit
        .as_ref()
        .context("Missing submitted commit")?;
    ensure!(
        integration::resolve_ref(repo, &format!("refs/heads/{}", repo.task_branch))? == *base,
        "Task branch differs from submission"
    );
    let author = Author {
        task: task_id.into(),
        spec: task.spec_version,
        round: task.review_round,
        repo: repo_id.into(),
        base: base.clone(),
        coder: member(store, &task, MemberRole::Coder)?
            .incarnation()
            .into(),
        tester: member(store, &task, MemberRole::Tester)?
            .incarnation()
            .into(),
        job,
        policy: policy.clone(),
    };
    let reserved = store
        .db()
        .reserve_task_state(&author_key(&task, repo_id), author.clone())?;
    ensure!(reserved == author, "Conflicting authoring reservation");
    let dest = checkout(store, &author)?;
    if !dest.try_exists()? {
        let parent = dest.parent().context("Missing author directory")?;
        fs::create_dir_all(parent)?;
        let temp = tempfile::tempdir_in(parent)?;
        let prepared = temp.path().join("checkout");
        isolated_checkout(
            &repo.worktree_path,
            &prepared,
            base,
            Some(&repo.task_branch),
        )?;
        if let Err(e) = fs::rename(prepared, &dest) {
            if !dest.is_dir() {
                return Err(e.into());
            }
        }
    }
    private_checkout(&dest)?;
    Ok(dest)
}

/// Import each verified range before publishing its intent. All Git effects after
/// that point can be reconciled using objects already in the task repository.
pub fn promote_test_range(store: &TaskStore, task_id: &str, patches: &[TestPatch]) -> Result<()> {
    promote(store, task_id, patches, |_, _| Ok(()))
}
pub(super) fn promote(
    store: &TaskStore,
    task_id: &str,
    patches: &[TestPatch],
    mut checkpoint: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    let task = store.get_task(task_id)?.context("Unknown task")?;
    let coder = member(store, &task, MemberRole::Coder)?;
    let tester = member(store, &task, MemberRole::Tester)?;
    let _coder = coder.acquire_execution()?;
    let _tester = store
        .db()
        .hold_stopped_execution(tester.id(), tester.incarnation())?;
    let _tester_identity = tester.hold_incarnation()?;
    let current = store.get_task(task_id)?.context("Unknown task")?;
    ensure!(
        !current.status.is_terminal() && current.candidate_generation == task.candidate_generation,
        "Resume promotion against the current open candidate"
    );
    let tips: BTreeMap<_, _> = patches.iter().map(|p| (&p.repository_id, &p.tip)).collect();
    ensure!(
        tips.len() == patches.len() && tips.len() == task.repositories.len() && !tips.is_empty(),
        "Expected one range per task repository"
    );
    let key = format!(
        "tester.promotion.{task_id}.{}.{}",
        task.spec_version, task.review_round
    );
    let prior: Option<Vec<Intent>> = store.db().task_state(&key)?;
    let mut intents = Vec::new();
    for repo in &task.repositories {
        managed_checkout(&task, repo)?;
        let tip = *tips
            .get(&repo.repository_id)
            .context("Missing repository range")?;
        let author: Author = store
            .db()
            .task_state(&author_key(&task, &repo.repository_id))?
            .context("Missing author reservation")?;
        ensure!(
            author.coder == coder.incarnation() && author.tester == tester.incarnation(),
            "Authoring membership changed"
        );
        ensure!(
            [Some(&author.base), Some(tip)].contains(&repo.submitted_commit.as_ref()),
            "Candidate changed since authoring"
        );
        let intent = if let Some(prior) = &prior {
            let saved = prior
                .iter()
                .find(|i| i.author.repo == repo.repository_id)
                .context("Promotion set changed")?;
            ensure!(
                saved.author == author && saved.range.tip == *tip,
                "Conflicting promotion"
            );
            saved.clone()
        } else {
            ensure!(
                repo.submitted_commit.as_ref() == Some(&author.base)
                    && branch_at(&repo.worktree_path, &repo.task_branch)? == author.base,
                "Stale promotion base"
            );
            check_clean(&repo.worktree_path, false)?;
            let source = checkout(store, &author)?;
            let range = match validate_test_range(
                &source,
                &repo.task_branch,
                &author.base,
                tip,
                &author.policy,
            ) {
                Ok(range) => range,
                Err(error) => {
                    // Leave the private patch in place and preserve the rejected
                    // identity and reason without importing it into the task repo.
                    let record = super::super::review::redacted_body(&serde_json::json!({
                        "author": author, "tip": tip, "reason": error.to_string()
                    }));
                    let bytes = serde_json::to_vec(&record)?;
                    store.write_artifact(
                        task_id,
                        &format!("test-rejected-{}.json", digest(&bytes)),
                        &bytes,
                    )?;
                    return Err(error);
                }
            };
            if range.base != range.tip {
                import(&repo.worktree_path, &source, tip)?;
            }
            ensure!(
                range == validate_objects(&repo.worktree_path, &author.base, tip, &author.policy)?,
                "Imported test objects differ"
            );
            // A partially applied intent must survive Git object pruning, even
            // if its author checkout is removed before recovery.
            if range.tip != range.base {
                let anchor = format!("refs/deepseek-code/tester/{}/{}", task.task_id, range.tip);
                git(
                    &repo.worktree_path,
                    &["update-ref", "--no-deref", &anchor, &range.tip],
                )?;
            }
            Intent { author, range }
        };
        intents.push(intent);
    }
    ensure!(
        store.db().reserve_task_state(&key, intents.clone())? == intents,
        "Promotion reservation changed"
    );
    checkpoint("intent", "")?;
    for (repo, intent) in task.repositories.iter().zip(&intents) {
        let p = &repo.worktree_path;
        let branch = &repo.task_branch;
        let range = &intent.range;
        let observed = format!("{key}.observed.{}", digest(repo.repository_id.as_bytes()));
        let head = branch_at(p, branch)?;
        if head != range.tip {
            ensure!(
                head == range.base && store.db().task_state::<String>(&observed)?.is_none(),
                "Task branch diverged after promotion intent"
            );
            ensure!(
                integration::is_ancestor(p, &range.base, &range.tip)?,
                "Expected a fast-forward"
            );
            let applying = format!("{observed}.applying");
            if store.db().task_state::<bool>(&applying)?.is_none() {
                check_clean(p, false)?;
                store.db().reserve_task_state(&applying, true)?;
            }
            reconcile_files(p, range, || checkpoint("file", &repo.repository_id))?;
            git(p, &["read-tree", &range.tip])?;
            checkpoint("index", &repo.repository_id)?;
            ensure!(branch_at(p, branch)? == range.base, "Task branch changed");
            git(
                p,
                &[
                    "update-ref",
                    "--no-deref",
                    &format!("refs/heads/{branch}"),
                    &range.tip,
                    &range.base,
                ],
            )?;
            checkpoint("ref", &repo.repository_id)?;
        }
        check_clean(p, false)?;
        ensure!(branch_at(p, branch)? == range.tip, "Promoted head changed");
        ensure!(
            store
                .db()
                .reserve_task_state(&observed, range.tip.clone())?
                == range.tip,
            "Conflicting observation"
        );
        checkpoint("observed", &repo.repository_id)?;
    }
    // Publish the entire candidate in one existing store transaction.
    store.run_tx("publish tested candidate", |tx| {
        let current = crate::super_agent::store::load_record_conn(tx, task_id)?
            .context("Task disappeared")?;
        if current.spec_version != task.spec_version || current.review_round != task.review_round
            || current.coder != task.coder || current.tester != task.tester
            || current.repositories != task.repositories {
            return Err(anyhow::anyhow!("Task changed during promotion").into());
        }
        for (repo, intent) in current.repositories.iter().zip(&intents) {
            check_clean(&repo.worktree_path,false)?;
            if branch_at(&repo.worktree_path, &repo.task_branch)? != intent.range.tip {
                return Err(anyhow::anyhow!("Task head changed before publication").into());
            }
            let mut published = repo.clone();
            published.submitted_commit = Some(intent.range.tip.clone());
            crate::super_agent::store::upsert_repo_conn(tx, &published)?;
        }
        Ok(())
    })?;
    checkpoint("published", "")?;
    Ok(())
}

// Working files can be partly old and partly new after host termination. The
// index replacement and ref CAS are individually atomic. Never overwrite a
// third value or follow a symlink in a managed path.
fn reconcile_files(
    path: &Path,
    range: &ValidatedRange,
    mut checkpoint: impl FnMut() -> Result<()>,
) -> Result<()> {
    check_index(path)?;
    let tree = git(path, &["write-tree"])?;
    ensure!(
        [
            integration::tree_of(path, &range.base)?,
            integration::tree_of(path, &range.tip)?
        ]
        .contains(&tree),
        "Unexpected promotion index"
    );
    let delta = git_bytes(
        path,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--no-renames",
            "--raw",
            "--no-abbrev",
            "-z",
            &range.base,
            &range.tip,
        ],
    )?;
    let entries = fields(&delta)?;
    ensure!(entries.len() % 2 == 0, "Invalid promotion delta");
    let names: BTreeSet<_> = entries.iter().skip(1).step_by(2).copied().collect();
    let status = git_bytes(
        path,
        &[
            "status",
            "--porcelain=v1",
            "--no-renames",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?;
    for row in fields(&status)? {
        ensure!(
            row.get(3..).is_some_and(|p| names.contains(p)),
            "Unrelated changes in task worktree"
        );
    }
    for pair in entries.chunks_exact(2) {
        let header: Vec<_> = pair[0].split(' ').collect();
        let [_, _, old, new, _] = header.as_slice() else {
            bail!("Bad promotion delta")
        };
        let rel = Path::new(pair[1]);
        let file = path.join(rel);
        let mut parent = path.to_owned();
        for part in rel.parent().context("Invalid test path")?.components() {
            parent.push(part);
            match parent.symlink_metadata() {
                Ok(m) => ensure!(m.is_dir(), "Unsafe test parent"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&parent)?,
                Err(e) => return Err(e.into()),
            }
        }
        let current = match file.symlink_metadata() {
            Ok(m) => {
                ensure!(m.is_file(), "Unsafe test file");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    ensure!(m.permissions().mode() & 0o111 == 0, "Test mode changed");
                }
                Some(git(path, &["hash-object", "--", pair[1]])?)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let blob = |sha: &str| (!sha.bytes().all(|b| b == b'0')).then(|| sha.to_owned());
        if current == blob(new) {
            continue;
        }
        ensure!(
            current == blob(old),
            "Test file changed independently: {}",
            pair[1]
        );
        if let Some(sha) = blob(new) {
            let bytes = git_bytes(
                path,
                &[
                    "cat-file",
                    "--filters",
                    &format!("--path={}", pair[1]),
                    &sha,
                ],
            )?;
            // Keep the temporary file on the same filesystem, outside the worktree,
            // so a killed writer cannot leave an untracked overlay in the checkout.
            let gitdir = git(path, &["rev-parse", "--absolute-git-dir"])?;
            let mut tmp = tempfile::NamedTempFile::new_in(gitdir)?;
            tmp.write_all(&bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                tmp.as_file()
                    .set_permissions(fs::Permissions::from_mode(0o644))?;
            }
            tmp.as_file().sync_all()?;
            tmp.persist(&file)?;
        } else {
            fs::remove_file(&file)?;
        }
        #[cfg(unix)]
        fs::File::open(&parent)?.sync_all()?;
        checkpoint()?;
    }
    Ok(())
}

/// Only a promotion journal, including its observed tip, can release an author's checkout.
pub(super) fn promoted_checkouts(
    store: &TaskStore,
    task: &TaskRecord,
    repo: &RepoTarget,
) -> Result<Vec<(PathBuf, ValidatedRange)>> {
    let mut paths = Vec::new();
    for (_, raw) in store
        .db()
        .task_state_rows(&format!("tester.author.{}.", task.task_id))?
    {
        let author: Author = serde_json::from_str(&raw)?;
        ensure!(
            author.task == task.task_id && author.repo == repo.repository_id,
            "Foreign Tester author reservation"
        );
        let key = format!(
            "tester.promotion.{}.{}.{}",
            task.task_id, author.spec, author.round
        );
        let journal: Vec<Intent> = store
            .db()
            .task_state(&key)?
            .context("Preserve the unpromoted Tester checkout")?;
        let intent = journal
            .into_iter()
            .find(|i| i.author == author)
            .context("Missing Tester promotion intent")?;
        ensure!(
            store
                .db()
                .task_state::<String>(&format!(
                    "{key}.observed.{}",
                    digest(author.repo.as_bytes())
                ))?
                .as_ref()
                == Some(&intent.range.tip),
            "Reconcile the Tester promotion before cleanup"
        );
        paths.push((checkout(store, &author)?, intent.range));
    }
    Ok(paths)
}
