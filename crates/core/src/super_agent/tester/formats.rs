//! Evidence from complete test-runner summaries. Never count filenames, collection
//! notices, package success, or a zero exit status as an executed test.
use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckProtocol {
    Auto { expected: Option<OutputMatch> },
    Cargo,
    Vitest,
    Jest,
    Pytest,
    GoVerbose,
    GoJson,
    Junit { patterns: Vec<String> },
    Tap13,
    Named { expected: OutputMatch },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputMatch {
    Line(String),
    Expression(String),
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
}

impl Counts {
    pub fn executed(self) -> u64 {
        self.passed + self.failed
    }
    fn add(&mut self, count: u64, status: &str) -> Result<()> {
        let slot = match status {
            "ok" | "passed" | "pass" | "PASS" | "xpassed" => &mut self.passed,
            "failed" | "fail" | "FAIL" | "error" | "errors" => &mut self.failed,
            "skip" | "skipped" | "SKIP" | "ignored" | "todo" | "pending" | "xfail" | "xfailed" => {
                &mut self.skipped
            }
            "filtered out" | "deselected" | "measured" | "warning" | "warnings" | "rerun"
            | "reruns" => return Ok(()),
            _ => bail!("Unknown test status {status}"),
        };
        *slot = slot.checked_add(count).context("Invalid test count")?;
        self.passed
            .checked_add(self.failed)
            .and_then(|n| n.checked_add(self.skipped))
            .context("Invalid test total")?;
        Ok(())
    }
}

pub(super) fn normalize(text: &str) -> String {
    static ANSI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    ANSI.replace_all(text, "")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn counter(text: &str, totals: &mut Counts) -> Result<u64> {
    let (n, status) = text
        .trim()
        .split_once(' ')
        .context("Invalid test summary")?;
    let n = n.parse::<u64>()?;
    totals.add(n, status)?;
    Ok(n)
}

fn cargo(line: &str, totals: &mut Counts) -> Result<()> {
    if let Some(summary) = line.strip_prefix("test result: ") {
        let (verdict, fields) = summary
            .split_once(". ")
            .context("Invalid Cargo test summary")?;
        ensure!(matches!(verdict, "ok" | "FAILED"), "Unknown Cargo result");
        let fields = fields.split("; finished in ").next().unwrap_or(fields);
        for field in fields.trim_end_matches(';').split(';') {
            counter(field, totals)?;
        }
        if verdict == "FAILED" {
            ensure!(totals.failed > 0, "Contradictory Cargo summary");
        }
    }
    Ok(())
}

fn js_summary(row: &str, separator: char, expected: u64, totals: &mut Counts) -> Result<()> {
    let mut total = 0u64;
    for field in row.split(separator) {
        total = total
            .checked_add(counter(field, totals)?)
            .context("Invalid total")?;
    }
    ensure!(total == expected, "Test summary disagrees with its total");
    Ok(())
}
fn vitest(line: &str, totals: &mut Counts) -> Result<()> {
    if let Some(row) = line.strip_prefix("Tests ").map(str::trim) {
        let (fields, total) = row.rsplit_once(" (").context("Invalid Vitest summary")?;
        js_summary(
            fields,
            '|',
            total
                .strip_suffix(')')
                .context("Invalid Vitest total")?
                .parse()?,
            totals,
        )?;
    }
    Ok(())
}
fn jest(line: &str, totals: &mut Counts) -> Result<()> {
    if let Some(row) = line.strip_prefix("Tests:").map(str::trim) {
        if row == "0 total" {
            return Ok(());
        }
        let (fields, total) = row.rsplit_once(", ").context("Invalid Jest summary")?;
        js_summary(
            fields,
            ',',
            total
                .strip_suffix(" total")
                .context("Invalid Jest total")?
                .parse()?,
            totals,
        )?;
    }
    Ok(())
}
fn pytest(line: &str, totals: &mut Counts) -> Result<()> {
    static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(\d+ [a-z]+(?:, \d+ [a-z]+)*) in [0-9.]+s(?: \([0-9:]+\))?$").unwrap()
    });
    if let Some(row) = SUMMARY.captures(line.trim_matches('=').trim()) {
        for field in row[1].split(", ") {
            counter(field, totals)?;
        }
    }
    Ok(())
}
fn go_verbose(line: &str, totals: &mut Counts) -> Result<()> {
    if let Some(line) = line.strip_prefix("--- ") {
        let (status, test) = line.split_once(": ").context("Invalid go test record")?;
        ensure!(!test.trim().is_empty(), "Empty go test name");
        totals.add(1, status)?;
    }
    Ok(())
}
// Return whether a terminal record identifies a Go package or test.
fn go_json(line: &str, totals: &mut Counts) -> Result<bool> {
    if line.is_empty() {
        return Ok(false);
    }
    let record: serde_json::Value = serde_json::from_str(line)?;
    let action = record["Action"]
        .as_str()
        .context("Missing go test action")?;
    if !matches!(action, "pass" | "fail" | "skip") {
        return Ok(false);
    }
    let test = record["Test"].as_str().is_some_and(|s| !s.is_empty());
    if test {
        totals.add(1, action)?;
    }
    Ok(test || record["Package"].is_string())
}

#[derive(Default)]
struct TapPlan {
    indent: usize,
    plan: Option<u64>,
    seen: u64,
    subtest: bool,
}
impl TapPlan {
    fn finish(&self) -> Result<()> {
        ensure!(self.plan == Some(self.seen), "Incomplete TAP plan");
        Ok(())
    }
}
#[derive(Default)]
struct Tap {
    levels: Vec<TapPlan>,
    started: bool,
    diagnostic: bool,
}
impl Tap {
    fn line(&mut self, text: &str, totals: &mut Counts) -> Result<()> {
        static CASE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(ok|not ok)(?:\s+(\d+)\b)?(?:\s.*)?$").unwrap());
        static SKIP: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)\s#\s*(?:skip|todo)\b").unwrap());
        let line = text.trim_start_matches(' ');
        let indent = text.len() - line.len();
        if self.diagnostic {
            if line == "..." {
                self.diagnostic = false;
            }
            return Ok(());
        }
        if line == "---" {
            self.diagnostic = true;
            return Ok(());
        }
        if line.starts_with("Bail out!") {
            bail!("Incomplete TAP run");
        }
        if indent == 0 && line.starts_with("TAP version ") {
            if self.started {
                self.finish()?;
            }
            self.levels.clear();
            self.started = true;
            return Ok(());
        }
        let plan = line.strip_prefix("1..");
        let case = CASE.captures(line);
        if plan.is_none() && case.is_none() {
            return Ok(());
        }
        self.started = true;
        while self
            .levels
            .last()
            .is_some_and(|level| level.indent > indent)
        {
            self.levels.pop().unwrap().finish()?;
            self.levels
                .last_mut()
                .context("Unexpected TAP indentation")?
                .subtest = true;
        }
        if self.levels.is_empty() {
            self.levels.push(TapPlan::default());
        }
        if self.levels.last().unwrap().indent < indent {
            self.levels.push(TapPlan {
                indent,
                ..Default::default()
            });
        }
        let level = self.levels.last_mut().unwrap();
        if let Some(value) = plan {
            ensure!(level.plan.is_none(), "Duplicate TAP plan");
            level.plan = Some(
                value
                    .split_whitespace()
                    .next()
                    .context("Empty TAP plan")?
                    .parse()?,
            );
        } else if let Some(row) = case {
            level.seen += 1;
            if let Some(n) = row.get(2) {
                ensure!(
                    n.as_str().parse::<u64>()? == level.seen,
                    "Invalid TAP test number"
                );
            }
            if !std::mem::take(&mut level.subtest) {
                totals.add(
                    1,
                    if SKIP.is_match(line) {
                        "skip"
                    } else if &row[1] == "ok" {
                        "pass"
                    } else {
                        "fail"
                    },
                )?;
            } else if &row[1] == "not ok" && totals.failed == 0 {
                bail!("Failed TAP suite without a failed case");
            }
        }
        Ok(())
    }
    fn finish(&self) -> Result<()> {
        ensure!(!self.diagnostic, "Unterminated TAP diagnostic");
        for level in &self.levels {
            level.finish()?;
        }
        Ok(())
    }
}

pub(super) fn junit(xml: &[u8], totals: &mut Counts) -> Result<()> {
    use quick_xml::{events::Event, Reader};
    let mut reader = Reader::from_reader(xml);
    let mut stack = Vec::new();
    let mut current = None;
    let mut root_seen = false;
    loop {
        let event = reader.read_event()?;
        match &event {
            Event::Start(tag) | Event::Empty(tag) => {
                let name = tag.local_name();
                let name = name.as_ref();
                if stack.is_empty() {
                    ensure!(
                        !root_seen && matches!(name, b"testsuites" | b"testsuite"),
                        "Invalid JUnit root"
                    );
                    root_seen = true;
                }
                if name == b"testcase" {
                    ensure!(
                        stack.last().is_some_and(|name: &Vec<u8>| matches!(
                            name.as_slice(),
                            b"testsuite" | b"testsuites"
                        )) && current.is_none(),
                        "Misplaced JUnit testcase"
                    );
                    current = Some("pass");
                } else if let Some(outcome) = current.as_mut() {
                    match name {
                        b"failure" | b"error" => *outcome = "fail",
                        b"skipped" if *outcome != "fail" => *outcome = "skip",
                        _ => (),
                    }
                }
                if matches!(event, Event::Start(_)) {
                    stack.push(name.to_vec());
                } else if name == b"testcase" {
                    totals.add(1, current.take().unwrap())?;
                }
            }
            Event::End(tag) => {
                let name = tag.local_name();
                ensure!(
                    stack.pop().as_deref() == Some(name.as_ref()),
                    "Unbalanced JUnit document"
                );
                if name.as_ref() == b"testcase" {
                    totals.add(1, current.take().context("Unexpected JUnit testcase end")?)?;
                }
            }
            Event::DocType(_) => bail!("Unsupported JUnit document type"),
            Event::Eof => break,
            _ => (),
        }
    }
    ensure!(root_seen && stack.is_empty(), "Incomplete JUnit document");
    Ok(())
}

/// One parser per pipe. Retain counters and a named-check witness even when
/// ordinary Bash output presentation elides the middle of a long suite.
pub(super) struct Parser {
    format: CheckProtocol,
    totals: Counts,
    tap: Tap,
    expression: Option<Regex>,
    pub witness: Option<String>,
    pub known_suite: Option<Counts>,
}
impl CheckProtocol {
    pub(super) fn expectation(&self) -> Option<&OutputMatch> {
        match self {
            Self::Named { expected }
            | Self::Auto {
                expected: Some(expected),
            } => Some(expected),
            _ => None,
        }
    }
}

impl Parser {
    pub fn new(format: &CheckProtocol) -> Result<Self> {
        let expression = match format.expectation() {
            Some(OutputMatch::Expression(s)) => {
                let re = Regex::new(s)?;
                ensure!(!re.is_match(""), "Empty named check");
                Some(re)
            }
            Some(OutputMatch::Line(s)) => {
                ensure!(
                    !s.trim().is_empty() && !s.contains(['\r', '\n']),
                    "Expected a single nonempty line"
                );
                None
            }
            _ => None,
        };
        Ok(Self {
            format: format.clone(),
            totals: Counts::default(),
            tap: Tap::default(),
            expression,
            witness: None,
            known_suite: None,
        })
    }
    pub fn line(&mut self, text: &str, stderr: bool) -> Result<()> {
        let line = text.trim();
        match &self.format {
            CheckProtocol::Cargo => cargo(line, &mut self.totals),
            CheckProtocol::Vitest => vitest(line, &mut self.totals),
            CheckProtocol::Jest => jest(line, &mut self.totals),
            CheckProtocol::Pytest => pytest(line, &mut self.totals),
            CheckProtocol::GoVerbose => go_verbose(line, &mut self.totals),
            CheckProtocol::GoJson if !stderr => go_json(line, &mut self.totals).map(|_| ()),
            CheckProtocol::Tap13 if !stderr => self.tap.line(text, &mut self.totals),
            CheckProtocol::Named { .. } | CheckProtocol::Auto { .. } => {
                // A suite cannot turn a recognized zero/skip-only summary into
                // a named PASS merely by also printing a success marker.
                if line.starts_with("test result: ok. ")
                    || line.starts_with("test result: FAILED. ")
                {
                    cargo(line, self.known_suite.get_or_insert_default())?;
                } else if line.starts_with("Tests:") && line.ends_with(" total") {
                    jest(line, self.known_suite.get_or_insert_default())?;
                } else if line
                    .strip_prefix("Tests ")
                    .is_some_and(|row| row.trim_start().starts_with(|c: char| c.is_ascii_digit()))
                    && line.ends_with(')')
                {
                    vitest(line, self.known_suite.get_or_insert_default())?;
                } else if ["--- PASS: ", "--- FAIL: ", "--- SKIP: "]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
                {
                    go_verbose(line, self.known_suite.get_or_insert_default())?;
                } else if line.strip_prefix("1..").is_some_and(|plan| {
                    plan.split_whitespace()
                        .next()
                        .is_some_and(|count| count.parse::<u64>().is_ok())
                }) || line == "TAP version 13"
                    || self.tap.started
                {
                    self.tap
                        .line(text, self.known_suite.get_or_insert_default())?;
                } else if line.contains(" in ") {
                    let mut c = Counts::default();
                    pytest(line, &mut c)?;
                    if c != Counts::default()
                        || line.contains("no tests ran in ")
                        || line.contains("deselected in ")
                    {
                        self.known_suite.get_or_insert_default().combine(c)?;
                    }
                } else if line.starts_with('{') && line.contains("\"Action\"") {
                    let mut counts = Counts::default();
                    if go_json(line, &mut counts).unwrap_or(false) {
                        self.known_suite.get_or_insert_default().combine(counts)?;
                    }
                } else if line.ends_with("[no test files]")
                    || line.ends_with("[no tests to run]")
                    || line.starts_with("No tests found")
                    || line.starts_with("No test files found")
                    || line == "testing: warning: no tests to run"
                {
                    self.known_suite.get_or_insert_default();
                }
                let matched = match self.format.expectation() {
                    None => false,
                    Some(OutputMatch::Line(s)) => text == s,
                    Some(OutputMatch::Expression(_)) => {
                        self.expression.as_ref().unwrap().is_match(text)
                    }
                };
                if matched && self.witness.is_none() {
                    self.witness = Some(text.into());
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    pub fn finish(&self) -> Result<Counts> {
        self.tap.finish()?;
        Ok(if matches!(self.format, CheckProtocol::Auto { .. }) {
            self.known_suite.unwrap_or_default()
        } else {
            self.totals
        })
    }
}

impl Counts {
    pub fn combine(&mut self, other: Counts) -> Result<()> {
        self.add(other.passed, "pass")?;
        self.add(other.failed, "fail")?;
        self.add(other.skipped, "skip")
    }
}
