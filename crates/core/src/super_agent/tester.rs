//! Host-side Tester contracts. Tool registration and dispatch live outside this module.
use super::{integration, RepoTarget, TaskRecord};
use crate::worktree::session;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub(crate) mod assignment;
pub use assignment::TesterTurn;
pub(crate) mod cleanup;
mod evidence;
mod promotion;
mod runner;
pub(crate) mod schema;
mod snapshot;
pub(crate) mod submission;
pub use promotion::{prepare_test_checkout, promote_test_range, TestPatch};
pub use runner::{reserve_test_plan, run_pinned, Check, InputTarget, RunOutcome, RunReceipt};
pub(super) use runner::{verify_report, versions};

const MAX_TEST_FILE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestPathPolicy {
    /// Exact repository-relative paths supplied by trusted project configuration.
    pub additional_paths: BTreeSet<String>,
}

fn fixture_directory(name: &str) -> bool {
    matches!(
        name,
        "fixtures" | "testdata" | "__fixtures__" | "__snapshots__"
    )
}

fn fixture_path(path: &str) -> bool {
    path.rsplit_once('/')
        .is_some_and(|(dir, _)| dir.split('/').any(fixture_directory))
}

impl TestPathPolicy {
    fn permits(&self, path: &str) -> bool {
        let mut components = path.split('/').peekable();
        let mut in_tests = false;
        let mut fixture = false;
        while let Some(name) = components.next() {
            let lower = name.to_ascii_lowercase();
            let stem = lower.split('.').next().unwrap_or("");
            if name.is_empty()
                || (name.starts_with('.') && (!fixture || lower == ".git"))
                || name.ends_with(['.', ' '])
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
                || matches!(stem, "con" | "prn" | "aux" | "nul")
                || ((stem.starts_with("com") || stem.starts_with("lpt"))
                    && stem.len() == 4
                    && stem.as_bytes()[3].is_ascii_digit())
            {
                return false;
            }
            if components.peek().is_some() {
                if !fixture
                    && matches!(
                        lower.as_str(),
                        "hooks" | "ci" | "node_modules" | "target" | "dist" | "build" | "vendor"
                    )
                {
                    return false;
                }
                fixture |= fixture_directory(name);
                in_tests |= matches!(name, "tests" | "__tests__");
                continue;
            }
            if fixture && (in_tests || self.additional_paths.contains(path)) {
                return true;
            }
            if matches!(
                lower.as_str(),
                "build.rs"
                    | "setup.py"
                    | "conftest.py"
                    | "gulpfile.js"
                    | "gruntfile.js"
                    | "noxfile.py"
                    | "rakefile.rb"
            ) || lower.contains(".config.")
            {
                return false;
            }
            let Some((stem, ext)) = name.rsplit_once('.') else {
                return false;
            };
            if !matches!(
                ext,
                "rs" | "py"
                    | "go"
                    | "js"
                    | "jsx"
                    | "ts"
                    | "tsx"
                    | "java"
                    | "kt"
                    | "c"
                    | "cpp"
                    | "cs"
                    | "rb"
                    | "mjs"
                    | "cjs"
                    | "mts"
                    | "cts"
                    | "scala"
                    | "swift"
                    | "dart"
                    | "cc"
                    | "cxx"
                    | "h"
                    | "hpp"
                    | "sh"
                    | "bash"
                    | "ps1"
                    | "pl"
                    | "t"
                    | "php"
                    | "lua"
                    | "ex"
                    | "exs"
                    | "fs"
                    | "fsx"
                    | "hs"
                    | "jl"
                    | "zig"
            ) {
                return false;
            }
            return in_tests
                || self.additional_paths.contains(path)
                || matches!(ext, "ts" | "tsx" | "js" | "jsx")
                    && (stem.ends_with(".test") || stem.ends_with(".spec"))
                || ext == "py" && (stem.starts_with("test_") || stem.ends_with("_test"))
                || ext == "go" && stem.ends_with("_test");
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestChange {
    pub commit: String,
    pub path: String,
    pub source_path: Option<String>,
    pub old_mode: String,
    pub new_mode: String,
    pub old_blob: String,
    pub new_blob: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedRange {
    pub base: String,
    pub tip: String,
    pub policy_hash: String,
    pub changes: Vec<TestChange>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .map(crate::worktree::git_path_text)
        .context("Git path cannot be represented without loss")
}
fn oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64)
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && id.bytes().any(|b| b != b'0')
}
fn git_bytes(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = session::git_command(cwd, &[]);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_")
            && !key.to_string_lossy().starts_with("GIT_CONFIG_")
            && key != "GIT_ATTR_NOSYSTEM"
        {
            cmd.env_remove(key);
        }
    }
    let output = cmd
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "submodule.recurse=false",
            "-c",
            "gc.auto=0",
            "-c",
            "fetch.fsckObjects=true",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "Git {} failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}
fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_bytes(cwd, args)?)?
        .trim_end_matches('\n')
        .to_owned())
}
fn fields(bytes: &[u8]) -> Result<Vec<&str>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = bytes
        .strip_suffix(&[0])
        .context("Unterminated Git output")?;
    bytes
        .split(|b| *b == 0)
        .map(|s| Ok(std::str::from_utf8(s)?))
        .collect()
}

fn check_index(path: &Path) -> Result<()> {
    let flags = git_bytes(path, &["ls-files", "-v", "-z"])?;
    ensure!(
        fields(&flags)?.iter().all(|row| row.starts_with("H ")),
        "Unmerged, sparse or assume-unchanged index"
    );
    for marker in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "index.lock",
    ] {
        let path = PathBuf::from(git(
            path,
            &["rev-parse", "--path-format=absolute", "--git-path", marker],
        )?);
        ensure!(!path.try_exists()?, "Git operation in progress");
    }
    Ok(())
}
fn clean(path: &Path) -> Result<()> {
    check_clean(path, true)
}
fn check_clean(path: &Path, include_ignored: bool) -> Result<()> {
    check_index(path)?;
    ensure!(
        git_bytes(
            path,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                if include_ignored {
                    "--ignored=traditional"
                } else {
                    "--ignored=no"
                },
                "--untracked-files=all",
                "--ignore-submodules=none"
            ]
        )?
        .is_empty(),
        "Dirty, ignored or untracked content in test checkout"
    );
    Ok(())
}
fn branch_at(path: &Path, branch: &str) -> Result<String> {
    ensure!(
        git(path, &["symbolic-ref", "HEAD"])? == format!("refs/heads/{branch}"),
        "Unexpected checkout branch"
    );
    git(path, &["rev-parse", "--verify", "HEAD^{commit}"])
}

// Only the host-created private repository is an authoring input; arbitrary
// local Git extensions (including process filters and includes) are unsupported.
fn private_checkout(path: &Path) -> Result<()> {
    let dir = path.join(".git");
    ensure!(
        path.symlink_metadata()?.is_dir()
            && dir.symlink_metadata()?.is_dir()
            && dir.canonicalize()? == path.canonicalize()?.join(".git"),
        "Expected a private Git checkout"
    );
    // The author can write private metadata. Do not let host Git follow
    // filesystem links or consume devices, FIFOs or a second object store.
    let mut pending = vec![dir.clone()];
    while let Some(parent) = pending.pop() {
        for entry in std::fs::read_dir(parent)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                pending.push(entry.path());
            } else {
                ensure!(ty.is_file(), "Unsupported private Git metadata");
            }
        }
    }
    let config = dir.join("config");
    ensure!(
        config.symlink_metadata()?.is_file(),
        "Unexpected Git config"
    );
    let keys = git_bytes(
        path,
        &[
            "config",
            "--file",
            path_text(&config)?,
            "--no-includes",
            "--name-only",
            "--null",
            "--list",
        ],
    )?;
    for key in fields(&keys)? {
        ensure!(
            matches!(
                key,
                "core.repositoryformatversion"
                    | "core.filemode"
                    | "core.bare"
                    | "core.logallrefupdates"
                    | "core.symlinks"
                    | "core.ignorecase"
                    | "core.precomposeunicode"
                    | "extensions.objectformat"
                    | "user.name"
                    | "user.email"
            ),
            "Unsupported private Git config {key}"
        );
    }
    for name in [
        "shallow",
        "info/grafts",
        "objects/info/alternates",
        "objects/info/http-alternates",
        "worktrees",
        "commondir",
        "config.worktree",
    ] {
        ensure!(
            !dir.join(name).try_exists()?,
            "Unsupported private Git indirection"
        );
    }
    ensure!(
        Path::new(&git(path, &["rev-parse", "--show-toplevel"])?).canonicalize()?
            == path.canonicalize()?,
        "Wrong private repository root"
    );
    Ok(())
}
fn inspect_delta(
    path: &Path,
    old: &str,
    new: &str,
    policy: &TestPathPolicy,
) -> Result<Vec<TestChange>> {
    let bytes = git_bytes(
        path,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--find-renames",
            "--find-copies-harder",
            "-l0",
            old,
            new,
            "--",
        ],
    )?;
    let entries = fields(&bytes)?;
    let mut entries = entries.into_iter();
    let mut changes = Vec::new();
    while let Some(header) = entries.next() {
        let parts: Vec<_> = header
            .strip_prefix(':')
            .context("Invalid raw Git change")?
            .split(' ')
            .collect();
        let [from, to, old_blob, new_blob, kind] = parts.as_slice() else {
            anyhow::bail!("Malformed Git change")
        };
        let first = entries.next().context("Missing Git path")?;
        ensure!(policy.permits(first), "Path outside test policy: {first:?}");
        let status = kind.as_bytes();
        let dest = match status {
            b"A" if *from == "000000" && *to == "100644" => first,
            b"M" if *from == "100644" && *to == "100644" => first,
            b"D" if *from == "100644" && *to == "000000" => first,
            [b'R' | b'C', score @ ..]
                if !score.is_empty()
                    && score.iter().all(u8::is_ascii_digit)
                    && *from == "100644"
                    && *to == "100644" =>
            {
                let dest = entries.next().context("Missing rename/copy destination")?;
                ensure!(policy.permits(dest), "Destination outside test policy");
                dest
            }
            _ => anyhow::bail!("Unsupported change or file mode at {first}"),
        };
        for (mode, blob, name) in [(from, old_blob, first), (to, new_blob, dest)] {
            if *mode == "000000" {
                continue;
            }
            ensure!(
                oid(blob) && git(path, &["cat-file", "-t", blob])? == "blob",
                "Invalid blob identity"
            );
            ensure!(
                git(path, &["cat-file", "-s", blob])?.parse::<u64>()? <= MAX_TEST_FILE_BYTES as u64,
                "Test file too large"
            );
            if fixture_path(name) {
                continue;
            }
            let bytes = git_bytes(path, &["cat-file", "blob", blob])?;
            ensure!(
                !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok(),
                "Binary test content"
            );
        }
        changes.push(TestChange {
            commit: new.into(),
            path: dest.into(),
            source_path: (first != dest).then(|| first.to_owned()),
            old_mode: (*from).into(),
            new_mode: (*to).into(),
            old_blob: (*old_blob).into(),
            new_blob: (*new_blob).into(),
        });
    }
    // Recursive Git diffs represent a file becoming a directory (or the
    // reverse) as independent additions and deletions. Such a delta cannot
    // be reconciled as regular files after an interruption.
    let paths: BTreeSet<_> = changes
        .iter()
        .flat_map(|change| {
            std::iter::once(change.path.as_str()).chain(change.source_path.as_deref())
        })
        .collect();
    for name in &paths {
        for (slash, _) in name.match_indices('/') {
            ensure!(
                !paths.contains(&name[..slash]),
                "Test path changes file type"
            );
        }
    }
    // On a case-insensitive filesystem a new spelling can overwrite an
    // unchanged file or redirect a directory. Compare touched names and their
    // ancestors with the entries (including directories) in both trees.
    if !paths.is_empty() {
        let mut spelling = std::collections::BTreeMap::new();
        for path in paths {
            for end in path
                .match_indices('/')
                .map(|(end, _)| end)
                .chain([path.len()])
            {
                let prefix = &path[..end];
                if let Some(previous) = spelling.insert(prefix.to_ascii_lowercase(), prefix) {
                    ensure!(previous == prefix, "Ambiguous case in test paths");
                }
            }
        }
        for tree in [old, new] {
            let tree_names = git_bytes(path, &["ls-tree", "-r", "-t", "-z", "--name-only", tree])?;
            for entry in fields(&tree_names)? {
                let portable = entry
                    .split('/')
                    .map(|c| c.trim_end_matches(['.', ' ']).to_lowercase())
                    .collect::<Vec<_>>()
                    .join("/");
                if let Some(expected) = spelling.get(&portable) {
                    ensure!(*expected == entry, "Test path aliases another tree entry");
                }
            }
        }
    }
    Ok(changes)
}

pub fn validate_test_range(
    path: &Path,
    branch: &str,
    base: &str,
    tip: &str,
    policy: &TestPathPolicy,
) -> Result<ValidatedRange> {
    private_checkout(path)?;
    ensure!(
        branch_at(path, branch)? == tip,
        "Author checkout differs from proposed tip"
    );
    clean(path)?;
    validate_objects(path, base, tip, policy)
}
fn validate_objects(
    path: &Path,
    base: &str,
    tip: &str,
    policy: &TestPathPolicy,
) -> Result<ValidatedRange> {
    ensure!(
        oid(base) && oid(tip) && base.len() == tip.len(),
        "Expected full commit IDs"
    );
    for id in [base, tip] {
        ensure!(
            git(
                path,
                &["rev-parse", "--verify", &format!("{id}^{{commit}}")]
            )? == id,
            "Expected exact commit object"
        );
    }
    let mut commit = tip.to_owned();
    let mut changes = Vec::new();
    while commit != base {
        let raw = git_bytes(path, &["cat-file", "commit", &commit])?;
        let parents: Vec<_> = raw
            .split(|b| *b == b'\n')
            .take_while(|l| !l.is_empty())
            .filter_map(|l| l.strip_prefix(b"parent "))
            .collect();
        ensure!(
            parents.len() == 1,
            "Test commit must have exactly one parent back to the pinned base"
        );
        let parent = std::str::from_utf8(parents[0])?;
        ensure!(oid(parent), "Invalid parent identity");
        changes.extend(inspect_delta(path, parent, &commit, policy)?);
        commit = parent.into();
    }
    if base != tip {
        inspect_delta(path, base, tip, policy)?;
    }
    Ok(ValidatedRange {
        base: base.into(),
        tip: tip.into(),
        policy_hash: digest(&serde_json::to_vec(policy)?),
        changes,
    })
}

fn managed_checkout(task: &TaskRecord, repo: &RepoTarget) -> Result<()> {
    let common = repo.git_common_dir.canonicalize()?;
    let dir = repo.worktree_path.canonicalize()?;
    ensure!(
        repo.task_id == task.task_id
            && repo.task_branch == format!("agent/{}", task.task_id)
            && repo.task_branch != repo.target_branch
            && dir == common.join("desktop-worktrees").join(&task.task_id)
            && dir != repo.repo_root.canonicalize()?
            && session::common_dir(&dir)?.canonicalize()? == common
            && session::common_dir(&repo.repo_root)?.canonicalize()? == common,
        "Wrong managed task worktree"
    );
    let admin = PathBuf::from(git(&dir, &["rev-parse", "--absolute-git-dir"])?).canonicalize()?;
    let backpointer = std::fs::read_to_string(admin.join("gitdir"))?;
    ensure!(
        admin.parent() == Some(common.join("worktrees").as_path())
            && Path::new(backpointer.trim_end()).canonicalize()? == dir.join(".git"),
        "Task checkout registration changed"
    );
    ensure!(
        Path::new(&git(&dir, &["rev-parse", "--show-toplevel"])?).canonicalize()? == dir,
        "Wrong task worktree root"
    );
    Ok(())
}
fn isolated_checkout(source: &Path, dest: &Path, commit: &str, branch: Option<&str>) -> Result<()> {
    ensure!(oid(commit), "Invalid pinned commit");
    std::fs::create_dir(dest)?;
    let format = git(source, &["rev-parse", "--show-object-format"])?;
    ensure!(
        matches!(format.as_str(), "sha1" | "sha256"),
        "Unknown Git object format"
    );
    git(
        dest,
        &[
            "init",
            "--quiet",
            "--template=",
            &format!("--object-format={format}"),
        ],
    )?;
    import(dest, source, commit)?;
    if let Some(branch) = branch {
        git(dest, &["checkout", "--quiet", "-b", branch, commit, "--"])?;
    } else {
        git(dest, &["checkout", "--quiet", "--detach", commit, "--"])?;
    }
    Ok(())
}
fn import(dest: &Path, source: &Path, tip: &str) -> Result<()> {
    git(
        dest,
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--no-auto-maintenance",
            "--",
            path_text(&source.canonicalize()?)?,
            tip,
        ],
    )?;
    Ok(())
}
#[cfg(test)]
pub(super) mod tests;
