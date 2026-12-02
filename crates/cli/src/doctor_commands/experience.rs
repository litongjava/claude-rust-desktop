use crate::session::Session;
use anyhow::Result;
use chrono::{DateTime, Utc};
use deepseek_code_core::{
    experience::{self, Scan},
    prompt::experience_reminder,
    services::skill_usage::{estimate_tokens, relative_day, Usage},
};
use std::{collections::BTreeMap, path::Path};

pub(super) fn rows(session: &Session) -> Result<Vec<String>> {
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
    ))
}

fn report(
    workspace: &Path,
    mut scan: Scan,
    enabled: bool,
    usage: &BTreeMap<String, Usage>,
    failed_sessions: usize,
    now: DateTime<Utc>,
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
    let mut rows = vec![format!(
        "Experience index for a new session: {} · {indexed}/{} entries listed · ~{context} context tokens",
        if enabled { "on" } else { "off" }, scan.entries.len()
    )];
    if failed_sessions > 0 {
        rows.push(format!(
            "Partial read history: {failed_sessions} session(s) could not be read."
        ));
    }
    if scan.entries.is_empty() {
        rows.push("No valid experience entries found in .agents/experience/.".into());
    } else {
        rows.push("Reads count successful recorded Read tool calls; 7d tokens estimate their output, not billed usage.".into());
    }
    for (i, entry) in scan.entries.iter().enumerate() {
        let stats = usage.get(&entry.relative_path).cloned().unwrap_or_default();
        let listing = if i < indexed {
            format!("~{} context tokens", estimate_tokens(&lines[i]))
        } else if !enabled {
            "not indexed (off)".into()
        } else {
            "omitted (index limit)".into()
        };
        let path = entry.relative_path.replace(char::is_control, "?");
        rows.push(format!("{}  ({path})", entry.name));
        rows.push(format!(
            "  {listing} · 7d tokens: ~{} · reads: {} · last read: {}",
            stats.tokens_7d,
            stats.uses,
            if stats.uses > 0 && stats.last_used.is_none() {
                "unknown".into()
            } else {
                relative_day(stats.last_used, now)
            }
        ));
    }
    scan.skipped.sort();
    for (path, reason) in scan.skipped {
        let path = path
            .strip_prefix(workspace)
            .unwrap_or(&path)
            .to_string_lossy();
        rows.push(format!(
            "Skipped {}: {reason}",
            path.replace(char::is_control, "?")
        ));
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
        let text = report(root.path(), scan(), true, &usage, 1, now).join("\n");
        assert!(text.contains(&format!("1/1 entries listed · ~{total} context tokens")));
        assert!(text.contains(&format!(
            "~{listing} context tokens · 7d tokens: ~11 · reads: 2 · last read: today"
        )));
        assert!(text.contains("Partial read history: 1"));
        assert!(text.contains("bad.md: missing frontmatter"));
        assert!(!text.contains("PRIVATE"));
        let off = report(root.path(), scan(), false, &usage, 0, now).join("\n");
        assert!(off.contains("off · 0/1 entries listed · ~0 context tokens"));
        assert!(off.contains("not indexed (off) · 7d tokens: ~11 · reads: 2"));
    }

    #[test]
    fn experience_doctor_does_not_charge_an_omitted_index_line() {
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
        )
        .join("\n");
        let limit = experience::MAX_ENTRIES;
        assert!(text.contains(&format!("{limit}/{} entries listed", limit + 1)));
        assert_eq!(text.matches("omitted (index limit)").count(), 1);
    }
}
