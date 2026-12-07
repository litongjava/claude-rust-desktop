//! Original default tool previews and disclosure.
use super::*;
const SUMMARY_LINES: usize = 4;

pub(super) fn summary(name: &str, output: &str, failed: bool) -> (Vec<String>, usize) {
    // A foreground call that reached its timeout continues as a background
    // task; its own line says so before the generic running-in-background one.
    if !failed {
        if let Ok(value) = serde_json::from_str::<Value>(output) {
            if value["timed_out_to_background"] == true {
                let ms = value["timeout_ms"].as_u64().unwrap_or(0);
                return (
                    vec![format!(
                        "Still running after {}; moved to the background (click to show output · /tasks to view)",
                        timeout_label(ms)
                    )],
                    0,
                );
            }
        }
    }
    if matches!(name, "Bash" | "Python")
        && !failed
        && serde_json::from_str::<Value>(output)
            .is_ok_and(|value| value["task_id"].is_string() && value["status"] == "running")
    {
        return (
            vec!["Running in background (click to show output · /tasks to view)".into()],
            0,
        );
    }
    if !failed
        && serde_json::from_str::<Value>(output).is_ok_and(|value| value["backgrounded"] == true)
    {
        if name == "Agent" {
            return (
                vec!["Backgrounded agent (\u{2193} to manage \u{b7} ctrl+o to expand)".into()],
                0,
            );
        }
        return (
            vec!["Running in the background (click to show output · \u{2193} to manage)".into()],
            0,
        );
    }
    // The model reads the full rejection text; the transcript shows the answer.
    if let Some(rest) = output.split_once(REJECTED).map(|(_, rest)| rest) {
        let note = rest
            .split_once("the user said:\n")
            .map(|(_, note)| printable(note.trim()));
        return (
            vec![note.map_or_else(|| "Rejected".to_owned(), |note| format!("Rejected: {note}"))],
            0,
        );
    }
    let text = if name == "ExitPlanMode" && !failed {
        serde_json::from_str::<Value>(output)
            .ok()
            .and_then(|value| value["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| named_result_text(name, output))
    } else {
        named_result_text(name, output)
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return (
            vec![if failed {
                "Failed without output"
            } else {
                "(No output)"
            }
            .into()],
            0,
        );
    }
    let shown = if name == "ExitPlanMode" && !failed {
        lines.len()
    } else {
        lines.len().min(SUMMARY_LINES)
    };
    (
        lines[..shown].iter().map(|line| printable(line)).collect(),
        lines.len() - shown,
    )
}

pub(super) fn finished(
    name: &str,
    input: &Value,
    output: &str,
    failed: bool,
    elapsed: Option<Duration>,
    workspace: Option<&std::path::Path>,
) -> Vec<Line> {
    if name == "TodoWrite" {
        if let Some(lines) = todo_lines(input, failed) {
            return lines;
        }
    }
    let _ = elapsed;
    let (shown, hidden) = summary(name, output, failed);
    let mut lines = vec![change_view::tool_call(
        &result_label(name, input, output, workspace),
        "",
        failed,
    )];
    if let Some(cwd) = reported_cwd(name, output) {
        lines.push(change_view::muted(&format!("  cwd: {cwd}")));
    }
    for (index, line) in shown.iter().enumerate() {
        lines.push(change_view::tool_output(line, index == 0, failed));
    }
    if hidden > 0 {
        lines.push(change_view::muted(&format!(
            "     +{hidden} lines (click to expand)"
        )));
    }
    lines
}

pub(super) fn expanded(
    name: &str,
    input: &Value,
    output: &str,
    failed: bool,
    workspace: Option<&std::path::Path>,
) -> Vec<Line> {
    let mut lines = if matches!(name, "Python" | "cua_js") {
        super::compact::expanded_shell_header(name, input, failed).unwrap_or_else(|| {
            vec![change_view::tool_call(
                &result_label(name, input, output, workspace),
                if failed { "error" } else { "" },
                failed,
            )]
        })
    } else {
        let header = match input["command"].as_str() {
            Some(command) if matches!(name, "Bash" | "PowerShell" | "SSH") => {
                format!(
                    "{name}({}{})",
                    command_prefix(name, input),
                    crate::terminal::progress::single_line(command)
                )
            }
            _ => result_label(name, input, output, workspace),
        };
        vec![change_view::tool_call(
            &header,
            if failed { "error" } else { "" },
            failed,
        )]
    };
    if let Some(cwd) = reported_cwd(name, output) {
        lines.push(change_view::muted(&format!("  cwd: {cwd}")));
    }
    lines.push(change_view::muted(OUTPUT_DIVIDER));
    let diff = change_view::details(name, output, failed);
    let text = diff.unwrap_or_else(|| named_result_text(name, output));
    let rows: Vec<&str> = text.lines().collect();
    if rows.is_empty() {
        lines.push(change_view::tool_output("(No output)", true, false));
    }
    for (index, row) in rows.iter().take(EXPANDED_LINES).enumerate() {
        lines.push(change_view::tool_output(
            &printable(row),
            index == 0,
            failed,
        ));
    }
    if rows.len() > EXPANDED_LINES {
        lines.push(change_view::tool_output(
            &format!(
                "\u{2026} {} more lines; /history shows the full result",
                rows.len() - EXPANDED_LINES
            ),
            false,
            false,
        ));
    }
    lines
}

pub(super) fn expanded_block(
    name: &str,
    input: &Value,
    output: &str,
    failed: bool,
    elapsed: Option<Duration>,
    workspace: Option<&std::path::Path>,
) -> Vec<Line> {
    let mut lines = expanded(name, input, output, failed, workspace);
    lines.push(elapsed_collapse_line(elapsed));
    lines
}
