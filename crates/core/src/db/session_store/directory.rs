//! Directory rows contain the display fields needed before a session is opened.
use super::{GlobalDb, Result, SessionDb, Stores};
use crate::db::conversation_repo::{row_to_conversation, ConversationRow};
use rusqlite::{params_from_iter, types::Value, OptionalExtension};

#[derive(Default)]
pub struct DirectoryFilter<'a> {
    pub project: Option<&'a str>,
    pub workspace: Option<&'a str>,
    pub mode: Option<&'a str>,
    pub archived: Option<bool>,
    pub pinned: Option<bool>,
    pub nonempty: bool,
    pub exclude: Option<&'a str>,
}

pub struct DirectoryEntry {
    pub conversation: ConversationRow,
    pub incarnation: String,
    pub workspace_incarnation: String,
    pub first_prompt: Option<String>,
    pub latest_prompt: Option<String>,
    pub git_branch: Option<String>,
    pub transcript_bytes: i64,
    pub last_turn_status: Option<String>,
    pub content_revision: i64,
    pub(super) metadata_revision: i64,
    pub(super) stored_title: Option<String>,
}
const FIELDS: &str = "SELECT id, title, model, provider, workspace_path, project_id,
    research_mode, pinned, archived, created_at, updated_at, message_count, workspace_mode,
    incarnation, first_prompt, latest_prompt, git_branch, transcript_bytes, last_turn_status,
    content_revision, coalesce((SELECT b.parent_incarnation FROM deepseek_code_conversation_private_workspace_bindings b
        WHERE b.child_id=deepseek_code_conversations.id AND deepseek_code_conversations.project_id IS NULL),incarnation),metadata_revision
    FROM deepseek_code_conversations";
pub(super) fn display_title(stored: Option<String>, first_prompt: Option<&str>) -> Option<String> {
    if stored.as_deref().is_none_or(|title| title.trim().is_empty() || title.eq_ignore_ascii_case("CLI session")) {
        first_prompt.map(str::to_owned).or(stored)
    } else {
        stored
    }
}

fn entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<DirectoryEntry> {
    let mut conversation = row_to_conversation(row)?;
    let first_prompt: Option<String> = row.get(14)?;
    let stored_title = conversation.title.take();
    conversation.title = display_title(stored_title.clone(), first_prompt.as_deref());
    Ok(DirectoryEntry {
        stored_title,
        conversation,
        incarnation: row.get(13)?,
        first_prompt,
        latest_prompt: row.get(15)?,
        git_branch: row.get(16)?,
        transcript_bytes: row.get(17)?,
        last_turn_status: row.get(18)?,
        content_revision: row.get(19)?,
        workspace_incarnation: row.get(20)?,
        metadata_revision: row.get(21)?,
    })
}

pub(super) fn one(c: &rusqlite::Connection, id: &str) -> Result<Option<DirectoryEntry>> {
    Ok(c.query_row(&format!("{FIELDS} WHERE id=?1"), [id], entry)
        .optional()?)
}

pub(super) fn list(
    conn: &rusqlite::Connection,
    filter: DirectoryFilter<'_>,
) -> Result<Vec<DirectoryEntry>> {
    list_ordered(conn, filter, false)
}

fn list_ordered(
    conn: &rusqlite::Connection,
    filter: DirectoryFilter<'_>,
    descending_id: bool,
) -> Result<Vec<DirectoryEntry>> {
    let mut sql = String::from(FIELDS);
    let mut conditions = Vec::new();
    let mut args = Vec::<Value>::new();
    for (predicate, value) in [
        ("project_id=?", filter.project),
        ("workspace_mode=?", filter.mode),
        ("id<>?", filter.exclude),
    ] {
        if let Some(value) = value {
            conditions.push(predicate);
            args.push(value.to_owned().into());
        }
    }
    if let Some(workspace) = filter.workspace {
        // A Git worktree at the repository root can carry an empty final
        // component. The picker canonicalizes its input and drops that separator.
        conditions.push("(workspace_path=? OR workspace_path=?)");
        args.push(workspace.to_owned().into());
        args.push(format!("{workspace}{}", std::path::MAIN_SEPARATOR).into());
    }
    for (predicate, value) in [("archived=?", filter.archived), ("pinned=?", filter.pinned)] {
        if let Some(value) = value {
            conditions.push(predicate);
            args.push(i64::from(value).into());
        }
    }
    if filter.nonempty {
        conditions.push("message_count>0");
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    sql.push_str(" ORDER BY updated_at DESC,id");
    if descending_id {
        sql.push_str(" DESC");
    }

    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), entry)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
impl GlobalDb {
    pub fn list_sessions(&self, filter: DirectoryFilter<'_>) -> Result<Vec<DirectoryEntry>> {
        self.read(|c| list(c, filter))
    }
    pub(super) fn continuation_candidates(&self) -> Result<Vec<DirectoryEntry>> {
        self.read(|c| {
            list_ordered(
                c,
                DirectoryFilter {
                    mode: Some("code"),
                    archived: Some(false),
                    nonempty: true,
                    ..Default::default()
                },
                true,
            )
        })
    }
    pub fn conversation(&self, id: &str) -> Result<Option<ConversationRow>> {
        self.read_directory_row(id, |c| Ok(one(c, id)?.map(|r| r.conversation)))
    }
}
impl Stores {
    pub fn conversations(&self) -> Result<Vec<ConversationRow>> {
        Ok(self
            .global()
            .list_sessions(DirectoryFilter::default())?
            .into_iter()
            .map(|row| row.conversation)
            .collect())
    }

    /// An enumerated row can be deleted and its logical ID reused before selection.
    pub fn open_listed(&self, row: &DirectoryEntry) -> Result<SessionDb> {
        self.open_recorded(&row.conversation.id, &row.incarnation)
    }
}

pub struct ResumeEntry {
    pub conversation: ConversationRow,
    pub latest: Option<String>,
    pub branch: Option<String>,
    pub bytes: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentMatch {
    pub session_id: String,
    /// Where the match was found: `user`, `assistant`, `thinking`, or `tool:<name>`.
    pub source: String,
    /// Compact single-line snippet centered around the match.
    pub snippet: String,
}

fn extract_snippet(text: &str, needle: &str, max_chars: usize) -> String {
    let single_line: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if single_line.is_empty() {
        return String::new();
    }
    let lower_text = single_line.to_lowercase();
    let lower_needle = needle.to_lowercase();
    let match_char_idx = lower_text
        .find(&lower_needle)
        .map(|byte_idx| lower_text[..byte_idx].chars().count())
        .unwrap_or(0);
    let chars: Vec<char> = single_line.chars().collect();
    if chars.len() <= max_chars {
        return single_line;
    }
    let half = max_chars / 2;
    let start = match_char_idx.saturating_sub(half);
    let end = (start + max_chars).min(chars.len());
    let start = end.saturating_sub(max_chars);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

/// Build system-prompt instructions that describe the local SQLite session
/// database layout and table schemas for an AI-assisted database search session.
pub fn session_database_search_prompt(
    data_dir: &std::path::Path,
    workspace: &std::path::Path,
    all: bool,
    query: &str,
) -> String {
    let global_db = data_dir.join("global.db");
    let sessions_dir = data_dir.join("sessions");
    let scope = if all {
        "All workspaces".to_owned()
    } else {
        format!("Current workspace: {}", workspace.display())
    };
    format!(
        "\nYou are in a dedicated session database search mode launched from `/resume`.\n\
Your goal is to help the user locate past DeepSeek Code session(s) matching their query by inspecting the local SQLite databases in READ-ONLY mode.\n\
\n\
Search context:\n\
- User query: {query}\n\
- Scope: {scope}\n\
- Global directory database: {}\n\
- Per-session shard directory: {} (each session lives at `<sessions_dir>/<storage_key>/session.db`)\n\
\n\
Database schema reference:\n\
1. Global database (`global.db`):\n\
   - `deepseek_code_conversations`: `id`, `storage_key`, `incarnation`, `title`, `model`, `provider`, `workspace_path`, `project_id`, `workspace_mode`, `archived`, `created_at`, `updated_at`, `message_count`, `first_prompt`, `latest_prompt`, `git_branch`, `transcript_bytes`\n\
   - `deepseek_code_projects`: `id`, `name`, `path`, `created_at`, `updated_at`\n\
2. Per-session shard (`sessions/<storage_key>/session.db`):\n\
   - `deepseek_code_messages`: `id`, `conversation_id`, `role` ('user'|'assistant'|'system'), `content`, `thinking`, `created_at`, `is_compact_boundary`, `sort_order`\n\
   - `deepseek_code_tool_calls`: `id`, `message_id`, `name`, `input`, `output`, `is_error`, `sort_order`\n\
   - `deepseek_code_code_diffs`: `id`, `conversation_id`, `message_id`, `file_path`, `diff_content`, `created_at`\n\
\n\
Rules:\n\
- NEVER modify, delete, vacuum, or write to any database file. Always open SQLite in read-only mode (for example `sqlite3 -readonly` or Python `sqlite3.connect('file:...?mode=ro', uri=True)`).\n\
- Start by querying `deepseek_code_conversations` in `global.db` (filtering `archived = 0` and `message_count > 0`, plus `workspace_path` when scoped to the current workspace), then inspect relevant `<storage_key>/session.db` shards as needed using semantic variations, synonyms, file paths, tool outputs, or date ranges.\n\
- Present the best matching session(s) clearly with their `session_id`, title, updated time, why they match, and the exact `/resume <session_id>` command.\n",
        global_db.display(),
        sessions_dir.display(),
    )
}

impl Stores {
    pub fn resume_entries(
        &self,
        current: &str,
        workspace: Option<&std::path::Path>,
    ) -> Result<Vec<ResumeEntry>> {
        let original = workspace.map(|p| p.to_string_lossy().into_owned());
        let canonical = workspace
            .and_then(|p| p.canonicalize().ok())
            .map(|p| p.to_string_lossy().into_owned());
        let query = |workspace: Option<&str>| {
            self.global().list_sessions(DirectoryFilter {
                archived: Some(false),
                nonempty: true,
                exclude: Some(current),
                workspace,
                ..Default::default()
            })
        };
        let mut rows = query(original.as_deref())?;
        if rows.is_empty() {
            if let Some(canonical) = canonical
                .as_deref()
                .filter(|canonical| Some(*canonical) != original.as_deref())
            {
                rows = query(Some(canonical))?;
            }
        }
        Ok(rows
            .into_iter()
            .map(|row| ResumeEntry {
                conversation: row.conversation,
                latest: row.latest_prompt,
                branch: row.git_branch,
                bytes: row.transcript_bytes,
            })
            .collect())
    }

    pub fn record_git_branch(&self, id: &str, branch: &str) -> Result<()> {
        self.open_session(id)?
            .write(|w| w.set_git_branch(Some(branch)))
    }

    pub fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        let key = super::layout::storage_key(id)?;
        let _guards = self
            .resolved_key(&key)?
            .ok_or_else(|| anyhow::anyhow!("Session unavailable"))?;
        self.global().write_with_deadline("session name update",id,false,crate::db::STARTUP_WRITE_DEADLINE,|c| {
            anyhow::ensure!(c.execute("UPDATE deepseek_code_conversations SET title=?1, metadata_revision=metadata_revision+1,
                updated_at=CASE WHEN julianday(updated_at)>=julianday(?2) THEN updated_at ELSE ?2 END WHERE id=?3",
                rusqlite::params![title,chrono::Utc::now().to_rfc3339(),id])?==1,"Session unavailable");
            Ok(())
        })
    }

    /// Search message content, thinking text, and tool call inputs/outputs
    /// across the supplied session IDs in order, returning up to `max_results`.
    pub fn search_session_contents(
        &self,
        session_ids: &[String],
        query: &str,
        max_results: usize,
    ) -> Result<Vec<ContentMatch>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || max_results == 0 {
            return Ok(Vec::new());
        }
        let needle = trimmed.to_lowercase();
        let mut matches = Vec::new();
        for id in session_ids {
            if matches.len() >= max_results {
                break;
            }
            let Ok(Some(shard)) = self.open_current_session(id, None) else {
                continue;
            };
            let found = shard.read(|r| {
                let c = r.0;
                // First check messages (content and thinking), newest first.
                let msg: Option<(String, String, Option<String>)> = c
                    .query_row(
                        "SELECT role, content, thinking FROM deepseek_code_messages \
                         WHERE conversation_id=?1 \
                           AND (instr(lower(content), ?2) > 0 OR instr(lower(coalesce(thinking, '')), ?2) > 0) \
                         ORDER BY sort_order DESC, rowid DESC LIMIT 1",
                        rusqlite::params![id, &needle],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                if let Some((role, content, thinking)) = msg {
                    let (source, text) = if content.to_lowercase().contains(&needle) {
                        (role, content)
                    } else {
                        ("thinking".to_owned(), thinking.unwrap_or_default())
                    };
                    return Ok(Some(ContentMatch {
                        session_id: id.clone(),
                        source,
                        snippet: extract_snippet(&text, trimmed, 96),
                    }));
                }
                // Fallback: check tool call inputs/outputs in this session.
                let tool: Option<(String, Option<String>, Option<String>)> = c
                    .query_row(
                        "SELECT t.name, t.input, t.output \
                         FROM deepseek_code_tool_calls t \
                         JOIN deepseek_code_messages m ON m.id = t.message_id \
                         WHERE m.conversation_id=?1 \
                           AND (instr(lower(coalesce(t.input, '')), ?2) > 0 OR instr(lower(coalesce(t.output, '')), ?2) > 0) \
                         ORDER BY m.sort_order DESC, t.sort_order DESC LIMIT 1",
                        rusqlite::params![id, &needle],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                if let Some((name, input, output)) = tool {
                    let text = if output
                        .as_deref()
                        .is_some_and(|o| o.to_lowercase().contains(&needle))
                    {
                        output.unwrap_or_default()
                    } else {
                        input.unwrap_or_default()
                    };
                    return Ok(Some(ContentMatch {
                        session_id: id.clone(),
                        source: format!("tool:{name}"),
                        snippet: extract_snippet(&text, trimmed, 96),
                    }));
                }
                Ok(None)
            });
            if let Ok(Some(matched)) = found {
                matches.push(matched);
            }
        }
        Ok(matches)
    }
}

impl crate::db::DbManager {
    pub fn resume_entries(
        &self,
        current: &str,
        workspace: Option<&std::path::Path>,
    ) -> Result<Vec<ResumeEntry>> {
        let here = workspace.map(|p| p.canonicalize().unwrap_or_else(|_| p.to_owned()));
        self.with_conn(|c| {
            let mut result=Vec::new();
            for mut row in crate::db::conversation_repo::list_conversations(c)? {
                if row.id==current || row.archived || row.message_count==0 {continue;}
                if let Some(root)=&here {
                    if row.workspace_path.as_deref().map(std::path::Path::new).map(|p|p.canonicalize().unwrap_or_else(|_|p.to_owned())).as_ref()!=Some(root) { continue; }
                }
                if row.title.as_deref().is_none_or(|t|t.trim().is_empty()||t=="CLI session") {
                    let first:Option<String>=c.query_row("SELECT content FROM deepseek_code_messages WHERE conversation_id=?1 AND role='user' AND instr(content,?2)<>1 ORDER BY sort_order,rowid LIMIT 1",
                        [&row.id,crate::tools::background_shell::NOTIFICATION_START],|r|r.get(0)).optional()?;
                    row.title=first.as_deref().and_then(crate::db::conversation_repo::prompt_title);
                }
                let latest=c.query_row("SELECT content FROM deepseek_code_messages WHERE conversation_id=?1 AND role='user' ORDER BY created_at DESC LIMIT 1",[&row.id],|r|r.get(0)).optional()?;
                let branch=c.query_row("SELECT value FROM deepseek_code_peripheral_settings WHERE key=?1",[format!("cli.git-branch.{}",row.id)],|r|r.get(0)).optional()?;
                let bytes=c.query_row("SELECT (SELECT coalesce(sum(length(CAST(content AS BLOB))+coalesce(length(CAST(thinking AS BLOB)),0)),0) FROM deepseek_code_messages WHERE conversation_id=?1)
                     +(SELECT coalesce(sum(coalesce(length(CAST(t.input AS BLOB)),0)+coalesce(length(CAST(t.output AS BLOB)),0)),0) FROM deepseek_code_tool_calls t JOIN deepseek_code_messages m ON m.id=t.message_id WHERE m.conversation_id=?1)
                     +(SELECT coalesce(sum(length(CAST(t.extra_json AS BLOB))+coalesce(length(CAST(t.provider_reasoning_json AS BLOB)),0)+coalesce(length(CAST(t.response_blocks_json AS BLOB)),0)),0) FROM deepseek_code_message_trajectory_requests t JOIN deepseek_code_messages m ON m.id=t.message_id WHERE m.conversation_id=?1)",[&row.id],|r|r.get(0))?;
                result.push(ResumeEntry{conversation:row,latest,branch,bytes});
            }
            Ok(result)
        })?
    }

    pub fn record_git_branch(&self, id: &str, branch: &str) -> Result<()> {
        self.with_conn(|c| c.execute("INSERT INTO deepseek_code_peripheral_settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            rusqlite::params![format!("cli.git-branch.{id}"),branch]))??;
        Ok(())
    }
    pub fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        self.with_conn(|c| crate::db::conversation_repo::update_conversation_title(c, id, title))?
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn extract_snippet_handles_utf8_and_truncation() {
        let text = "这是一段很长的中文对话内容，里面包含关键字 HuLaSpark 注册流程 的详细说明，后面还有很多补充文字用于测试截断是否安全。";
        let snippet = extract_snippet(text, "hulaspark", 24);
        assert!(snippet.contains("HuLaSpark"), "snippet={snippet:?}");
        assert!(snippet.chars().count() <= 26, "snippet={snippet:?}");
    }

    #[test]
    fn database_search_prompt_includes_paths_and_schema() {
        let prompt = session_database_search_prompt(
            std::path::Path::new("/tmp/dc-data"),
            std::path::Path::new("/tmp/work"),
            false,
            "missing keyword",
        );
        assert!(prompt.contains("global.db"));
        assert!(prompt.contains("sessions"));
        assert!(prompt.contains("deepseek_code_conversations"));
        assert!(prompt.contains("deepseek_code_messages"));
        assert!(prompt.contains("deepseek_code_tool_calls"));
        assert!(prompt.contains("READ-ONLY"));
        assert!(prompt.contains("missing keyword"));
    }

    #[test]
    fn search_session_contents_matches_messages_thinking_and_tool_calls() {
        let temp = tempfile::tempdir().unwrap();
        let stores = Stores::open(temp.path()).unwrap();

        let s1 = stores
            .create(
                "11111111-1111-4111-8111-111111111111",
                super::super::CreateOptions {
                    title: Some("Generic title 1".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        s1.write(|w| {
            w.0.execute(
                "INSERT INTO deepseek_code_messages(id, conversation_id, role, content, thinking, created_at, sort_order) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
                rusqlite::params![
                    "m1",
                    "11111111-1111-4111-8111-111111111111",
                    "user",
                    "Please debug the QuantumFlux capacitor timeout",
                    Option::<String>::None,
                    "2026-12-01T00:00:01Z",
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let s2 = stores
            .create(
                "22222222-2222-4222-8222-222222222222",
                super::super::CreateOptions {
                    title: Some("Generic title 2".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        s2.write(|w| {
            w.0.execute(
                "INSERT INTO deepseek_code_messages(id, conversation_id, role, content, thinking, created_at, sort_order) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
                rusqlite::params![
                    "m2",
                    "22222222-2222-4222-8222-222222222222",
                    "assistant",
                    "Done checking.",
                    Some("Internal note about NebulaShard compaction"),
                    "2026-12-01T00:00:02Z",
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let ids = vec![
            "11111111-1111-4111-8111-111111111111".to_owned(),
            "22222222-2222-4222-8222-222222222222".to_owned(),
        ];

        let m_content = stores
            .search_session_contents(&ids, "quantumflux", 10)
            .unwrap();
        assert_eq!(m_content.len(), 1);
        assert_eq!(m_content[0].session_id, ids[0]);
        assert_eq!(m_content[0].source, "user");
        assert!(m_content[0].snippet.contains("QuantumFlux"));

        let m_thinking = stores
            .search_session_contents(&ids, "nebulashard", 10)
            .unwrap();
        assert_eq!(m_thinking.len(), 1);
        assert_eq!(m_thinking[0].session_id, ids[1]);
        assert_eq!(m_thinking[0].source, "thinking");
        assert!(m_thinking[0].snippet.contains("NebulaShard"));

        let m_none = stores
            .search_session_contents(&ids, "definitely-not-present", 10)
            .unwrap();
        assert!(m_none.is_empty());
    }
}
