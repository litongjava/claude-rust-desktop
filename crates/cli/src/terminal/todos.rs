//! The session checklist pinned to the activity line and the closing turn footer.
use super::change_view;
use super::input::editor::{clipped, DisplayLine, TextStyle};
use serde_json::Value;

/// A successful write replaces the whole list. An explicit [] clears it;
/// missing arguments on a mirrored tool event are not an empty list.
pub(crate) fn from_write(input: &Value, output: &str) -> Option<Vec<(String, String)>> {
    let result = serde_json::from_str::<Value>(output).ok();
    result
        .as_ref()
        .and_then(|v| v["todos"].as_array())
        .or_else(|| input["todos"].as_array())?
        .iter()
        .map(|item| {
            Some((
                item["content"].as_str()?.to_owned(),
                item["status"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

pub(crate) fn pinned_rows(
    todos: &[(String, String)],
    width: usize,
    budget: usize,
) -> Vec<DisplayLine> {
    if todos.is_empty() || budget == 0 {
        return Vec::new();
    }
    let completed = todos.iter().filter(|(_, s)| s == "completed").count();
    if completed == todos.len() {
        return Vec::new();
    }
    let current = todos.iter().filter(|(_, s)| s == "in_progress").count();
    let pending = todos.len() - completed - current;
    let title = format!("Todos ({completed} completed, {current} in progress, {pending} to do)");
    let mut rows = vec![(clipped(&title, width), TextStyle::Accent)];
    for (index, (text, status)) in todos.iter().take((budget - 1).min(12)).enumerate() {
        let (mark, style) = match status.as_str() {
            "completed" => ("[x]", TextStyle::Muted),
            "in_progress" => ("[~]", TextStyle::Selected),
            _ => ("[ ]", TextStyle::Plain),
        };
        rows.push((
            clipped(&format!("{mark}  #{}  {text}", index + 1), width),
            style,
        ));
    }
    rows
}

/// Keep the snapshot and its status adjacent in both live and replayed scrollback.
pub(crate) fn turn_footer(
    todos: &[(String, String)],
    width: usize,
    status: &str,
) -> Vec<change_view::Line> {
    let mut lines: Vec<_> = pinned_rows(todos, width, usize::MAX)
        .into_iter()
        .map(|(text, style)| match style {
            TextStyle::Accent => change_view::heading(&text),
            TextStyle::Muted => change_view::muted(&text),
            // The terminal's own foreground, readable on any background.
            _ => change_view::styled(&text, change_view::Style::TerminalDefault),
        })
        .collect();
    lines.push(change_view::muted(status));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mirrored_write_uses_the_recorded_result_and_distinguishes_missing_from_empty() {
        let input = json!({"todos": [{"content":"old", "status":"pending"}]});
        let done = json!({"todos": [{"content":"new", "status":"completed"}]});
        assert_eq!(
            from_write(&input, &done.to_string()),
            Some(vec![("new".into(), "completed".into())])
        );
        assert_eq!(
            from_write(&input, "ok"),
            Some(vec![("old".into(), "pending".into())])
        );
        assert_eq!(from_write(&input, r#"{"todos":[]}"#), Some(vec![]));
        assert_eq!(from_write(&json!({}), "ok"), None);
    }

    #[test]
    fn unfinished_items_use_the_terminal_foreground() {
        let todos = ["completed", "in_progress", "pending"].map(|status| (status.into(), status.into()));
        let lines = turn_footer(&todos, 80, "done");
        for line in &lines[2..4] {
            assert!(line.0.iter().all(|span| matches!(span.style, change_view::Style::TerminalDefault)));
        }
    }

    #[test]
    fn legacy_completed_list_and_empty_list_add_no_footer_rows() {
        let status = "✻ Sautéed for 43s · done 11:16 PM";
        let todos = vec![
            ("发送原文".into(), "completed".into()),
            ("核对状态".into(), "completed".into()),
        ];
        assert_eq!(change_view::plain(&turn_footer(&todos, 80, status)), status);
        assert_eq!(change_view::plain(&turn_footer(&[], 80, status)), status);
    }
}
