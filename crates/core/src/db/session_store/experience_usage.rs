//! Attribute recorded Read results to the exact paths in the current experience index.
use super::Stores;
use crate::{experience::Entry, services::skill_usage::Usage};
use anyhow::{ensure, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub struct ExperienceUsage {
    /// Keys are the scanned entries' workspace-relative paths; absent means no recorded reads.
    pub by_path: BTreeMap<String, Usage>,
    pub failed_sessions: usize,
}

impl Stores {
    pub fn experience_usage(
        &self,
        workspace: &Path,
        entries: &[Entry],
        now: DateTime<Utc>,
        cancelled: impl Fn() -> bool,
    ) -> Result<ExperienceUsage> {
        let mut result = ExperienceUsage::default();
        if entries.is_empty() {
            return Ok(result);
        }
        let root = std::path::absolute(workspace)?;
        let targets = entries
            .iter()
            .map(|entry| {
                (
                    dunce::simplified(&root).join(&entry.relative_path),
                    entry.relative_path.as_str(),
                )
            })
            .collect();
        let failures = self.scan_usage_shards(
            Default::default(),
            &cancelled,
            |row, read| {
                snapshot(
                    read.0,
                    row.conversation.workspace_path.as_deref().map(Path::new),
                    &targets,
                    now,
                    &cancelled,
                )
            },
            |partial| {
                for (path, current) in partial {
                    let total = result.by_path.entry(path).or_default();
                    total.uses += current.uses;
                    total.last_used = total.last_used.max(current.last_used);
                    total.tokens_7d += current.tokens_7d;
                }
            },
        )?;
        result.failed_sessions = failures.len();
        Ok(result)
    }
}

fn snapshot(
    conn: &Connection,
    session_root: Option<&Path>,
    targets: &BTreeMap<PathBuf, &str>,
    now: DateTime<Utc>,
    cancelled: &impl Fn() -> bool,
) -> Result<BTreeMap<String, Usage>> {
    let mut usage = BTreeMap::<String, Usage>::new();
    // No per-call timestamp is stored. Prefer the triggering request over the start
    // of its assistant message, which may span several requests. Forked requests
    // reference the original session; the copy is not another physical read.
    let mut stmt = conn.prepare(
        "SELECT t.input, length(CAST(t.output AS BLOB)), r.ended_at_ms, m.created_at
         FROM deepseek_code_tool_calls t JOIN deepseek_code_messages m ON m.id=t.message_id
         LEFT JOIN deepseek_code_model_requests r ON r.id=t.request_id
         WHERE t.name='Read' AND t.is_error=0 AND t.output IS NOT NULL AND r.origin_session IS NULL",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        ensure!(!cancelled(), "Usage scan cancelled");
        let input: Option<&str> = row.get_ref(0)?.as_str_or_null()?;
        let Some(input) =
            input.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        else {
            continue;
        };
        let Some(path) = input["file_path"].as_str().map(Path::new) else {
            continue;
        };
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(root) = session_root.filter(|root| root.is_absolute()) {
            root.join(path)
        } else {
            continue;
        };
        let Some(&relative) = targets.get(dunce::simplified(&path)) else {
            continue;
        };
        let entry = usage.entry(relative.to_owned()).or_default();
        entry.uses += 1;
        let at = row
            .get::<_, Option<i64>>(2)?
            .and_then(DateTime::from_timestamp_millis)
            .or_else(|| {
                DateTime::parse_from_rfc3339(row.get_ref(3).ok()?.as_str().ok()?)
                    .ok()
                    .map(|at| at.to_utc())
            });
        if let Some(at) = at {
            entry.last_used = entry.last_used.max(Some(at));
            if (now - Duration::days(7)..=now).contains(&at) {
                entry.tokens_7d += row.get::<_, u64>(1)?.div_ceil(4);
            }
        }
    }
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::json;

    #[test]
    fn attributes_reads_by_workspace_and_returns_partial_totals() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let stores = Stores::open(temp.path())?;
        let here = temp.path().join("project");
        let other = temp.path().join("other-project");
        let relative = ".agents/experience/same.md";
        let child = format!("child/{relative}");
        let entries = [relative, &child].map(|path| Entry {
            name: path.into(),
            description: String::new(),
            relative_path: path.into(),
        });
        let now = Utc::now();
        for (id, root) in [("here", &here), ("other", &other)] {
            stores.create(id, Default::default())?;
            stores.fixture_directory(|c| {
                c.execute(
                    "UPDATE deepseek_code_conversations SET workspace_path=?1 WHERE id=?2",
                    params![root.to_str().unwrap(), id],
                )
            })??;
            stores.fixture_history_write(id, |c| {
                for (i, (path, at, error, output)) in [
                    (PathBuf::from(relative), now - Duration::days(8), false, Some("old")),
                    (PathBuf::from(&child), now, false, Some("child")),
                    (here.join(relative), now - Duration::days(7), false, Some("你好")),
                    (here.join(relative), now, true, Some("error")),
                    (here.join(relative), now, false, None),
                ].into_iter().enumerate() {
                    let key = i.to_string();
                    c.execute("INSERT INTO deepseek_code_messages(id,conversation_id,role,content,created_at,sort_order) VALUES(?1,?2,'assistant','',?3,0)", params![key, id, at.to_rfc3339()])?;
                    c.execute("INSERT INTO deepseek_code_tool_calls(id,message_id,name,input,output,is_error,sort_order) VALUES(?1,?1,'Read',?2,?3,?4,0)", params![key, json!({"file_path":path}).to_string(), output, error])?;
                }
                Ok(())
            })?;
        }
        let broken = stores.create("broken", Default::default())?;
        std::fs::rename(
            stores.sessions().join(&broken.key).join("session.db"),
            temp.path().join("unavailable.db"),
        )?;
        let report = stores.experience_usage(&here, &entries, now, || false)?;
        assert_eq!(report.failed_sessions, 1);
        assert_eq!(report.by_path[relative].uses, 3);
        assert_eq!(
            report.by_path[relative].last_used,
            Some(now - Duration::days(7))
        );
        assert_eq!(report.by_path[relative].tokens_7d, 4);
        assert_eq!(report.by_path[&child].uses, 1);
        assert_eq!(report.by_path[&child].tokens_7d, 2);
        Ok(())
    }
}
