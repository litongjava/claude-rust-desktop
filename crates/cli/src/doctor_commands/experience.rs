use crate::plugins_panel::{context_label, stats_table, StatsRow, StatsStyle};
use crate::session::Session;
use anyhow::Result;
use chrono::{DateTime, Utc};
use deepseek_code_core::{
    experience::{self, Scan},
    prompt::experience_reminder,
    services::skill_usage::{estimate_tokens, relative_day, Usage},
};
use std::{collections::BTreeMap, path::Path};

pub(super) fn rows(session: &Session, style: StatsStyle) -> Result<Vec<String>> {
    let workspace = &session.workspace;
    if experience::is_internal_workspace(workspace, &session.paths.layout().workspaces()) {
        return Ok(vec![
            "Experience is not indexed in internal draft workspaces.".into(),
        ]);
    }
    let enabled = experience::enabled(&crate::services::context(&session.paths)?);
    let scan = experience::scan(workspace);
    let now = Utc::now();
    let usage = session
        .store
        .db
        .experience_usage(workspace, &scan.entries, now, || false)?;
    Ok(report(
        workspace,
        scan,
        enabled,
        &usage.by_path,
        usage.failed_sessions,
        now,
        style,
    ))
}

/// The entry's file as the table shows it: the path below its
/// `.agents/experience/` directory, after the subdirectory that holds it.
fn file_label(relative_path: &str) -> String {
    let path = relative_path.replace(char::is_control, "?");
    match path.split_once(&format!("{}/", experience::DIRECTORY)) {
        Some((scope, file)) => format!("{scope}{file}"),
        None => path,
    }
}

fn report(
    workspace: &Path,
    mut scan: Scan,
    enabled: bool,
    usage: &BTreeMap<String, Usage>,
    failed_sessions: usize,
    now: DateTime<Utc>,
    style: StatsStyle,
) -> Vec<String> {
    let lines = experience::index_lines(&scan.entries);
    let indexed = if enabled {
        lines
            .iter()
            .take_while(|line| line.starts_with("- "))
            .count()
    } else {
        0
    };
    let context = if enabled {
        estimate_tokens(&experience_reminder(&lines))
    } else {
        0
    };
    let mut rows = Vec::new();
    if failed_sessions > 0 {
        let noun = if failed_sessions == 1 {
            "session"
        } else {
            "sessions"
        };
        rows.push(format!("Read statistics are incomplete: {failed_sessions} unreadable {noun} skipped. Counts and dates reflect readable sessions only."));
        rows.push(String::new());
    }
    rows.push(format!(
        "Experience index for a new session: {} \u{b7} {indexed}/{} entries listed \u{b7} ~{context} context tokens",
        if enabled { "on" } else { "off" },
        scan.entries.len()
    ));
    rows.push(String::new());
    if scan.entries.is_empty() {
        rows.push("No valid experience entries found in .agents/experience/.".into());
    } else {
        rows.push("Experience entries in this workspace".to_owned());
        rows.push(String::new());
        let table: Vec<StatsRow> = scan
            .entries
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let stats = usage.get(&entry.relative_path).cloned().unwrap_or_default();
                StatsRow {
                    name: entry.name.replace(char::is_control, "?"),
                    origin: file_label(&entry.relative_path),
                    context: if i < indexed {
                        context_label(estimate_tokens(&lines[i]))
                    } else {
                        "-".to_owned()
                    },
                    tokens: if stats.tokens_7d == 0 {
                        "-".to_owned()
                    } else {
                        format!("~{}", stats.tokens_7d)
                    },
                    count: stats.uses,
                    last: if failed_sessions > 0 && stats.last_used.is_none()
                        || stats.uses > 0 && stats.last_used.is_none()
                    {
                        "unknown".into()
                    } else {
                        relative_day(stats.last_used, now)
                    },
                }
            })
            .collect();
        rows.extend(stats_table(
            style,
            [
                "entry",
                "file",
                "context",
                "7d tokens",
                "reads",
                "last read",
            ],
            &table,
            // Keeps the table within 100 columns.
            (28, 28),
        ));
        rows.push(String::new());
        rows.push("  context = this entry's line in the experience index, included in the first message of each new session".to_owned());
        rows.push(if enabled {
            "  (dash = past the index limit, costs nothing; the full entry loads only when it is read)".to_owned()
        } else {
            "  (dash = Experience is off, so no entry is listed; the full entry loads only when it is read)".to_owned()
        });
        rows.push("  7d tokens = estimated output of successful Read calls on the entry over the last 7 days of sessions on this machine".to_owned());
        rows.push(String::new());
        let unread = scan
            .entries
            .iter()
            .take(indexed)
            .filter(|entry| {
                usage
                    .get(&entry.relative_path)
                    .is_none_or(|stats| stats.uses == 0)
            })
            .count();
        if unread > 0 && failed_sessions == 0 {
            let noun = if unread == 1 { "entry" } else { "entries" };
            let action = match style {
                StatsStyle::Print => "Turn Experience off in /config",
                StatsStyle::Panel { .. } => "Turn off Experience in /config",
            };
            rows.push(style.summary(&format!(
                "{unread} {noun} listed but never read. Each one adds to the index of every new session. {action}, or delete entries that no longer apply."
            )));
            rows.push(String::new());
        }
    }
    scan.skipped.sort();
    if !scan.skipped.is_empty() {
        rows.push("Skipped files".to_owned());
        rows.push(String::new());
        for (path, reason) in scan.skipped {
            let path = path
                .strip_prefix(workspace)
                .unwrap_or(&path)
                .to_string_lossy();
            rows.push(format!(
                "  {}: {reason}",
                path.replace(char::is_control, "?")
            ));
        }
    }
    while rows.last().is_some_and(|row| row.is_empty()) {
        rows.pop();
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn experience_doctor_shows_index_cost_reads_and_safe_skip_reasons() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(experience::DIRECTORY);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.md"),
            "---\nname: alpha\ndescription: symptom\n---\nPRIVATE BODY",
        )
        .unwrap();
        std::fs::write(dir.join("bad.md"), "PRIVATE INVALID CONTENT").unwrap();
        let scan = || experience::scan(root.path());
        let lines = experience::index_lines(&scan().entries);
        let total = estimate_tokens(&experience_reminder(&lines));
        let listing = estimate_tokens(&lines[0]);
        let now = Utc::now();
        let usage = BTreeMap::from([(
            ".agents/experience/a.md".into(),
            Usage {
                uses: 2,
                tokens_7d: 11,
                last_used: Some(now),
            },
        )]);
        let rows = report(root.path(), scan(), true, &usage, 1, now, StatsStyle::Print);
        let text = rows.join("\n");
        assert!(text.contains(&format!("1/1 entries listed · ~{total} context tokens")));
        assert!(text.contains("Read statistics are incomplete: 1 unreadable session skipped"));
        let header = rows
            .iter()
            .position(|row| row.trim_start().starts_with("entry"))
            .unwrap();
        assert_eq!(
            rows[header], "  entry  file  context  7d tokens  reads  last read",
            "{text}"
        );
        let fields: Vec<&str> = rows[header + 1].split_whitespace().collect();
        let context = if listing < 20 {
            vec!["<", "20"]
        } else {
            vec![]
        };
        let mut expected = vec!["alpha", "a.md"];
        if context.is_empty() {
            expected.push(Box::leak(format!("~{listing}").into_boxed_str()));
        } else {
            expected.extend(context);
        }
        expected.extend(["~11", "2\u{d7}", "today"]);
        assert_eq!(fields, expected, "{text}");
        assert!(text.contains("Skipped files"));
        assert!(text.contains("  .agents/experience/bad.md: missing frontmatter"));
        assert!(!text.contains("PRIVATE"));
        // Incomplete history never recommends deleting entries.
        assert!(!text.contains("never read"), "{text}");

        let complete = report(
            root.path(),
            scan(),
            true,
            &BTreeMap::new(),
            0,
            now,
            StatsStyle::Print,
        )
        .join("\n");
        assert!(
            complete.contains("1 entry listed but never read."),
            "{complete}"
        );
        let panel = report(
            root.path(),
            scan(),
            true,
            &BTreeMap::new(),
            0,
            now,
            StatsStyle::Panel { notice: false },
        )
        .join("\n");
        assert!(
            panel.contains("  Entry  File  Context  7d tokens  Reads  Last read"),
            "{panel}"
        );
        assert!(
            panel.contains("\u{2139} 1 entry listed but never read."),
            "{panel}"
        );

        let off = report(
            root.path(),
            scan(),
            false,
            &usage,
            0,
            now,
            StatsStyle::Print,
        );
        let off_text = off.join("\n");
        assert!(off_text.contains("off · 0/1 entries listed · ~0 context tokens"));
        assert!(off_text.contains("dash = Experience is off"), "{off_text}");
        let header = off
            .iter()
            .position(|row| row.trim_start().starts_with("entry"))
            .unwrap();
        assert_eq!(
            off[header + 1].split_whitespace().collect::<Vec<_>>(),
            ["alpha", "a.md", "-", "~11", "2\u{d7}", "today"]
        );
    }

    #[test]
    fn file_labels_drop_the_experience_directory() {
        assert_eq!(file_label(".agents/experience/a.md"), "a.md");
        assert_eq!(file_label("docs/.agents/experience/b.md"), "docs/b.md");
    }

    #[test]
    fn an_index_over_the_limit_lists_and_charges_no_entry() {
        let entries = (0..=experience::MAX_ENTRIES)
            .map(|n| experience::Entry {
                name: n.to_string(),
                description: "symptom".into(),
                relative_path: format!(".agents/experience/{n}.md"),
            })
            .collect();
        let text = report(
            Path::new("."),
            Scan {
                entries,
                skipped: vec![],
            },
            true,
            &BTreeMap::new(),
            0,
            Utc::now(),
            StatsStyle::Print,
        );
        let limit = experience::MAX_ENTRIES;
        let joined = text.join("\n");
        // Past the limit the index is one line pointing at Grep, not an
        // arbitrary first part of the list, so no entry costs context.
        assert!(joined.contains(&format!("0/{} entries listed", limit + 1)), "{joined}");
        for n in [0, limit] {
            let row = text
                .iter()
                .find(|row| row.trim_start().starts_with(&format!("{n} ")))
                .unwrap();
            assert_eq!(row.split_whitespace().nth(2), Some("-"), "{row}");
        }
        assert!(!joined.contains("entries listed but never read"), "{joined}");
    }
}
