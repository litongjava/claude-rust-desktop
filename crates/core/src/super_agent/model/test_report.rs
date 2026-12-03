//! Tester claims are validated against the persisted task at report insertion.
use super::TaskRecord;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TestVerdict {
    Pass,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TestStage {
    Submission,
    FinalDelivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum TestedVersion {
    Git {
        repository_id: String,
        tested_commit_sha: String,
    },
    Snapshot {
        target_id: PathBuf,
        artifact_id: String,
        content_hash: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TestResult {
    Pass,
    Fail,
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedTest {
    pub test_id: String,
    pub command_ref: String,
    pub result: TestResult,
    pub evidence_ref: String,
    pub quote: Option<String>,
    pub count: Option<u64>,
    pub log_path: Option<PathBuf>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionTests {
    pub criterion: String,
    pub tests: Vec<ReportedTest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestDefect {
    pub criterion: String,
    pub test_id: String,
    pub location: String,
    pub reproduction: String,
    pub expected: String,
    pub observed: String,
    pub evidence_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestReport {
    pub verdict: TestVerdict,
    pub spec_version: u32,
    pub round: u32,
    pub stage: TestStage,
    pub plan_id: String,
    pub tested_versions: Vec<TestedVersion>,
    pub acceptance_results: Vec<CriterionTests>,
    pub defects: Vec<TestDefect>,
}

fn full_hash(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && value.bytes().any(|b| b != b'0')
}

impl TestReport {
    pub fn validate(&self, task: &TaskRecord) -> Result<()> {
        ensure!(
            self.spec_version == task.spec_version && self.round == task.review_round,
            "Test report belongs to another specification or round"
        );
        ensure!(!self.plan_id.trim().is_empty(), "Missing test plan");
        self.validate_targets(task)?;
        let mut remaining: BTreeSet<_> = task
            .spec
            .acceptance_criteria
            .iter()
            .map(|ac| &ac.id)
            .collect();
        ensure!(!remaining.is_empty(), "Missing acceptance criteria");
        let mut results = BTreeMap::new();
        for row in &self.acceptance_results {
            ensure!(
                remaining.remove(&row.criterion),
                "Unknown or duplicate criterion {}",
                row.criterion
            );
            ensure!(!row.tests.is_empty(), "No tests for {}", row.criterion);
            for test in &row.tests {
                ensure!(
                    [&test.test_id, &test.command_ref]
                        .iter()
                        .all(|s| !s.trim().is_empty())
                        && (test.result == TestResult::NotRun
                            || !test.evidence_ref.trim().is_empty()),
                    "Incomplete test evidence for {}",
                    row.criterion
                );
                ensure!(
                    results
                        .insert((&row.criterion, &test.test_id), test.result)
                        .is_none(),
                    "Duplicate test in criterion"
                );
                ensure!(
                    test.result != TestResult::NotRun
                        || test.reason.as_ref().is_some_and(|r| !r.trim().is_empty()),
                    "An unexecuted test requires a reason"
                );
            }
        }
        ensure!(remaining.is_empty(), "Missing criterion rows");
        for defect in &self.defects {
            ensure!(
                results.get(&(&defect.criterion, &defect.test_id)) == Some(&TestResult::Fail),
                "Defect must reference a failed test in its criterion"
            );
            ensure!(
                [
                    &defect.location,
                    &defect.reproduction,
                    &defect.expected,
                    &defect.observed,
                    &defect.evidence_ref
                ]
                .iter()
                .all(|s| !s.trim().is_empty()),
                "Incomplete defect evidence"
            );
        }
        match self.verdict {
            TestVerdict::Pass => ensure!(
                self.defects.is_empty() && results.values().all(|r| *r == TestResult::Pass),
                "PASS requires every test to pass without defects"
            ),
            TestVerdict::Fail => ensure!(
                !self.defects.is_empty(),
                "FAIL requires a documented defect"
            ),
        }
        Ok(())
    }

    fn validate_targets(&self, task: &TaskRecord) -> Result<()> {
        let mut repos: BTreeMap<_, _> = task
            .repositories
            .iter()
            .map(|r| (&r.repository_id, r))
            .collect();
        let mut snapshots: BTreeMap<_, _> =
            task.non_git_targets.iter().map(|t| (&t.path, t)).collect();
        ensure!(!self.tested_versions.is_empty(), "No tested targets");
        for target in &self.tested_versions {
            match target {
                TestedVersion::Git {
                    repository_id,
                    tested_commit_sha,
                } => {
                    ensure!(
                        !repository_id.trim().is_empty() && full_hash(tested_commit_sha, &[40, 64]),
                        "Invalid repository or commit SHA"
                    );
                    let repo = repos
                        .remove(repository_id)
                        .context("Unknown or duplicate repository")?;
                    let pinned = match self.stage {
                        TestStage::Submission => &repo.submitted_commit,
                        TestStage::FinalDelivery => &repo.integrated_commit,
                    };
                    ensure!(
                        pinned.as_ref() == Some(tested_commit_sha),
                        "Tested commit differs from the pinned commit for {repository_id}"
                    );
                }
                TestedVersion::Snapshot {
                    target_id,
                    artifact_id,
                    content_hash,
                } => {
                    let target = snapshots
                        .remove(target_id)
                        .context("Unknown or duplicate snapshot target")?;
                    let pin = target
                        .submission
                        .as_ref()
                        .context("Missing pinned snapshot")?;
                    ensure!(
                        !artifact_id.trim().is_empty()
                            && full_hash(content_hash, &[64])
                            && pin.task_id == task.task_id
                            && pin.source_path == *target_id
                            && pin.spec_version == self.spec_version
                            && pin.review_round == self.round
                            && pin.artifact_id == *artifact_id
                            && pin.content_hash == *content_hash,
                        "Tested snapshot differs from the pinned submission"
                    );
                }
            }
        }
        ensure!(
            repos.is_empty() && snapshots.is_empty(),
            "Missing tested targets"
        );
        Ok(())
    }
}
