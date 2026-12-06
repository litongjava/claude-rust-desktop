//! Compact tool headers, message bodies and command disclosure.
use super::*;

pub(super) fn result_note(name: &str, output: &str, failed: bool) -> Option<String> {
    if !failed && matches!(name, "Bash" | "PowerShell" | "Python" | "Agent") {
        if let Ok(value) = serde_json::from_str::<Value>(output) {
            if value["timed_out_to_background"] == true {
                let timeout = timeout_label(value["timeout_ms"].as_u64().unwrap_or(0));
                let mut note = format!("Still running after {timeout}; moved to the background (click to show output · /tasks to view)");
                if value["stdout"].is_string() || value["stderr"].is_string() {
                    let captured = result_text(output);
                    if !captured.is_empty() {
                        note.push('\n');
                        note.push_str(&captured);
                    }
                }
                return Some(note);
            }
            if matches!(name, "Bash" | "PowerShell" | "Python")
                && value["task_id"].is_string()
                && value["status"] == "running"
            {
                return Some(
                    "Running in background (click to show output · /tasks to view)".into(),
                );
            }
            if value["backgrounded"] == true {
                return Some(
                    if name == "Agent" {
                        "Backgrounded agent (↓ to manage · ctrl+o to expand)"
                    } else {
                        "Running in the background (click to show output · ↓ to manage)"
                    }
                    .into(),
                );
            }
        }
    }
    if !failed {
        return None;
    }
    let reason = output
        .strip_prefix("Permission denied: ")
        .or_else(|| output.strip_prefix("Tool approval failed: "))
        .unwrap_or(output);
    let rejection = reason.strip_prefix(REJECTED)?;
    Some(match rejection.split_once("the user said:\n") {
        Some((_, note)) => format!("Rejected: {}", printable(note.trim())),
        None => "Rejected".into(),
    })
}

fn file_change(
    name: &str,
    output: &str,
    failed: bool,
    workspace: Option<&std::path::Path>,
) -> Option<Vec<Line>> {
    matches!(name, "Write" | "Edit" | "MultiEdit" | "ApplyPatch")
        .then(|| change_view::change_in_workspace(output, failed, workspace))
        .flatten()
}

pub(super) fn finished(
    name: &str,
    input: &Value,
    output: &str,
    failed: bool,
    _elapsed: Option<Duration>,
    workspace: Option<&std::path::Path>,
) -> Vec<Line> {
    if let Some(change) = file_change(name, output, failed, workspace) {
        return change_view::collapsed_change(&change);
    }
    let label = if !failed && name == "TodoWrite" && input["todos"].is_array() {
        "Update Todos".to_owned()
    } else {
        result_label(name, input, output, workspace)
    };
    let hint = if name == "Read" {
        change_view::PREVIEW_HINT
    } else {
        change_view::EXPAND_HINT
    };
    let detail = if failed && name == "TodoWrite" {
        let outcome = result_note(name, output, failed).unwrap_or_else(|| result_text(output));
        printable(
            outcome
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("error"),
        )
    } else if failed && output == deepseek_code_core::db::message_repo::UNFINISHED_TOOL_RESULT {
        "error".into()
    } else {
        String::new()
    };
    vec![change_view::disclosure_header(
        change_view::tool_call(&label, &detail, failed),
        hint,
    )]
}

pub(in crate::terminal) fn expanded_shell_header(
    name: &str,
    input: &Value,
    failed: bool,
) -> Option<Vec<Line>> {
    let command = match name {
        "Bash" | "PowerShell" | "SSH" => input["command"].as_str(),
        "Python" | "cua_js" => input["code"].as_str(),
        _ => None,
    }?;
    let mut label = format!("{name}({}", command_prefix(name, input));
    if name == "Python" {
        for value in ["description", "save_name"]
            .iter()
            .filter_map(|key| input[*key].as_str())
        {
            let text = crate::terminal::progress::single_line(&plain_terminal_text(value));
            if !text.is_empty() {
                label.push_str(&text);
                label.push_str(" | ");
            }
        }
    }
    label.push_str(&plain_terminal_text(command).replace('\t', "    "));
    label.push(')');
    if failed {
        label.push_str(" · error");
    }
    let mut rows = label.lines();
    let mut lines = vec![change_view::tool_call(rows.next()?, "", failed)];
    lines.extend(rows.map(|row| change_view::styled(row, change_view::Style::CommandContinuation)));
    Some(lines)
}

pub(super) fn expanded(
    name: &str,
    input: &Value,
    output: &str,
    failed: bool,
    workspace: Option<&std::path::Path>,
) -> Vec<Line> {
    file_change(name, output, failed, workspace).unwrap_or_else(|| {
        expanded_result(
            name,
            input,
            output,
            failed,
            workspace,
            result_note(name, output, failed),
        )
    })
}

fn expanded_result(
    name: &str,
    input: &Value,
    output: &str,
    failed: bool,
    workspace: Option<&std::path::Path>,
    note: Option<String>,
) -> Vec<Line> {
    if !failed && name == "TodoWrite" {
        if let Some(lines) = todo_lines(input, failed) {
            return lines;
        }
    }
    let mut lines = expanded_shell_header(name, input, failed).unwrap_or_else(|| {
        let header = result_label(name, input, output, workspace);
        vec![change_view::tool_call(
            &header,
            if failed { "error" } else { "" },
            failed,
        )]
    });
    if let Some(cwd) = reported_cwd(name, output) {
        lines.push(change_view::muted(&format!("  cwd: {cwd}")));
    }
    lines.push(change_view::muted(OUTPUT_DIVIDER));
    let diff = change_view::details(name, output, failed);
    let text = diff
        .or_else(|| note)
        .unwrap_or_else(|| named_result_text(name, output));
    let rows: Vec<&str> = text.lines().collect();
    if rows.is_empty() {
        lines.push(change_view::tool_output("(No output)", true, false));
    }
    let limit = if name == "ExitPlanMode" || name == "Read" {
        rows.len()
    } else {
        EXPANDED_LINES
    };
    for (index, row) in rows.iter().take(limit).enumerate() {
        lines.push(change_view::tool_output(
            &printable(row),
            index == 0,
            failed,
        ));
    }
    if rows.len() > limit {
        lines.push(change_view::tool_output(
            &format!(
                "\u{2026} {} more lines; /history shows the full result",
                rows.len() - limit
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
    if let Some(mut change) = file_change(name, output, failed, workspace) {
        change.push(change_view::muted(COLLAPSE_HINT));
        return change;
    }
    let mut lines = expanded_result(
        name,
        input,
        output,
        failed,
        workspace,
        result_note(name, output, failed),
    );
    lines.push(elapsed_collapse_line(elapsed));
    lines
}

fn named_result_text(name: &str, output: &str) -> String {
    if name == "Read" {
        if let Ok(receipt) = serde_json::from_str::<Value>(output) {
            if receipt["error"].is_null() && receipt["success"] != false {
                if let Some(content) = receipt["content"].as_str() {
                    return plain_terminal_text(content);
                }
            }
        }
    }
    super::named_result_text(name, output)
}
