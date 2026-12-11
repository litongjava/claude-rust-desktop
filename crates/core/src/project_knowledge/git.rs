use super::Card;
use crate::services::batch::bounded_output_with_timeout;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(2);

fn git(root: &Path, args: &[&str], paths: &[String], timeout: Duration) -> Option<String> {
    if timeout.is_zero() {
        return None;
    }
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-optional-locks",
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
        ])
        .args(args);
    if !paths.is_empty() {
        cmd.arg("--").args(paths);
    }
    let output = bounded_output_with_timeout(&mut cmd, timeout.min(TIMEOUT)).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).ok())
        .flatten()
}

/// Batch by base, not card: maps verified together share one status and diff.
pub(super) struct Changes<'a> {
    root: &'a Path,
    specs: Vec<String>,
    dirty: Option<BTreeSet<String>>,
    by_base: HashMap<String, Option<BTreeSet<String>>>,
    deadline: Instant,
}

impl<'a> Changes<'a> {
    pub fn new<'p>(root: &'a Path, paths: impl Iterator<Item = &'p String>) -> Self {
        let specs: Vec<_> = paths
            .map(|p| format!(":(glob){p}"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let deadline = Instant::now() + Duration::from_secs(4);
        let dirty = (|| {
            if specs.is_empty() {
                return None;
            }
            let prefix = git(root, &["rev-parse", "--show-prefix"], &[], TIMEOUT)?;
            let status = git(
                root,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--no-renames",
                    "--ignore-submodules=all",
                    "-uall",
                ],
                &specs,
                TIMEOUT,
            )?;
            status
                .split_terminator('\0')
                .map(|s| {
                    Some(
                        s.get(3..)?
                            .strip_prefix(prefix.trim_end_matches('\n'))?
                            .to_owned(),
                    )
                })
                .collect()
        })();
        Self {
            root,
            specs,
            dirty,
            by_base: HashMap::new(),
            deadline,
        }
    }

    pub fn count(&mut self, base: Option<&str>, covers: impl Fn(&str) -> bool) -> Option<usize> {
        let dirty = self.dirty.as_ref()?;
        let base = base
            .filter(|s| (4..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let changed = self
            .by_base
            .entry(base.to_owned())
            .or_insert_with(|| {
                git(
                    self.root,
                    &["merge-base", "--is-ancestor", base, "HEAD"],
                    &[],
                    self.deadline.saturating_duration_since(Instant::now()),
                )?;
                let diff = git(
                    self.root,
                    &[
                        "diff",
                        "--relative",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-renames",
                        "--name-only",
                        "-z",
                        &format!("{base}..HEAD"),
                    ],
                    &self.specs,
                    self.deadline.saturating_duration_since(Instant::now()),
                )?;
                Some(diff.split_terminator('\0').map(str::to_owned).collect())
            })
            .as_ref()?;
        Some(changed.union(dirty).filter(|p| covers(p)).count())
    }
}

/// Immediate parent directories; a commit counts at most once per directory.
/// None means history was unavailable, not that the repository was inactive.
pub fn busy_areas(root: &Path, cards: &[Card]) -> Option<Vec<(String, usize)>> {
    let log = git(
        root,
        &[
            "log",
            "--since=30.days",
            "--no-renames",
            "--relative",
            "--name-only",
            "-z",
            "--format=format:%x00",
            "--",
            ".",
        ],
        &[],
        TIMEOUT,
    )?;
    let mut counts = HashMap::new();
    let mut covered = HashSet::new();
    let mut seen = HashSet::new();
    let mut first = true;
    for field in log.split('\0') {
        if field.is_empty() {
            seen.clear();
            first = true;
            continue;
        }
        let path = if first {
            field.strip_prefix('\n').unwrap_or(field)
        } else {
            field
        };
        first = false;
        let directory = path.rsplit_once('/').map_or(".", |(dir, _)| dir);
        if cards.iter().any(|c| c.covers(path)) {
            covered.insert(directory);
        }
        if seen.insert(directory) {
            *counts.entry(directory).or_insert(0) += 1;
        }
    }
    let mut rows: Vec<_> = counts
        .into_iter()
        .filter(|(d, _)| !covered.contains(d))
        .map(|(d, n)| (d.to_owned(), n))
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(5);
    Some(rows)
}
