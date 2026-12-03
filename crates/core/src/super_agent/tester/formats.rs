//! Evidence from complete test-runner summaries. Never count filenames, collection
//! notices, package success, or a zero exit status as an executed test.
use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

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
    pub suite_failed: bool,
}

impl Counts {
    pub fn executed(self) -> u64 {
        self.passed + self.failed
    }
    fn add(&mut self, count: u64, status: &str) -> Result<()> {
        let sum = self.passed + self.failed + self.skipped;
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
        sum.checked_add(count).context("Invalid test total")?;
        *slot += count;
        Ok(())
    }
}

pub(super) fn normalize(text: &str) -> String {
    static ANSI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    ANSI.replace_all(text, "")
        .replace('\x0f', "")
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
            totals.suite_failed = true;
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
fn pytest(line: &str, totals: &mut Counts) -> Result<bool> {
    static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(\d+ [a-z]+(?:, \d+ [a-z]+)*) in [0-9.]+s(?: \([0-9:]+\))?$").unwrap()
    });
    if let Some(row) = SUMMARY.captures(line.trim_matches('=').trim()) {
        for field in row[1].split(", ") {
            counter(field, totals)?;
        }
        return Ok(true);
    }
    Ok(false)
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
    } else if action == "fail" && record["Package"].is_string() {
        totals.suite_failed = true;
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
    declared: bool,
    error: Option<String>,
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
        if self.started && line == "---" {
            self.diagnostic = true;
            return Ok(());
        }
        if line.starts_with("Bail out!") {
            totals.suite_failed = true;
            return Ok(());
        }
        if indent == 0 && line.starts_with("TAP version ") {
            if self.declared {
                self.finish()?;
            } else {
                *totals = Counts::default();
                self.error = None;
            }
            self.declared = true;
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
            self.declared = true;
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
                totals.suite_failed = true;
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
                if name == b"testsuite" || name == b"testsuites" {
                    for attr in tag.attributes() {
                        let attr = attr?;
                        if matches!(attr.key.as_ref(), b"failures" | b"errors")
                            && std::str::from_utf8(&attr.value)?.parse::<u64>()? > 0
                        {
                            totals.suite_failed = true;
                        }
                    }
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
    expected: Option<OutputMatch>,
    totals: Option<Counts>,
    // libtest can print arbitrary captured stdout before its final footer.
    cargo_frame: bool,
    previous_suites: Option<Counts>,
    tap: Tap,
    tap_counts: Counts,
    expression: Option<Regex>,
    pub witness: Option<String>,
}
impl Parser {
    pub fn new(expected: &Option<OutputMatch>) -> Result<Self> {
        let expression = match expected {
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
            expected: expected.clone(),
            totals: None,
            cargo_frame: false,
            previous_suites: None,
            tap_counts: Counts::default(),
            tap: Tap::default(),
            expression,
            witness: None,
        })
    }
    pub fn line(&mut self, text: &str) -> Result<()> {
        let line = text.trim();
        let matched = match &self.expected {
            Some(OutputMatch::Line(s)) => text == s,
            Some(OutputMatch::Expression(_)) => self.expression.as_ref().unwrap().is_match(text),
            None => false,
        };
        if matched && self.witness.is_none() {
            self.witness = Some(text.into());
        }
        if self.tap.diagnostic {
            return self.tap.line(text, &mut self.tap_counts);
        }
        if line
            .strip_prefix("running ")
            .and_then(|s| s.split_once(' '))
            .is_some_and(|(n, unit)| n.parse::<u64>().is_ok() && matches!(unit, "test" | "tests"))
        {
            self.previous_suites = self.finish()?;
            self.totals = None;
            self.tap = Tap::default();
            self.tap_counts = Counts::default();
            self.cargo_frame = true;
        } else if line.starts_with("test result: ok. ") || line.starts_with("test result: FAILED. ")
        {
            let mut counts = Counts::default();
            cargo(line, &mut counts)?;
            if self.cargo_frame {
                self.totals = Some(counts);
                self.tap = Tap::default();
                self.tap_counts = Counts::default();
            } else {
                self.totals.get_or_insert_default().combine(counts)?;
            }
        } else if self.cargo_frame && self.totals.is_none() {
            // Output from individual tests is not a runner summary.
        } else if line.starts_with("Tests:") && line.ends_with(" total") {
            jest(line, self.totals.get_or_insert_default())?;
        } else if line
            .strip_prefix("Tests ")
            .is_some_and(|s| s.trim_start().starts_with(|c: char| c.is_ascii_digit()))
            && line.ends_with(')')
        {
            vitest(line, self.totals.get_or_insert_default())?;
        } else if (line.starts_with("Test Suites:") || line.starts_with("Test Files "))
            && line
                .split_whitespace()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|p| {
                    p[0].parse::<u64>().is_ok_and(|n| n > 0)
                        && p[1].trim_end_matches(',') == "failed"
                })
            || line.starts_with("FAIL\t")
        {
            self.totals.get_or_insert_default().suite_failed = true;
        } else if ["--- PASS: ", "--- FAIL: ", "--- SKIP: "]
            .iter()
            .any(|s| line.starts_with(s))
        {
            go_verbose(line, self.totals.get_or_insert_default())?;
        } else if line.starts_with('{') && line.contains("\"Action\"") {
            let mut c = Counts::default();
            if go_json(line, &mut c).unwrap_or(false) {
                self.totals.get_or_insert_default().combine(c)?;
            }
        } else if line.contains(" in ") {
            let mut c = Counts::default();
            if pytest(line, &mut c)?
                || line
                    .trim_matches('=')
                    .trim()
                    .starts_with("no tests ran in ")
            {
                self.totals.get_or_insert_default().combine(c)?;
            }
        } else if line.ends_with("[no test files]")
            || line.ends_with("[no tests to run]")
            || line.starts_with("No tests found")
            || line.starts_with("No test files found")
            || line == "testing: warning: no tests to run"
        {
            self.totals.get_or_insert_default();
        } else {
            if let Err(error) = self.tap.line(text, &mut self.tap_counts) {
                self.tap.error.get_or_insert_with(|| error.to_string());
            }
        }
        Ok(())
    }
    pub fn finish(&self) -> Result<Option<Counts>> {
        let mut totals = None;
        self.append(&mut totals)?;
        Ok(totals)
    }
    pub fn append(&self, totals: &mut Option<Counts>) -> Result<()> {
        if let Some(c) = self.previous_suites {
            totals.get_or_insert_default().combine(c)?;
        }
        if let Some(c) = self.totals {
            totals.get_or_insert_default().combine(c)?;
        }
        if self.tap.declared || self.tap_counts.suite_failed {
            if let Some(error) = &self.tap.error {
                bail!("{error}");
            }
            self.tap.finish()?;
            totals.get_or_insert_default().combine(self.tap_counts)?;
        }
        Ok(())
    }
}

impl Counts {
    pub fn combine(&mut self, other: Counts) -> Result<()> {
        self.suite_failed |= other.suite_failed;
        self.add(other.passed, "pass")?;
        self.add(other.failed, "fail")?;
        self.add(other.skipped, "skip")
    }
}
