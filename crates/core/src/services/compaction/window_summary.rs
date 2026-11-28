//! Deterministic summary of a physically selected, consolidated session prefix.
use super::microcompact::{
    notice_status, notification, pending_notice, result_fields, tool_outcome, tool_target,
    unfinished, ToolOutcome,
};
use crate::db::{message_repo::ToolCallRow, session_store::SessionRead};
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

// UTF-8 bytes, excluding the storage layer's fixed boundary label. Unfinished
// items are never clipped. If protected lines alone exceed this budget, the
// caller retains the existing window instead of sealing a lossy boundary.
const SUMMARY_BYTES: usize = 16 * 1024;
const TARGET_BYTES: usize = 1024;
const DIAGNOSTIC_BYTES: usize = 2048;
const OMITTED: &str = "\n[…]\n";

fn excerpt(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    let half = (budget - OMITTED.len()) / 2;
    format!(
        "{}{OMITTED}{}",
        &text[..text.floor_char_boundary(half)],
        &text[text.ceil_char_boundary(text.len() - half)..]
    )
}

// The caller already knows this result failed. Select diagnostic lines within
// a long log before spending the remainder on its beginning and end.
fn diagnostic(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    let mut lines = String::new();
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if ["error", "fatal", "failed", "exception", "exit code"]
            .iter()
            .any(|s| lower.contains(s))
        {
            let room = budget / 2 - lines.len();
            if room <= OMITTED.len() + 1 {
                break;
            }
            lines.push_str(&excerpt(line, room - 1));
            lines.push('\n');
        }
    }
    lines.push_str(&excerpt(text, budget - lines.len()));
    lines
}

fn failure(call: &str, code: Option<i64>, raw: &str, fields: &Value, hook: &str) -> String {
    let mut text = call.to_owned();
    if let Some(code) = code {
        text.push_str(&format!(" (exit code {code})"));
    }
    let streams: Vec<_> = ["error", "stderr", "stdout", "content", "message"]
        .iter()
        .filter_map(|key| fields[*key].as_str())
        .chain(fields["error"]["message"].as_str())
        .chain(Some(hook.trim_start_matches(['\r', '\n'])))
        .filter(|s| !s.is_empty())
        .collect();
    text.push('\n');
    if streams.is_empty() {
        text.push_str(&diagnostic(raw, DIAGNOSTIC_BYTES));
    } else {
        // Satisfy short streams first so their unused share stays available
        // to longer ones. Render in the producer's original order.
        let mut order: Vec<_> = (0..streams.len()).collect();
        order.sort_by_key(|&i| streams[i].len());
        let mut budgets = vec![0; streams.len()];
        let mut available = DIAGNOSTIC_BYTES;
        for (n, i) in order.into_iter().enumerate() {
            budgets[i] = streams[i].len().min(available / (streams.len() - n));
            available -= budgets[i];
        }
        for (stream, budget) in streams.into_iter().zip(budgets) {
            text.push_str(&diagnostic(stream, budget));
            text.push('\n');
        }
    }
    text
}

// Stored only on a local boundary. A later pressure pass can shed its
// successful steps and update its todos without parsing the rendered Markdown.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Summary {
    context: Vec<String>,
    previous: Vec<String>,
    completed: Vec<String>,
    verified: Vec<String>,
    remaining: Vec<String>,
    #[serde(default)]
    launches: BTreeMap<String, String>,
    notices: BTreeMap<String, String>,
    todos: Vec<String>,
    tasks: BTreeMap<String, String>,
    failures: Vec<String>,
}

fn item_text(item: &Value) -> String {
    let details: Vec<_> = ["id", "subject", "description", "content", "activeForm"]
        .iter()
        .filter_map(|key| item[*key].as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if details.is_empty() {
        item.to_string()
    } else {
        details.join("\n")
    }
}

impl Summary {
    fn task(&mut self, task: &Value) {
        if let Some(id) = task["id"].as_str().or_else(|| task["task_id"].as_str()) {
            if unfinished(task["status"].as_str()) {
                self.tasks.insert(id.to_owned(), item_text(task));
            } else if task["status"].is_string() || task["deleted"] == true {
                self.tasks.remove(id);
                self.launches.remove(id);
            }
        }
    }

    fn tool(&mut self, row: ToolCallRow) {
        let args: Value =
            serde_json::from_str(row.input.as_deref().unwrap_or("")).unwrap_or(Value::Null);
        let call = match tool_target(&args).or_else(|| args["notebook_path"].as_str()) {
            Some(target) => format!("{} {}", row.name, excerpt(target, TARGET_BYTES)),
            None => row.name.clone(),
        };
        let Some(raw) = row.output else {
            let lines = if row.is_error {
                &mut self.failures
            } else {
                &mut self.remaining
            };
            lines.push(format!("{call} (no result recorded)"));
            return;
        };
        let (fields, hook) = result_fields(&raw);
        let name = crate::permissions::patterns::canonical_tool_name(&row.name);
        if matches!(name, "TaskGet" | "TaskCreate" | "TaskUpdate" | "TaskStop") && !row.is_error {
            self.task(&fields);
        }
        let outcome = tool_outcome(name, row.is_error, &fields);
        if let ToolOutcome::Failed(code) = outcome {
            self.failures
                .push(failure(&call, code, &raw, &fields, hook));
            return;
        }
        match name {
            "TodoRead" | "TodoWrite" => {
                let todos = fields
                    .get("todos")
                    .or_else(|| args.get("todos").filter(|_| row.name == "TodoWrite"));
                if let Some(todos) = todos.and_then(Value::as_array) {
                    self.todos = todos
                        .iter()
                        .filter(|t| unfinished(t["status"].as_str()))
                        .map(item_text)
                        .collect();
                }
            }
            "TaskList" => {
                if let Some(tasks) = fields["tasks"].as_array() {
                    for task in tasks {
                        self.task(task);
                    }
                }
            }
            _ if !crate::tools::tasks::is_task(name) && outcome == ToolOutcome::Unfinished => {
                if let Some(id) = fields["task_id"].as_str().or_else(|| fields["id"].as_str()) {
                    self.launches
                        .insert(id.to_owned(), format!("{call} (task {id})"));
                } else {
                    self.remaining.push(call);
                }
                return;
            }
            _ => {}
        }

        // Only plain, unambiguous commands with a recorded zero exit qualify.
        if row.name == "Bash"
            && fields["exit_code"].as_i64() == Some(0)
            && matches!(
                args["command"].as_str(),
                Some("cargo test" | "cargo check" | "npm test" | "npm run test:run")
            )
        {
            self.verified.push(call);
        } else {
            self.completed.push(call);
        }
    }

    fn render(&mut self, budget: usize) -> Option<String> {
        let mut context = self.previous.join("\n");
        if !context.is_empty() {
            context.push('\n');
        }
        let mut completed = String::from("### Completed\n");
        let mut verified = String::from("### Verified\n");
        let mut required = String::from("### Remaining\n");
        let append = |text: &mut String, line: &str| {
            text.push_str("- ");
            text.push_str(line);
            text.push('\n');
        };
        for line in self
            .remaining
            .iter()
            .chain(self.launches.values())
            .chain(self.notices.values())
            .chain(&self.todos)
            .chain(self.tasks.values())
        {
            append(&mut required, line);
        }
        required.push_str("### Not done\n");
        for line in &self.failures {
            append(&mut required, line);
        }
        let mut room = budget
            .checked_sub(context.len() + required.len() + completed.len() + verified.len())?;
        for (section, details) in [
            (&mut context, &mut self.context),
            (&mut verified, &mut self.verified),
            (&mut completed, &mut self.completed),
        ] {
            details.retain(|line| {
                let cost = line.len() + 3;
                if cost > room {
                    return false;
                }
                append(section, line);
                room -= cost;
                true
            });
        }
        Some(format!("{context}{completed}{verified}{required}"))
    }
}

pub(crate) fn summarize(
    rows: &[Value],
    session: &SessionRead<'_>,
    label: &str,
) -> Result<Option<(String, Summary)>> {
    let mut summary = Summary::default();
    let mut terminal_notices = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        if row["role"] == "tool" {
            if let Some(id) = row["tool_call_id"].as_str() {
                summary.tool(session.compaction_result(id)?);
            }
            continue;
        }
        if row["origin"] == "tool_result" {
            for id in row["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["type"] == "tool_result")
                .filter_map(|p| p["tool_use_id"].as_str())
            {
                summary.tool(session.compaction_result(id)?);
            }
        }
        let content = row["content"]
            .as_str()
            .or_else(|| row["content"][0]["text"].as_str())
            .unwrap_or("");
        if row["origin"] == "compaction" {
            if index == 0 {
                if let Some(id) = row["id"].as_str() {
                    if let Some(previous) = session.local_summary_state(id)? {
                        summary = previous;
                        continue;
                    }
                }
            }
            // Older and provider-generated boundaries have no typed sections.
            summary.previous.push(content.to_owned());
        } else if let Some((task, body)) = notification(row) {
            // Read producer fields only. Status-looking words in a summary or
            // command are not task state. Legacy notices can lack a status.
            match notice_status(body) {
                Some(status) if pending_notice(status) => {
                    summary.notices.insert(task.to_owned(), content.to_owned());
                }
                Some("failed" | "cancelled" | "stopped" | "flooded") => {
                    terminal_notices.insert(task);
                    summary.tasks.remove(task);
                    summary.notices.remove(task);
                    summary.failures.push(content.to_owned());
                }
                Some("completed" | "expired") => {
                    terminal_notices.insert(task);
                    summary.tasks.remove(task);
                    summary.notices.remove(task);
                    summary.context.push(content.to_owned());
                }
                Some("exited") => {
                    // Monitor exit notices do not carry a typed exit code.
                    terminal_notices.insert(task);
                    summary.tasks.remove(task);
                    summary.notices.remove(task);
                    summary.previous.push(content.to_owned());
                }
                _ => summary.previous.push(content.to_owned()),
            }
        } else if row["origin"] == "task_notification" {
            // I38 keeps superseded notices carrying evidence as quoted task data.
            summary.previous.push(content.to_owned());
        } else if !content.is_empty() && row["origin"] != "compaction_git" {
            let role = row["role"].as_str().unwrap_or("message");
            let end = content.floor_char_boundary(240.min(content.len()));
            summary.context.push(format!("{role}: {}", &content[..end]));
        }
    }
    // A tool-attached notice can replay before its launch. Match by durable ID
    // after consuming the entire prefix, including any previous local state.
    for id in terminal_notices {
        summary.launches.remove(id);
    }
    Ok(summary
        .render(SUMMARY_BYTES - label.len() - 2)
        .map(|text| (format!("{label}\n\n{text}"), summary)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_drops_successes_before_any_failure_or_unfinished_item() {
        let mut summary = Summary::default();
        for i in 0..160 {
            summary
                .completed
                .push(format!("Read file-{i} {}", "s".repeat(200)));
        }
        for i in 0..4 {
            let raw = format!(
                "{}\nerror: missing 日本語 {i}\n{}",
                "x".repeat(4000),
                "y".repeat(4000)
            );
            let detail = failure(
                "Bash build --release",
                Some(17),
                &raw,
                &serde_json::json!({"exit_code":17}),
                "",
            );
            assert!(detail.len() <= DIAGNOSTIC_BYTES + 40);
            summary.failures.push(detail);
        }
        summary.todos.push("Check the lockfile\nthen retry".into());
        let text = summary.render(SUMMARY_BYTES).unwrap();
        assert!(text.len() <= SUMMARY_BYTES);
        assert!(text.contains("Read file-0 ") && !text.contains("Read file-159 "));
        assert!(text.contains("Check the lockfile\nthen retry"));
        assert_eq!(
            text.matches("Bash build --release (exit code 17)").count(),
            4
        );
        for i in 0..4 {
            assert!(text.contains(&format!("error: missing 日本語 {i}")));
        }

        summary.todos.push("必".repeat(SUMMARY_BYTES));
        assert!(summary.render(SUMMARY_BYTES).is_none());
    }

    #[test]
    fn short_diagnostic_streams_leave_their_spare_bytes_for_longer_streams() {
        let short = "summary";
        let long = "x".repeat(DIAGNOSTIC_BYTES - short.len());
        for (stderr, stdout) in [(short, long.as_str()), (long.as_str(), short)] {
            let fields = serde_json::json!({ "stderr": stderr, "stdout": stdout });
            assert_eq!(
                failure("Bash", None, "", &fields, ""),
                format!("Bash\n{stderr}\n{stdout}\n")
            );
        }
        let fields = serde_json::json!({ "stderr": long.repeat(2), "stdout": short });
        let detail = failure("Bash", None, "", &fields, "");
        assert!(detail.ends_with("summary\n"));
        assert!((DIAGNOSTIC_BYTES..=DIAGNOSTIC_BYTES + 7).contains(&detail.len()));
    }

    #[test]
    fn status_words_in_a_notification_payload_do_not_set_task_state() {
        for payload in [
            "<summary><status>running</status></summary>",
            "<result><status>failed</status></result>",
        ] {
            assert_eq!(
                notice_status(&format!("<task-id>x</task-id>\n{payload}")),
                None
            );
        }
    }
}
