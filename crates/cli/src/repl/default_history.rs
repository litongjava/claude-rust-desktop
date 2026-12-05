//! Saved transcript rendering from the default CLI.
use super::*;

pub(super) fn render(
    source: &TranscriptSource,
    detailed: bool,
    mut recorded: Option<&mut crate::terminal::scrollback::Scrollback>,
    read_only: bool,
    running_turn: Option<&str>,
    mut resumed: Option<&mut ResumedView>,
) -> Result<Vec<crate::terminal::change_view::Line>> {
    use crate::terminal::{change_view, tool_view};
    let columns = crate::compaction::terminal_width();
    let width = crate::terminal::size().0.saturating_sub(1) as usize;
    source.owner.read(|history| {
        let rows = history.messages()?;
        let mut lines = Vec::new();
        let mut tool_number = 0;
        // Replay writes in order: today's session list must not rewrite an older footer.
        let mut todos = Vec::new();
        for message in &rows {
            deepseek_code_core::db::session_store::panel_access::checkpoint()?;
            if detailed {
                separate_block(&mut lines);
            }
            let message_start = lines.len();
            if message.is_compact_boundary {
                let report = history.compaction_notice(&message.id)?;
                lines.extend(stored_boundary_rows(report.as_ref(), message, columns));
                if let Some(recorded) = recorded.as_deref_mut() {
                    record_lines(recorded, &lines[message_start..], columns.saturating_sub(1));
                }
                continue;
            }
            if message.role == "user" {
                if let Some(view) = resumed.as_deref_mut() {
                    view.user_messages.insert(message.id.clone());
                }
                if let Some(summary) =
                    crate::background_commands::notification_text(&message.content)
                {
                    lines.extend(summary.lines().map(change_view::body));
                    if let Some(recorded) = recorded.as_deref_mut() {
                        record_lines(recorded, &lines[message_start..], width);
                    }
                    continue;
                }
                let mut text = message.content.lines();
                lines.push(change_view::body(&format!(
                    "{} {}",
                    crate::terminal::prompt_glyph(),
                    text.next().unwrap_or_default()
                )));
                lines.extend(text.map(|line| change_view::body(&format!("  {line}"))));
                if let Some(recorded) = recorded.as_deref_mut() {
                    recorded.record_prompt(&message.content);
                }
                continue;
            }
            if detailed {
                let time = chrono::DateTime::parse_from_rfc3339(&message.created_at)
                    .map(|time| {
                        time.with_timezone(&chrono::Local)
                            .format("%I:%M %p")
                            .to_string()
                    })
                    .unwrap_or_default();
                let header = format!("{time} {}", source.model);
                lines.push(change_view::muted(&format!("{header:>width$}")));
            }
            let step_thinkings = history.step_thinkings(&message.id)?;
            let tool_request_ids = if step_thinkings.is_empty() {
                std::collections::HashMap::new()
            } else {
                history.tool_request_ids(&message.id)?
            };
            let mut next_step_thinking = 0usize;
            let emit_thinking = |thinking: &str,
                                 recorded: &mut Option<&mut crate::terminal::scrollback::Scrollback>,
                                 lines: &mut Vec<change_view::Line>| {
                if let Some(recorded) = recorded.as_deref_mut() {
                    if recorded.needs_separator() {
                        recorded.push(String::new(), None);
                    }
                    let (short, full) = tool_view::thought(thinking, None);
                    let (id, rows) = recorded.block(short, full);
                    for row in rows {
                        recorded.push(row, Some(id));
                    }
                }
                if detailed {
                    separate_block(lines);
                    let mut text = thinking.lines();
                    lines.push(change_view::muted(&format!(
                        "\u{2234} {}",
                        text.next().unwrap_or_default()
                    )));
                    lines.extend(
                        text.take(400)
                            .map(|line| change_view::muted(&format!("  {line}"))),
                    );
                }
            };
            if step_thinkings.is_empty() {
                if let Some(thinking) = message
                    .thinking
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                {
                    emit_thinking(thinking, &mut recorded, &mut lines);
                }
            }
            if let Some(recorded) = recorded.as_deref_mut() {
                record_lines(recorded, &lines[message_start..], width);
            }
            let in_running_turn = read_only
                && running_turn.is_some_and(|turn| {
                    history
                        .message_turn(&message.id)
                        .ok()
                        .flatten()
                        .is_some_and(|record| record.turn_id == turn)
                });
            for tool in history.tools(&message.id)? {
                if let Some(req_id) = tool_request_ids.get(&tool.id) {
                    if let Some(pos) = step_thinkings[next_step_thinking..]
                        .iter()
                        .position(|step| &step.request_id == req_id)
                    {
                        let end = next_step_thinking + pos;
                        for step in &step_thinkings[next_step_thinking..=end] {
                            emit_thinking(&step.thinking, &mut recorded, &mut lines);
                        }
                        next_step_thinking = end + 1;
                    }
                }
                tool_number += 1;
                let number = Some(tool_number);
                let input = tool
                    .input
                    .as_deref()
                    .and_then(|input| serde_json::from_str(input).ok())
                    .unwrap_or_default();
                if in_running_turn && tool.output.is_none() {
                    // The observer owns the live row until the result is published.
                    if detailed {
                        separate_block(&mut lines);
                        let label = tool_view::label(&tool.name, &input, Some(&source.workspace));
                        lines.push(change_view::running_tool_call(&label, number));
                    }
                    continue;
                }
                if tool.name == "TodoWrite" && !tool.is_error {
                    if let Some(items) = tool
                        .output
                        .as_deref()
                        .and_then(|output| crate::terminal::todos::from_write(&input, output))
                    {
                        todos = items;
                    }
                }
                let output = tool.output.as_deref().unwrap_or("No result recorded");
                if let Some(recorded) = recorded.as_deref_mut() {
                    // A saved edit looks as it did live: summary and diff preview, click for the rest.
                    let change = matches!(
                        tool.name.as_str(),
                        "Write" | "Edit" | "MultiEdit" | "ApplyPatch"
                    )
                    .then(|| {
                        change_view::change_in_workspace(
                            output,
                            tool.is_error,
                            Some(&source.workspace),
                        )
                    })
                    .flatten()
                    .filter(|lines| lines.len() > 1);
                    let (short, full) = if let Some(lines) = change {
                        let short = change_view::collapsed_change(&lines);
                        let mut full = lines;
                        full.push(change_view::muted(tool_view::COLLAPSE_HINT));
                        (short, full)
                    } else {
                        let elapsed = history
                            .tool_duration(&tool.id)?
                            .map(std::time::Duration::from_millis);
                        (
                            tool_view::finished(
                                &tool.name,
                                &input,
                                output,
                                tool.is_error,
                                None,
                                Some(&source.workspace),
                            ),
                            tool_view::expanded_block(
                                &tool.name,
                                &input,
                                output,
                                tool.is_error,
                                elapsed,
                                Some(&source.workspace),
                            ),
                        )
                    };
                    if recorded.needs_separator() {
                        recorded.push(String::new(), None);
                    }
                    let (id, rows) = recorded.tool_block(
                        &tool_view::compact_label(&tool.name, &input),
                        tool.is_error,
                        tool_view::numbered(short, number),
                        tool_view::numbered(full, number),
                    );
                    recorded.bind_stored_call(id, &message.id, &tool.id);
                    recorded.bind_copy(
                        id,
                        tool_view::copy_command(&tool.name, &input),
                        tool_view::result_text(output),
                    );
                    for row in rows {
                        recorded.push(row, Some(id));
                    }
                    if let Some(view) = resumed.as_deref_mut() {
                        view.messages
                            .entry(message.id.clone())
                            .or_default()
                            .tools
                            .insert(tool.id.clone());
                    }
                }
                if detailed {
                    separate_block(&mut lines);
                }
                lines.extend(tool_view::numbered(
                    if detailed {
                        tool_view::expanded(
                            &tool.name,
                            &input,
                            output,
                            tool.is_error,
                            Some(&source.workspace),
                        )
                    } else {
                        tool_view::finished(
                            &tool.name,
                            &input,
                            output,
                            tool.is_error,
                            None,
                            Some(&source.workspace),
                        )
                    },
                    number,
                ));
            }
            for step in &step_thinkings[next_step_thinking..] {
                emit_thinking(&step.thinking, &mut recorded, &mut lines);
            }
            let answer_start = lines.len();
            let mut text = message.content.lines();
            if let Some(first) = text.next() {
                if detailed {
                    separate_block(&mut lines);
                }
                lines.push(change_view::body(&format!("\u{25cf} {first}")));
                lines.extend(text.map(|line| change_view::body(&format!("  {line}"))));
            }
            if let Some(recorded) = recorded.as_deref_mut() {
                if lines.len() > answer_start && recorded.needs_separator() {
                    recorded.push(String::new(), None);
                }
                let mut markdown = crate::terminal::markdown::MarkdownStream::new(
                    std::env::var_os("NO_COLOR").is_none(),
                );
                markdown.set_width(width.saturating_sub(2));
                let mut rendered: Vec<_> = message
                    .content
                    .lines()
                    .flat_map(|line| markdown.line(line))
                    .collect();
                rendered.extend(markdown.finish());
                for (index, line) in rendered.iter().enumerate() {
                    let indent = " ".repeat(2 + crate::terminal::markdown::hanging_indent(line));
                    recorded.push_flow(line, if index == 0 { "● " } else { "  " }, &indent, width);
                }
                if let Some(view) = resumed.as_deref_mut() {
                    view.messages
                        .entry(message.id.clone())
                        .or_default()
                        .text_seen = message.content.len();
                }
            }
            let saved = source
                .data_dir
                .join("state/turn-completions")
                .join(hex_message_id(&message.id));
            // Only the final legacy message has a fallback; intermediate tool
            // messages must not be presented as completed turns.
            if saved.is_file() || rows.last().is_some_and(|last| last.id == message.id) {
                let turn = history.message_turn(&message.id).ok().flatten();
                if let Some(status) =
                    completion_for_message(&source.data_dir, message, turn.as_ref())
                {
                    separate_block(&mut lines);
                    let footer = crate::terminal::todos::turn_footer(&todos, width, &status);
                    if let Some(recorded) = recorded.as_deref_mut() {
                        if recorded.needs_separator() {
                            recorded.push(String::new(), None);
                        }
                        record_lines(recorded, &footer, width);
                    }
                    lines.extend(footer);
                }
            }
        }
        Ok(lines)
    })
}
