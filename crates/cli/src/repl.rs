//! Local REPL commands use the same stores as Desktop and never call a model.
#[cfg(test)]
use crate::fixture_sql::FixtureSql;
use crate::session::Session;
use anyhow::{ensure, Result};
use deepseek_code_core::runtime::{RuntimePaths, SessionStore};

/// What `show_resumed` already rendered, so a live observer does not replay it.
/// One entry per assistant message keeps the observer's text cursor and the
/// completed tools that already have a visible block.
#[derive(Debug, Clone, Default)]
pub struct ResumedMessage {
    /// Bytes of `content` that the resumed screen rendered.
    pub text_seen: usize,
    /// Tool call ids already visible (calls with a recorded result).
    pub tools: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ResumedView {
    incoming: std::collections::HashSet<String>,
    /// The one-shot restart notice takes the place of the final completed turn's footer.
    restart_continue: bool,
    pub identity: String,
    pub user_messages: std::collections::HashSet<String>,
    pub messages: std::collections::BTreeMap<String, ResumedMessage>,
}

/// The last rendered resume screen, handed to the main REPL once so its
/// observer can take over the same cursors.
static RESUMED_VIEW: std::sync::Mutex<Option<(String, ResumedView)>> =
    std::sync::Mutex::new(None);

/// Takes the view rendered for this session, if the REPL has not consumed it.
pub fn take_resumed_view(session: &str) -> Option<ResumedView> {
    let mut stored = RESUMED_VIEW
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match stored.as_ref() {
        Some((id, _)) if id == session => stored.take().map(|(_, view)| view),
        _ => None,
    }
}

/// The whole conversation for the Ctrl+O transcript, as in the reference CLI:
/// each prompt, each answer under its time and model, its thinking and every
/// tool call in full.
pub fn transcript(session: &Session) -> Result<Vec<crate::terminal::change_view::Line>> {
    transcript_of(session, &session.id)
}

/// The transcript of any saved conversation, for the /resume preview.
pub fn transcript_of(
    session: &Session,
    id: &str,
) -> Result<Vec<crate::terminal::change_view::Line>> {
    TranscriptSource::new(session, id)?.details()
}

/// Print the readable /history transcript through the same presenter as Ctrl+O.
pub(crate) fn show_history(session: &Session) -> Result<()> {
    let lines = transcript(session)?;
    let mut recorded = crate::terminal::scrollback::Scrollback::default();
    record_lines(
        &mut recorded,
        &lines,
        crate::compaction::terminal_width().saturating_sub(1),
    );
    crate::terminal::print_recorded_rows(&recorded.all().join("\n"))?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryDisplay {
    Resume,
    RestartContinue,
    SwitchSession,
    Refresh,
}

/// Show the saved conversation before the REPL or a restart continuation takes over.
pub fn show_resumed(session: &Session, display: HistoryDisplay) -> Result<()> {
    *crate::terminal::TURN_COMPLETION
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    draw_history(session, display)?;
    if !session.is_missing_workspace() {
        show_memory_warning(&session.hook_service_context(), &session.id)?;
    }
    Ok(())
}

pub(crate) fn show_memory_warning(
    context: &deepseek_code_core::services::ServiceContext,
    session: &str,
) -> Result<()> {
    if let Some(warning) = deepseek_code_core::services::memory_files::suspension_warning(context, session)? {
        eprintln!("{warning}");
    }
    Ok(())
}

pub(crate) fn refresh_transcript(session: &Session, layout_changed: bool) -> Result<()> {
    if !layout_changed {
        let mut history = crate::terminal::scrollback::Scrollback::take();
        history.rerender_blocks(crate::terminal::size().0 as usize);
        eprint!(
            "\x1b[2J\x1b[H{}\n{}\n",
            crate::terminal::banner(&session.binding_state().model, &session.workspace),
            replay_rows(&history).join("\n")
        );
        history.save();
        return Ok(());
    }
    draw_history(session, HistoryDisplay::Refresh)
}

/// A replay writes about two screens; the history view (PageUp or the mouse
/// wheel at the prompt) still scrolls back through every recorded row.
fn replay_rows(recorded: &crate::terminal::scrollback::Scrollback) -> Vec<String> {
    replay_rows_for(recorded, crate::terminal::size().1 as usize)
}

fn replay_rows_for(
    recorded: &crate::terminal::scrollback::Scrollback,
    height: usize,
) -> Vec<String> {
    let (hidden, mut rows) = recorded.replay_tail(height.saturating_mul(2).max(1));
    if hidden > 0 {
        rows.insert(
            0,
            format!(
                "\x1b[{}m  ↑ PageUp or scroll up for earlier messages\x1b[0m",
                crate::terminal::style::muted_ansi()
            ),
        );
    }
    rows
}

fn draw_history(session: &Session, display: HistoryDisplay) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stderr().is_terminal() {
        return Ok(());
    }
    // Another owner keeps the screen read-only. A call whose result has not
    // been recorded yet is still executing there: skip its block and let the
    // observer render it when it finishes. Outside that view, saved history
    // keeps its "No result recorded" row.
    let active = if session.waiting_for_continue() {
        crate::worker_frontend::settle_session(session).ok().flatten()
    } else {
        None
    };
    let leased = active.is_none()
        && session.waiting_for_continue()
        && crate::observe::execution_lease_active(session).unwrap_or(false);
    let read_only = active.is_some() || leased;
    let running_turn = if read_only {
        session
            .selected_session()
            .ok()
            .and_then(|selected| selected.repository().running_turn().ok().flatten())
            .map(|turn| turn.turn_id)
    } else {
        None
    };
    let identity = session
        .selected_session()
        .map(|selected| selected.repository().observation_identity().to_owned())
        .unwrap_or_default();
    let mut view = ResumedView {
        identity,
        restart_continue: display == HistoryDisplay::RestartContinue && !read_only,
        ..Default::default()
    };
    let mut out = String::from("\x1b[?2026h\x1b[0m");
    if matches!(display, HistoryDisplay::SwitchSession | HistoryDisplay::Refresh) {
        out.push_str("\x1b[2J\x1b[H");
        out.push_str(&crate::terminal::banner(&session.binding_state().model, &session.workspace));
        out.push_str("\x1b[0m\n");
    }
    let mut recorded = crate::terminal::scrollback::Scrollback::default();
    conversation(
        session,
        &session.id,
        false,
        Some(&mut recorded),
        read_only,
        running_turn.as_deref(),
        Some(&mut view),
    )?;
    if display == HistoryDisplay::Refresh {
        recorded.restore_disclosures(&crate::terminal::scrollback::Scrollback::take());
    }
    for row in replay_rows(&recorded) {
        out.push_str(&row);
        out.push_str("\x1b[0m\n");
    }
    out.push_str("\x1b[0m\x1b[?2026l");
    {
        use std::io::Write;
        let mut err = crate::terminal_output::stderr_locked();
        let _ = err.write_all(out.as_bytes());
        let _ = err.flush();
    }
    recorded.save();
    *session
        .replayed_peer_notices
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = std::mem::take(&mut view.incoming);
    *RESUMED_VIEW
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some((session.id.clone(), view));
    if display == HistoryDisplay::Refresh {
        return Ok(());
    }
    if let Some(notice) = session.missing_workspace_banner_notice() {
        command_eprintln!("{notice}");
        return Ok(());
    }
    if session.waiting_for_continue() {
        if active.is_some() || leased {
            // The REPL prints a read-only observation banner and blocks
            // ordinary prompts; do not claim the session is waiting for input.
        } else if crate::observe::latest_interrupted(session).unwrap_or(false) {
            command_eprintln!("Session restored; the previous turn was interrupted before it completed and its request was not replayed. Send a new message or /continue to continue explicitly.");
        } else if display != HistoryDisplay::RestartContinue {
            command_eprintln!("{}", resumed_notice(None));
        }
    }
    Ok(())
}

/// The notice after a resume must offer only what the session can do now.
fn resumed_notice(
    active: Option<&deepseek_code_core::services::background_sessions::Job>,
) -> String {
    match active {
        None => "Session restored; waiting for input. Use /continue or send a new task to start the model.".into(),
        Some(job) => format!("Session restored. {}", crate::worker_frontend::active_worker_message(job)),
    }
}

/// Save presentation metadata against the final message, so rewind and session
/// switching cannot accidentally display a different turn's completion status.
pub fn save_completion(session: &Session) -> Result<()> {
    save_completion_with(&session.paths.data_dir, || session.selected_session())
}

pub(crate) fn save_completion_with(
    root: &std::path::Path,
    selected: impl FnOnce() -> Result<deepseek_code_core::db::session_store::SessionDb>,
) -> Result<()> {
    let status = crate::terminal::TURN_COMPLETION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(status) = status else {
        return Ok(());
    };
    let messages = selected()?.repository().messages()?;
    if let Some(message) = messages.last().filter(|m| m.role == "assistant") {
        let directory = root.join("state/turn-completions");
        std::fs::create_dir_all(&directory)?;
        let key = hex_message_id(&message.id);
        std::fs::write(directory.join(key), status)?;
    }
    Ok(())
}

fn hex_message_id(id: &str) -> String {
    id.as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn completion_for_message(
    data_dir: &std::path::Path,
    message: &deepseek_code_core::db::message_repo::MessageRow,
    turn: Option<&deepseek_code_core::db::turn_repo::TurnRecord>,
) -> Option<String> {
    if message.role != "assistant" {
        return None;
    }
    let path = data_dir
        .join("state/turn-completions")
        .join(hex_message_id(&message.id));
    if let Ok(status) = std::fs::read_to_string(path) {
        return Some(status);
    }
    // The live display writes a sidecar; a headless turn is measured in
    // execution_turns instead. A running turn has no completion line at all, so
    // a resumed screen never presents it as a finished Previous turn.
    use deepseek_code_core::db::turn_repo::TurnStatus;
    if let Some(turn) = turn {
        return match turn.status {
            TurnStatus::Running => None,
            TurnStatus::Completed => Some(format!(
                "✻ Worked for {} · done",
                format_duration(turn.elapsed_ms.unwrap_or(0))
            )),
            TurnStatus::Failed => Some(format!(
                "✻ Worked for {} · failed",
                format_duration(turn.elapsed_ms.unwrap_or(0))
            )),
            TurnStatus::Cancelled if turn.interrupted() => {
                Some("✻ Previous turn · interrupted · duration unknown".into())
            }
            TurnStatus::Cancelled => Some("✻ Previous turn · interrupted".into()),
        };
    }
    // Legacy message timestamps are save times, not measured completion times.
    Some(
        match chrono::DateTime::parse_from_rfc3339(&message.created_at) {
            Ok(time) => format!(
                "✻ Previous turn · saved {} · duration unavailable",
                time.with_timezone(&chrono::Local).format("%-I:%M %p")
            ),
            Err(_) => "✻ Previous turn · duration unavailable".into(),
        },
    )
}

pub(crate) struct TranscriptSource {
    owner: deepseek_code_core::db::session_store::SessionDb,
    data_dir: std::path::PathBuf,
    workspace: std::path::PathBuf,
    model: String,
}

struct TranscriptEntry {
    message: deepseek_code_core::db::message_repo::MessageRow,
    tools: Vec<(
        deepseek_code_core::db::message_repo::ToolCallRow,
        Option<std::time::Duration>,
    )>,
    turn: Option<deepseek_code_core::db::turn_repo::TurnRecord>,
    peer: bool,
}

impl TranscriptEntry {
    fn omit_restart_footer(&self, last: bool, view: Option<&ResumedView>) -> bool {
        last && view.is_some_and(|view| view.restart_continue)
            && self.turn.as_ref().is_none_or(|turn| {
                turn.status == deepseek_code_core::db::turn_repo::TurnStatus::Completed
            })
    }
}

impl TranscriptSource {
    pub(crate) fn new(session: &Session, id: &str) -> Result<Self> {
        Ok(Self::from_owner(
            session.store.db.open_session(id)?,
            session.paths.data_dir.clone(),
            session.workspace.clone(),
            session.binding_state().model.clone(),
        ))
    }

    pub(crate) fn from_owner(
        owner: deepseek_code_core::db::session_store::SessionDb,
        data_dir: std::path::PathBuf,
        workspace: std::path::PathBuf,
        model: String,
    ) -> Self {
        Self {
            owner,
            data_dir,
            workspace,
            model,
        }
    }

    // Release the session transaction before rendering consults the global inbox,
    // recipient directory or background task state.
    fn entries(&self, inline: bool) -> Result<Vec<TranscriptEntry>> {
        self.owner.read(|history| {
            let mut entries = Vec::new();
            for message in history.messages()? {
                deepseek_code_core::db::session_store::panel_access::checkpoint()?;
                let peer = message.role == "user"
                    && history.message_origin(&message.id)?.as_deref() == Some("peer");
                let (tools, turn) = if message.role != "user" && !message.is_compact_boundary {
                    (
                        history
                            .tools(&message.id)?
                            .into_iter()
                            .map(|tool| {
                                let elapsed = if inline {
                                    history
                                        .tool_duration(&tool.id)?
                                        .map(std::time::Duration::from_millis)
                                } else {
                                    None
                                };
                                Ok((tool, elapsed))
                            })
                            .collect::<Result<Vec<_>>>()?,
                        history.message_turn(&message.id)?,
                    )
                } else {
                    (Vec::new(), None)
                };
                entries.push(TranscriptEntry {
                    message,
                    tools,
                    turn,
                    peer,
                });
            }
            Ok(entries)
        })
    }

    pub(crate) fn details(&self) -> Result<Vec<crate::terminal::change_view::Line>> {
        let repo = self.owner.repository();
        let running = if repo.execution_active(&self.data_dir)? {
            repo.running_turn()?
        } else {
            None
        };
        read_conversation(
            self,
            true,
            None,
            running.is_some(),
            running.as_ref().map(|turn| turn.turn_id.as_str()),
            None,
        )
    }
}

fn conversation(
    session: &Session,
    id: &str,
    detailed: bool,
    recorded: Option<&mut crate::terminal::scrollback::Scrollback>,
    read_only: bool,
    running_turn: Option<&str>,
    resumed: Option<&mut ResumedView>,
) -> Result<Vec<crate::terminal::change_view::Line>> {
    read_conversation(
        &TranscriptSource::new(session, id)?,
        detailed,
        recorded,
        read_only,
        running_turn,
        resumed,
    )
}

mod default_history;

fn stored_boundary_rows(
    report: Option<&deepseek_code_core::services::compaction::CompactionResult>,
    message: &deepseek_code_core::db::message_repo::MessageRow,
    columns: usize,
) -> Vec<crate::terminal::change_view::Line> {
    let summary = message
        .content
        .strip_prefix(deepseek_code_core::services::compaction::SUMMARY_PREFIX)
        .unwrap_or(&message.content);
    crate::compaction::boundary_rows(report, summary, columns)
}

fn read_conversation(
    source: &TranscriptSource,
    detailed: bool,
    recorded: Option<&mut crate::terminal::scrollback::Scrollback>,
    read_only: bool,
    running_turn: Option<&str>,
    resumed: Option<&mut ResumedView>,
) -> Result<Vec<crate::terminal::change_view::Line>> {
    if crate::terminal::presentation::current().compact {
        compact_conversation(source, detailed, recorded, read_only, running_turn, resumed)
    } else {
        default_history::render(source, detailed, recorded, read_only, running_turn, resumed)
    }
}

struct PeerReplay {
    committed: std::collections::HashMap<String, deepseek_code_core::services::session_messages::PeerNotice>,
    pending: std::collections::VecDeque<deepseek_code_core::services::session_messages::PeerNotice>,
}

impl PeerReplay {
    fn new(source: &TranscriptSource, entries: &[TranscriptEntry]) -> Result<Self> {
        let ids: std::collections::HashSet<_> = entries
            .iter()
            .filter(|entry| entry.message.role == "user")
            .map(|entry| entry.message.id.as_str())
            .collect();
        let mut committed = std::collections::HashMap::new();
        let mut pending = std::collections::VecDeque::new();
        for notice in source.owner.peer_notice_history()? {
            if ids.contains(notice.id.as_str()) {
                committed.insert(notice.id.clone(), notice);
            } else {
                pending.push_back(notice);
            }
        }
        Ok(Self { committed, pending })
    }

    /// Emit pending mail up to this row and replace a committed peer envelope once.
    fn visit(
        &mut self,
        source: &TranscriptSource,
        entry: Option<&TranscriptEntry>,
        lines: &mut Vec<crate::terminal::change_view::Line>,
        mut recorded: Option<&mut crate::terminal::scrollback::Scrollback>,
        mut resumed: Option<&mut ResumedView>,
        width: usize,
    ) -> Result<bool> {
        while self.pending.front().is_some_and(|notice| {
            entry.is_none_or(|entry| notice.created_at <= entry.message.created_at)
        }) {
            let notice = self.pending.pop_front().unwrap();
            record_incoming(
                &notice,
                lines,
                recorded.as_deref_mut(),
                resumed.as_deref_mut(),
                width,
            );
        }
        let Some(entry) = entry.filter(|entry| entry.message.role == "user") else {
            return Ok(false);
        };
        let message = &entry.message;
        if let Some(view) = resumed.as_deref_mut() {
            view.user_messages.insert(message.id.clone());
        }
        let notice = match self.committed.remove(&message.id) {
            None if entry.peer => {
                committed_peer_notice(&source.owner, &message.id, &message.created_at, &message.content)?
            }
            other => other,
        };
        if let Some(notice) = notice {
            record_incoming(&notice, lines, recorded, resumed, width);
            return Ok(true);
        }
        Ok(false)
    }
}

fn compact_conversation(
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
    let owner = &source.owner;
    let rows = source.entries(recorded.is_some())?;
    let mut mail = PeerReplay::new(source, &rows)?;
    let mut lines = Vec::new();
    let mut tool_number = 0;
    // Replay writes in order: today's session list must not rewrite an older footer.
    let mut todos = Vec::new();
    for (index, entry) in rows.iter().enumerate() {
        deepseek_code_core::db::session_store::panel_access::checkpoint()?;
        let message = &entry.message;
        if mail.visit(
            source, Some(entry), &mut lines, recorded.as_deref_mut(), resumed.as_deref_mut(), width,
        )? {
            continue;
        }
        if detailed {
            separate_block(&mut lines);
        }
        let message_start = lines.len();
        if message.is_compact_boundary {
            let report = owner.read(|history| history.compaction_notice(&message.id))?;
            lines.extend(stored_boundary_rows(report.as_ref(), message, columns));
            if let Some(recorded) = recorded.as_deref_mut() {
                record_lines(recorded, &lines[message_start..], columns.saturating_sub(1));
            }
            continue;
        }
        if message.role == "user" {
            if let Some(summary) = crate::background_commands::notification_text(&message.content) {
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
        if let (Some(recorded), Some(thinking)) = (
            recorded.as_deref_mut(),
            message
                .thinking
                .as_deref()
                .filter(|text| !text.trim().is_empty()),
        ) {
            if recorded.needs_separator() {
                recorded.push(String::new(), None);
            }
            let (short, full) = tool_view::thought(thinking, None);
            let (id, rows) = recorded.block(short, full);
            for row in rows {
                recorded.push(row, Some(id));
            }
        }
        if let Some(thinking) = message
            .thinking
            .as_deref()
            .filter(|text| detailed && !text.trim().is_empty())
        {
            separate_block(&mut lines);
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
        if let Some(recorded) = recorded.as_deref_mut() {
            record_lines(recorded, &lines[message_start..], width);
        }
        let in_running_turn = read_only
            && running_turn.is_some_and(|turn| {
                entry
                    .turn
                    .as_ref()
                    .is_some_and(|record| record.turn_id == turn)
            });
        for (tool, elapsed) in &entry.tools {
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
            let display_output = tool_view::display_receipt(&tool.name, output, Some(owner));
            let output = display_output.as_ref();
            let receipt = tool_view::shell_receipt(&tool.name, output, tool.is_error);
            if let Some(recorded) = recorded.as_deref_mut() {
                let short = tool_view::finished(
                    &tool.name,
                    &input,
                    output,
                    tool.is_error,
                    None,
                    Some(&source.workspace),
                );
                let full = tool_view::expanded_block(
                    &tool.name,
                    &input,
                    output,
                    tool.is_error,
                    *elapsed,
                    Some(&source.workspace),
                );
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
                if let Some(task) = &receipt {
                    recorded.bind_background(
                        id,
                        source.data_dir.clone(),
                        owner.id().into(),
                        task.clone(),
                    );
                }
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
                    let full = tool_view::expanded(
                        &tool.name,
                        &input,
                        output,
                        tool.is_error,
                        Some(&source.workspace),
                    );
                    match &receipt {
                        Some(task) => task.details(
                            tool_view::full_header(&full),
                            &source.data_dir,
                            owner.id(),
                            false,
                        ),
                        None => full,
                    }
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
        if entry.omit_restart_footer(index + 1 == rows.len(), resumed.as_deref()) {
            continue;
        }
        let saved = source
            .data_dir
            .join("state/turn-completions")
            .join(hex_message_id(&message.id));
        // Only the final legacy message has a fallback; intermediate tool
        // messages must not be presented as completed turns.
        if saved.is_file() || index + 1 == rows.len() {
            if let Some(status) =
                completion_for_message(&source.data_dir, message, entry.turn.as_ref())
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
    mail.visit(source, None, &mut lines, recorded, resumed, width)?;
    Ok(lines)
}

/// A current fork can contain the committed model envelope without the source session's inbox.
pub(crate) fn committed_peer_notice(
    owner: &deepseek_code_core::db::session_store::SessionDb,
    id: &str,
    created_at: &str,
    text: &str,
) -> Result<Option<deepseek_code_core::services::session_messages::PeerNotice>> {
    Ok(owner.peer_notice_for_message(id)?.or_else(|| {
        let (_, envelope) = text.split_once('\n')?;
        let envelope: serde_json::Value = serde_json::from_str(envelope).ok()?;
        // A branch assigns a new local row ID and preserves the original envelope.
        let peer = envelope["from_session"].as_str()?;
        let (display_name, sender_title) = owner
            .peer_labels(peer)
            .unwrap_or_else(|| (None, "Agent".into()));
        Some(deepseek_code_core::services::session_messages::PeerNotice {
            id: envelope["message_id"].as_str()?.to_owned(),
            created_at: created_at.to_owned(),
            sender_title,
            sender: display_name.unwrap_or_else(|| peer.to_owned()),
            state: "context_committed".into(),
            content: envelope["content"].as_str()?.to_owned(),
        })
    }))
}

fn record_incoming(
    notice: &deepseek_code_core::services::session_messages::PeerNotice,
    lines: &mut Vec<crate::terminal::change_view::Line>,
    recorded: Option<&mut crate::terminal::scrollback::Scrollback>,
    resumed: Option<&mut ResumedView>,
    width: usize,
) {
    if let Some(view) = resumed {
        view.incoming.insert(notice.id.clone());
    }
    let message = crate::terminal::tool_view::incoming_rows(notice);
    separate_block(lines);
    if let Some(history) = recorded {
        if history.needs_separator() {
            history.push(String::new(), None);
        }
        record_lines(history, &message, width);
    }
    lines.extend(message);
}

/// What Up recalls during a turn: the lines shared with the prompt, or the
/// saved prompts when this process has no prompt of its own.
pub fn recalled_lines(session: &Session) -> Result<Vec<String>> {
    let lines = crate::terminal::sent_lines();
    if lines.is_empty() { prompt_history(session) } else { Ok(lines) }
}

/// User-typed prompts for this session only, in chronological order, for
/// up-arrow history recall and search. Excludes compaction summaries, task
/// notifications, peer messages, and generated prompts.
pub fn prompt_history(session: &Session) -> Result<Vec<String>> {
    session.selected_session()?.read(|history| {
        let mut prompts = Vec::new();
        let push = |prompts: &mut Vec<String>, text: String| {
            if !text.trim().is_empty()
                && !crate::background_commands::is_notification(&text)
                && prompts.last() != Some(&text)
            {
                prompts.push(text);
            }
        };
        for message in history.messages()? {
            if message.is_compact_boundary {
                continue;
            }
            if message.role == "user" {
                let origin = history.message_origin(&message.id)?;
                if matches!(
                    origin.as_deref(),
                    Some("compaction" | "task_notification" | "peer" | "summary" | "generated")
                ) {
                    continue;
                }
                push(&mut prompts, message.content);
            } else if message.role == "assistant" {
                for tool in history.tools(&message.id)? {
                    for input in history.delivered_inputs(&tool.id)? {
                        if input.origin == "user" {
                            push(&mut prompts, input.text);
                        }
                    }
                }
            }
        }
        Ok(prompts)
    })
}

#[test]
fn replay_rows_add_one_hint_only_when_rows_are_hidden() {
    let mut recorded = crate::terminal::scrollback::Scrollback::default();
    for index in 0..10 {
        recorded.push(format!("row {index}"), None);
    }
    assert_eq!(replay_rows_for(&recorded, 24), recorded.all());
    let rows = replay_rows_for(&recorded, 3);
    assert_eq!(rows.len(), 7);
    assert!(rows[0].contains("PageUp or scroll up for earlier messages"));
    assert_eq!(rows[1..], recorded.all()[4..]);
}

#[cfg(test)]
fn rendered_answer(content: &str, width: usize, color: bool) -> Vec<String> {
    let mut markdown = crate::terminal::markdown::MarkdownStream::new(color);
    markdown.set_width(width.saturating_sub(2));
    let mut rendered = Vec::new();
    for line in content.lines() {
        rendered.extend(markdown.line(line));
    }
    rendered.extend(markdown.finish());
    rendered
        .iter()
        .enumerate()
        .flat_map(|(index, line)| {
            crate::terminal::markdown::wrap_styled(
                line,
                if index == 0 { "● " } else { "  " },
                "  ",
                width,
            )
        })
        .collect()
}

#[test]
fn resumed_answers_keep_markdown_colors_and_flush_tables() {
    let content = "## Heading\nUse `code` and **bold**\n| A | B |\n| --- | --- |\n| one | two |";
    let colored = rendered_answer(content, 80, true).join("\n");
    assert!(colored.contains("\x1b["));
    assert!(colored.contains("one"));
    assert!(!colored.contains("**bold**"));
    assert!(!rendered_answer(content, 80, false)
        .join("\n")
        .contains("\x1b["));
}

#[cfg(test)]
async fn pending_read_fixture() -> (
    tempfile::TempDir,
    Session,
    deepseek_code_core::db::turn_repo::TurnTimer,
    String,
) {
    use clap::Parser;
    use deepseek_code_core::db::{message_repo, turn_repo};
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let provider = serde_json::from_value(serde_json::json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"fixture-only","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    let selection = crate::config::Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "fixture".into(),
    };
    let cli = crate::args::Cli::parse_from(["dcl", "--print"]);
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(root.path(), "fixture", "fixture").unwrap();
    let session = Session::open(&cli, &paths, selection, Some(&id))
        .await
        .unwrap();
    let shard = session.store.db.open_session(&id).unwrap();
    shard.admit_prompt("already rendered question", None, "typed").unwrap();
    let mut timer = turn_repo::TurnTimer::in_session(shard).unwrap();
    let message = timer.ensure_segment().unwrap();
    session
        .store
        .db
        .shard_sql(&id, |conn| -> Result<()> {
            message_repo::update_message_content(conn, &message, "published answer\n")?;
            message_repo::insert_tool_call(
                conn,
                "completed",
                &message,
                "Read",
                Some(r#"{"file_path":"completed.txt"}"#),
                Some("contents"),
                false,
                0,
            )?;
            message_repo::insert_tool_call(
                conn,
                "running",
                &message,
                "Read",
                Some(r#"{"file_path":"running.txt"}"#),
                None,
                false,
                1,
            )?;
            Ok(())
        })
        .unwrap()
        .unwrap();
    (root, session, timer, message)
}

#[tokio::test]
async fn active_session_preview_marks_only_the_owned_unfinished_call() {
    let (root, mut session, _timer, _) = pending_read_fixture().await;
    let owner = session.selected_session().unwrap();
    let other = session
        .store
        .create(root.path(), "fixture", "fixture")
        .unwrap();
    session
        .resume_saved(&session.paths.clone(), &other)
        .await
        .unwrap();
    for compact in [false, true] {
        let _layout = crate::terminal::presentation::scoped(false, compact);
        let preview =
            || crate::terminal::change_view::plain(&transcript_of(&session, owner.id()).unwrap());
        let lease = owner.acquire_execution().unwrap();
        let active = preview();
        assert!(active.contains("○ #2 Read(running.txt)"), "{active}");
        assert!(active.contains("● #1 Read(completed.txt)"), "{active}");
        drop(lease);
        let stored = preview();
        assert!(
            stored.contains("● #2 Read(running.txt)") && !stored.contains('○'),
            "{stored}"
        );
    }
}

#[tokio::test]
async fn a_resumed_read_only_view_seeds_the_observer_without_replaying() {
    use deepseek_code_core::db::message_repo;
    let (root, session, timer, message) = pending_read_fixture().await;
    let paths = &session.paths;
    let id = session.id.clone();
    let turn = timer.record().turn_id.clone();
    let mut recorded = crate::terminal::scrollback::Scrollback::default();
    let mut view = ResumedView {
        identity: session
            .selected_session()
            .unwrap()
            .repository()
            .observation_identity()
            .to_owned(),
        ..Default::default()
    };
    conversation(
        &session,
        &id,
        false,
        Some(&mut recorded),
        true,
        Some(&turn),
        Some(&mut view),
    )
    .unwrap();
    let recorded_text = recorded
        .all()
        .iter()
        .map(|row| crate::terminal::tool_view::plain_terminal_text(row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(recorded_text.contains("#1 Read(completed.txt)"), "{recorded_text}");
    assert!(recorded_text.contains("already rendered question"), "{recorded_text}");
    assert!(
        !recorded_text.contains("running.txt") && !recorded_text.contains("No result recorded"),
        "a still-running call is left for the observer: {recorded_text}"
    );
    let seeded = view.messages.get(&message).expect("resumed message cursor");
    assert_eq!(seeded.text_seen, "published answer\n".len());
    assert!(seeded.tools.contains("completed"));
    assert!(!seeded.tools.contains("running"));

    // The observer takes over exactly the rendered history.
    let mut observer = crate::observe::Observer::default();
    observer.seed_from_resumed(view);
    // The REPL prints the occupancy banner and preannounces before polling.
    observer.preannounce(&session).unwrap();
    let _lease = session
        .store
        .db
        .open_session(&id)
        .unwrap()
        .acquire_execution()
        .unwrap();
    let first = observer
        .poll_at(&paths.data_dir, &session.store.db, &id, Some(root.path()))
        .unwrap();
    assert!(first.updates.is_empty(), "replayed: {:?}", first.updates);

    // New text and the running call's result appear once, numbered next.
    session
        .store
        .db
        .shard_sql(&id, |conn| -> Result<()> {
            message_repo::update_message_content(conn, &message, "published answer\nnew line\n")?;
            conn.execute(
                "UPDATE deepseek_code_tool_calls SET output='later result' WHERE id='running'",
                [],
            )?;
            Ok(())
        })
        .unwrap()
        .unwrap();
    let second = observer
        .poll_at(&paths.data_dir, &session.store.db, &id, Some(root.path()))
        .unwrap();
    let text: Vec<String> = second
        .updates
        .iter()
        .flat_map(|update| match update {
            crate::observe::Update::Text { lines, .. } => lines.clone(),
            _ => Vec::new(),
        })
        .collect();
    assert!(text.iter().any(|line| line == "new line"), "{text:?}");
    let tools: Vec<&crate::observe::ToolUpdate> = second
        .updates
        .iter()
        .filter_map(|update| match update {
            crate::observe::Update::Tool(tool) => Some(tool),
            _ => None,
        })
        .collect();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].number, 2);
    assert_eq!(tools[0].output, "later result");
    std::mem::forget(timer);
}

#[tokio::test]
async fn all_tools_keep_numbers_in_resume_and_detailed_transcript() {
    use clap::Parser;
    use deepseek_code_core::db::message_repo;
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let provider = serde_json::from_value(serde_json::json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"fixture-only","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    let selection = crate::config::Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "fixture".into(),
    };
    let cli = crate::args::Cli::parse_from(["dcl", "--print"]);
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(root.path(), "fixture", "fixture").unwrap();
    let session = Session::open(&cli, &paths, selection, Some(&id))
        .await
        .unwrap();
    let names = ["Read", "Grep", "Edit", "Bash", "mcp__codegraph__explore"];
    session
        .store
        .db
        .shard_sql(&id, |conn| -> Result<()> {
            message_repo::insert_message(
                conn,
                "answer",
                &id,
                "assistant",
                "done",
                None,
                "2026-11-02T00:00:00Z",
                false,
                0,
            )?;
            for (index, name) in names.iter().enumerate() {
                message_repo::insert_tool_call(
                    conn,
                    &format!("call-{index}"),
                    "answer",
                    name,
                    Some("{}"),
                    Some("ok"),
                    false,
                    index as i64,
                )?;
            }
            conn.execute("UPDATE deepseek_code_manifest SET message_count=(SELECT count(*) FROM deepseek_code_messages),content_revision=content_revision+1",[])?;
                Ok(())
        })
        .unwrap()
        .unwrap();
    for detailed in [false, true] {
        let lines = conversation(&session, &id, detailed, None, false, None, None).unwrap();
        let text = crate::terminal::change_view::plain(&lines);
        for (index, name) in names.iter().enumerate() {
            assert!(text.contains(&format!("#{} {name}", index + 1)), "{text}");
        }
    }
    let mut display = crate::terminal::live::TurnDisplay::new(
        false,
        "ask",
        &paths.layout().config_file("keybindings.json"),
        vec![],
    )
    .unwrap();
    display.restore_numbers(&session).unwrap();
    let snapshot = serde_json::json!({"id":"request-fixture","startedAt":1000,"model":"fixture","status":"completed","inputTokens":123000,"outputTokens":22600,"normalizedUsage":{"input_uncached":123000,"output":22600},"usage":{"prompt_tokens":123000,"completion_tokens":22600},"systemPrompt":"must not be copied into live accounting"});
    crate::session_commands::save_live_requests(&session, &[snapshot.clone()]).unwrap();
    let live = crate::session_commands::live_requests(&session).unwrap();
    assert!(live[0].get("systemPrompt").is_none());
    let before = crate::status_commands::text(&session, "").await.unwrap();
    assert!(
        before.contains("146K total  (123K input + 22.6K output)"),
        "{before}"
    );
    session
        .store
        .db
        .shard_sql(&id, |conn| {
            message_repo::save_request_snapshots(conn, "answer", &serde_json::json!([snapshot]))
        })
        .unwrap()
        .unwrap();
    let after = crate::status_commands::text(&session, "").await.unwrap();
    assert!(
        after.contains("146K total  (123K input + 22.6K output)"),
        "{after}"
    );
    for _ in 0..10 {
        crate::session_commands::step_effort(&session, true)
            .await
            .unwrap();
    }
    assert_eq!(
        crate::session_commands::session_effort(&session)
            .unwrap()
            .as_deref(),
        Some("max")
    );
    for _ in 0..10 {
        crate::session_commands::step_effort(&session, false)
            .await
            .unwrap();
    }
    assert_eq!(
        crate::session_commands::session_effort(&session).unwrap(),
        None
    );
    session.close().await.unwrap();
}

/// A finished compaction. `cancelled_after_commit` means the boundary and its
/// file were already saved when the user pressed Esc; only the remaining post
/// steps were stopped.
pub struct Compacted {
    pub report: deepseek_code_core::services::compaction::CompactionResult,
    pub cancelled_after_commit: bool,
}

/// `/compact [instructions]`: summarize the session; returns the committed
/// result with its duration and summary file. Shared by the REPL and print mode.
pub async fn compact(
    paths: &RuntimePaths,
    session: &Session,
    instructions: &str,
    trigger: &str,
    mut cancel: Option<crate::terminal::input::CancelWatch>,
) -> Result<Compacted> {
    use deepseek_code_core::services::compaction::CompactionTracker;
    let context = crate::services::context(paths)?;
    let tracker = CompactionTracker::default();
    if !session.uses_worker() {
        session.configure_turn_host(false)?;
    }
    let state = session.binding_state();
    let compacted = {
        let future = crate::hook_progress::during(
            &session.id,
            session.sdk_permissions.is_none(),
            deepseek_code_core::services::compaction::compact_on_host(
                &session.engine, session,
                &context,
                &session.workspace,
                &session.id,
                &state.provider_id,
                &state.model,
                instructions.trim(),
                trigger,
                Some(&tracker),
            ),
        );
        tokio::pin!(future);
        loop {
            tokio::select! {
                biased;
                // Cancelling also releases pending SDK callbacks. Check the recorded
                // boundary before those callbacks can resume the provider operation.
                _ = session.sdk_cancelled() => break committed_after_cancel(session, &tracker, "Compaction interrupted before it was saved; original transcript retained")?,
                report = &mut future => break Compacted { report: report?, cancelled_after_commit: false },
                // The input owner forwards Esc/Ctrl+C here while the prompt loop
                // is paused. The branch re-checks the recorded outcome instead
                // of trusting a value captured when the select began: a cancel
                // that arrives after the boundary transaction keeps the real
                // committed result, stops the remaining post steps, and is
                // never reported as an unsaved compaction.
                _ = wait_for_cancel(cancel.as_mut()) => break committed_after_cancel(session, &tracker, "Compaction interrupted before it was saved; original transcript retained")?,
                _ = crate::signals::interrupted() => break committed_after_cancel(session, &tracker, "Compaction interrupted; check /history for a completed summary. Original transcript retained")?,
            }
        }
        // The block ends here, so a cancel after the commit drops the future
        // and stops the post-compaction hooks instead of waiting for them.
    };
    // A manual compaction supersedes any request the model queued.
    for warning in &compacted.report.warnings {
        command_eprintln!("Hook: {warning}");
    }
    Ok(compacted)
}

/// The result to report when the user cancels. A committed compaction keeps
/// its saved boundary, file and count and is never reported as unsaved; its
/// duration is measured when this returns, so the wait after the commit is
/// included. Nothing is regenerated, exported or counted again.
pub(crate) fn committed_after_cancel(
    session: &Session,
    tracker: &deepseek_code_core::services::compaction::CompactionTracker,
    unsaved: &str,
) -> Result<Compacted> {
    match tracker.outcome() {
        Some(outcome) => {
            let mut report: deepseek_code_core::services::compaction::CompactionResult =
                outcome.into();
            report.duration_ms = tracker.elapsed_ms();
            report.save_notice(&session.selected_session()?.repository());
            Ok(Compacted {
                report,
                cancelled_after_commit: true,
            })
        }
        None => anyhow::bail!("{unsaved}"),
    }
}

/// Wait for an interactive cancel key; keep waiting when no watch is armed or
/// when the reader stopped without one.
async fn wait_for_cancel(watch: Option<&mut crate::terminal::input::CancelWatch>) {
    match watch {
        Some(watch) => {
            if !watch.wait().await {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// `12s` under a minute, `<1s` below a second, `1m 23s` or `1h 2m 3s` above.
pub(crate) use deepseek_code_core::services::compaction::format_duration;

pub(crate) fn context_text(session: &Session) -> Result<String> {
    let rows = session.selected_session()?.read(|r| r.messages())?;
    let start = rows
        .iter()
        .rposition(|row| row.is_compact_boundary)
        .unwrap_or(0);
    let bytes: usize = rows[start..].iter().map(|row| row.content.len()).sum();
    Ok(format!("Saved messages: {}\nActive messages: {}\nActive message text: {bytes} UTF-8 bytes\nCompacted: {}\nCounts exclude system instructions and tool payloads; this is not a token estimate.", rows.len(), rows.len() - start, rows.iter().any(|row| row.is_compact_boundary)))
}

pub async fn handle(
    line: &str,
    paths: &RuntimePaths,
    session: &mut Session,
    input: Option<&mut crate::terminal::input::TerminalInput>,
) -> Result<bool> {
    let line = line.trim();
    let (command, argument) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let command = crate::command_catalog::canonical(command);
    if command == "/worktree" {
        crate::startup_options::worktree_startup::handle(argument, session).await?;
        return Ok(true);
    }
    if crate::feedback_commands::handle(command, argument, session).await? {
        return Ok(true);
    }
    if crate::resource_commands::handle(command, argument, paths).await? {
        return Ok(true);
    }
    if crate::account_commands::handle(command, argument, paths, session).await? {
        return Ok(true);
    }
    if crate::rewind_commands::handle(command, argument, paths, session).await? {
        return Ok(true);
    }
    if crate::display_commands::handle(command, argument, paths, session).await? {
        return Ok(true);
    }
    if crate::session_commands::handle(command, argument, paths, session).await? {
        return Ok(true);
    }
    match command {
        "/status" => crate::status_commands::run(session, argument).await?,
        "/compact" => {
            let watch = match input {
                Some(input) => input.watch_cancel()?,
                None => None,
            };
            let compacted = compact(paths, session, argument, "manual", watch).await?;
            let report = &compacted.report;
            crate::terminal::print_recorded_rows(&crate::compaction::compact_output(
                report,
                crate::compaction::terminal_width(),
            ))?;
            if compacted.cancelled_after_commit {
                command_eprintln!(
                    "     Stopped the remaining post-compaction steps by request; the summary above was already saved."
                );
            }
        }
        "/clear" => {
            ensure!(argument.trim().is_empty(), "Usage: /clear");
            let previous = session.id.clone();
            session.clear().await?;
            command_eprintln!(
                "New session: {}. Previous history retained: {previous}",
                session.id
            );
        }
        "/context" => {
            ensure!(argument.trim().is_empty(), "Usage: /context");
            command_eprintln!("{}", context_text(session)?);
        }
        "/permissions" => {
            crate::permission_commands::handle(argument, session).await?;
        }
        "/role" => {
            use deepseek_code_core::super_agent::Role;
            let current =
                deepseek_code_core::super_agent::role::load(&session.selected_session()?, &session.id)?;
            let wanted = argument.trim();
            if wanted.is_empty() {
                command_eprintln!(
                    "Role: {}. Use /role agent or /role router. The role is independent of the permission mode.",
                    current.as_str()
                );
            } else {
                let role = Role::parse(wanted)?;
                if role.is_router() {
                    session.activate_router_policy()?;
                }
                deepseek_code_core::super_agent::role::set(&session.store.db, &session.id, role)?;
                command_eprintln!(
                    "Role set to {}. {}",
                    role.as_str(),
                    match role {
                        Role::Router => "New tasks are scheduled through the host orchestrator; business-code editing tools are blocked.",
                        Role::Agent => "This session behaves like a regular Agent.",
                    }
                );
            }
        }
        "/rename" => {
            let title = argument.trim();
            rename(&session.store, &session.id, title)?;
            command_eprintln!("Session renamed: {title}");
        }
        "/sessions" => {
            ensure!(argument.trim().is_empty(), "Usage: /sessions");
            let sessions = session
                .store
                .db
                .conversations()?;
            command_println!("{}", serde_json::to_string_pretty(&sessions)?);
        }
        "/mcp" if argument.trim().is_empty() && crate::terminal::picker::available() => {
            crate::mcp_menu::run(session).await?;
        }
        "/mcp" => {
            use clap::Parser;
            let mut words = crate::display_commands::split_arguments(argument)?;
            if words.is_empty() {
                words.push("list".into());
            }
            let parsed = crate::args::Cli::try_parse_from(
                ["dcl".into(), "mcp".into()].into_iter().chain(words),
            )?;
            let Some(crate::args::Commands::Mcp { action }) = parsed.command else {
                unreachable!()
            };
            let op = crate::mcp_commands::operation(&action)?;
            crate::mcp_commands::display(session.mcp_call(op).await?)?;
        }
        "/end" | "/cancel" => {
            command_eprintln!("No unfinished prompt. Use /multiline to compose one.")
        }
        _ => return crate::extended_commands::handle(command, argument, paths, session).await,
    }
    Ok(true)
}

fn rename(store: &SessionStore, id: &str, title: &str) -> Result<()> {
    ensure!(!title.is_empty(), "Usage: /rename TITLE");
    ensure!(
        title.chars().count() <= 200,
        "Session titles must be at most 200 characters"
    );
    store.db.rename_session(id, title)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_send_resolves_the_recipient_after_reading_the_session() {
        use deepseek_code_core::db::message_repo::ToolCallRow;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let sender = store.create(dir.path(), "model", "provider").unwrap();
        let peer = store.create(dir.path(), "model", "provider").unwrap();
        store.db.rename_session(&peer, "Recipient").unwrap();
        let owner = store.db.open_session(&sender).unwrap();
        let context = crate::services::context(&paths).unwrap();
        let sent = deepseek_code_core::services::session_messages::send(
            &context,
            &sender,
            &peer,
            "saved message",
        )
        .unwrap();
        let receipt = json!({"recipient_name":"Agent", "state":"queued", "message":sent});
        store.db.rename_session(&peer, "After").unwrap();
        owner
            .write(|history| {
                history.append("user", "send the message")?;
                let message_id = history.append("assistant", "")?;
                history.tool(
                    &ToolCallRow {
                        id: "send-1".into(),
                        message_id,
                        name: "SendMessage".into(),
                        input: Some(
                            json!({"operation":"send","to":peer,"content":"saved message"})
                                .to_string(),
                        ),
                        output: Some(receipt.to_string()),
                        is_error: false,
                        sort_order: 0,
                    },
                    None,
                )
            })
            .unwrap();
        let source = TranscriptSource {
            owner,
            data_dir: paths.data_dir,
            workspace: dir.path().to_owned(),
            model: "model".into(),
        };
        for compact in [false, true] {
            for e_ink in [false, true] {
                let _settings = crate::terminal::presentation::scoped(e_ink, compact);
                let mut replay = crate::terminal::scrollback::Scrollback::default();
                read_conversation(&source, false, Some(&mut replay), false, None, None).unwrap();
                let idle = crate::terminal::change_view::plain(&source.details().unwrap());
                let active = crate::terminal::tool_view::plain_terminal_text(
                    &replay.detailed_rows(120, false).join("\n"),
                );
                let inline =
                    crate::terminal::tool_view::plain_terminal_text(&replay.all().join("\n"));
                let block = "● #1 SendMessage(Recipient,queued)\n  ⎿  saved message";
                for text in [&idle, &active, &inline] {
                    assert_eq!(text.matches(block).count(), 1, "{text}");
                }
            }
        }
        use deepseek_code_core::db::session_store::Branch;
        let receipt_id = receipt["message"]["id"].as_str().unwrap();
        let before_call = source
            .owner
            .branch(
                "before-send",
                Branch::Through {
                    message: None,
                    index: Some(0),
                },
            )
            .unwrap();
        assert_eq!(before_call.sent_recipient_label(receipt_id).unwrap(), None);
        let fork = source.owner.branch("full-fork", Branch::Full).unwrap();
        assert_eq!(
            fork.sent_recipient_label(receipt_id).unwrap().as_deref(),
            Some("Recipient")
        );
        source.owner.delete().unwrap();
        let descendant = fork.branch("second-fork", Branch::Full).unwrap();
        fork.delete().unwrap();
        assert_eq!(
            descendant
                .sent_recipient_label(receipt_id)
                .unwrap()
                .as_deref(),
            Some("Recipient")
        );
    }

    #[test]
    fn durations_use_seconds_minutes_and_hours() {
        assert_eq!(format_duration(0), "<1s");
        assert_eq!(format_duration(999), "<1s");
        assert_eq!(format_duration(1_000), "1s");
        assert_eq!(format_duration(59_999), "59s");
        assert_eq!(format_duration(60_000), "1m 0s");
        assert_eq!(format_duration(83_000), "1m 23s");
        assert_eq!(format_duration(3_723_000), "1h 2m 3s");
    }

    #[test]
    fn restart_continue_replays_answers_but_not_the_final_todo_footer() {
        use deepseek_code_core::db::message_repo::ToolCallRow;

        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(dir.path(), "model", "provider").unwrap();
        let owner = store.db.open_session(&id).unwrap();
        let (first, last) = owner.write(|history| {
            let first = history.append("assistant", "Earlier answer")?;
            history.append("user", "Restart and continue")?;
            let last = history.append("assistant", "Answer before restart")?;
            history.tool(&ToolCallRow {
                id: "todo-1".into(),
                message_id: last.clone(),
                name: "TodoWrite".into(),
                input: Some(r#"{"todos":[{"content":"Verify after restart","status":"in_progress"}]}"#.into()),
                output: Some("ok".into()),
                is_error: false,
                sort_order: 0,
            }, None)?;
            Ok((first, last))
        }).unwrap();
        let directory = paths.data_dir.join("state/turn-completions");
        std::fs::create_dir_all(&directory).unwrap();
        for (message, footer) in [(first, "Earlier footer"), (last, "Restart turn footer")] {
            std::fs::write(directory.join(hex_message_id(&message)), footer).unwrap();
        }
        let source = TranscriptSource::from_owner(owner, paths.data_dir, dir.path().into(), "model".into());
        for compact in [false, true] {
            let _layout = crate::terminal::presentation::scoped(false, compact);
            for restart_continue in [true, false] {
                let mut history = crate::terminal::scrollback::Scrollback::default();
                let mut view = ResumedView { restart_continue, ..Default::default() };
                read_conversation(&source, false, Some(&mut history), false, None, Some(&mut view)).unwrap();
                let text = crate::terminal::tool_view::plain_terminal_text(&history.all().join("\n"));
                assert!(text.contains("Earlier footer"));
                let (_, tail) = text.split_once("Answer before restart").unwrap();
                assert_eq!(tail.contains("Todos ("), !restart_continue, "{text}");
                assert_eq!(tail.contains("Restart turn footer"), !restart_continue, "{text}");
            }
        }
    }

    #[test]
    fn resumed_notice_offers_only_what_the_session_can_do() {
        assert!(resumed_notice(None).contains("Use /continue or send a new task"));
        let job = |status: &str| {
            serde_json::from_value::<deepseek_code_core::services::background_sessions::Job>(serde_json::json!({
            "id": "task-1", "parent_session_id": "s", "session_id": "s", "title": "t", "status": status,
            "supervisor_pid": null, "child_pid": null, "started_ms": 0, "heartbeat_ms": 0,
            "finished_ms": null, "exit_code": null, "error": null,
        })).unwrap()
        };
        let running = resumed_notice(Some(&job("running")));
        assert!(
            running.contains("Use /continue to return") && running.contains("/tasks cancel task-1")
        );
        assert!(!running.contains("send a new task"));
        let stuck = resumed_notice(Some(&job("unresponsive")));
        assert!(stuck.contains("/tasks show task-1") && !stuck.contains("/continue"));
    }

    #[test]
    fn completion_restores_exact_status_and_never_leaks_to_another_message() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(dir.path(), "model", "provider").unwrap();
        store.append(&id, "assistant", "Finished").unwrap();
        store.append(&id, "user", "Next turn").unwrap();
        let messages = store
            .db
            .shard_sql(&id, |conn| {
                deepseek_code_core::db::message_repo::get_messages_by_conversation(conn, &id)
            })
            .unwrap()
            .unwrap();
        assert!(completion_for_message(&paths.data_dir, &messages[0], None)
            .unwrap()
            .contains("duration unavailable"));
        let directory = paths.data_dir.join("state/turn-completions");
        std::fs::create_dir_all(&directory).unwrap();
        let status = "✻ Worked for 1m 30s · done 5:45 PM";
        std::fs::write(directory.join(hex_message_id(&messages[0].id)), status).unwrap();
        assert_eq!(
            completion_for_message(&paths.data_dir, &messages[0], None).as_deref(),
            Some(status)
        );
        assert_eq!(
            completion_for_message(&paths.data_dir, &messages[1], None),
            None
        );
    }

    #[test]
    fn rename_persists_without_losing_history_and_rejects_empty_titles() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(dir.path(), "model", "provider").unwrap();
        store.append(&id, "user", "Keep this message").unwrap();
        let before = store.history(&id).unwrap();
        rename(&store, &id, "新的会话").unwrap();
        assert!(rename(&store, &id, "").is_err());
        let reopened = SessionStore::new(paths.open_database().unwrap());
        assert_eq!(
            reopened.resume(&id).unwrap().title.as_deref(),
            Some("新的会话")
        );
        assert_eq!(reopened.history(&id).unwrap(), before);
    }

    #[tokio::test]
    async fn prompt_history_is_isolated_per_session_and_excludes_non_user_origins() {
        use clap::Parser;
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let make_selection = || crate::config::Selection {
            providers: vec![serde_json::from_value(serde_json::json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"fixture-only","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap()],
            provider_id: "fixture".into(),
            model: "fixture".into(),
        };
        let cli = crate::args::Cli::parse_from(["dcl", "--print"]);
        let store = SessionStore::new(paths.open_database().unwrap());
        let s1 = store.create(dir.path(), "fixture", "fixture").unwrap();
        let s2 = store.create(dir.path(), "fixture", "fixture").unwrap();

        let session1 = Session::open(&cli, &paths, make_selection(), Some(&s1))
            .await
            .unwrap();
        let shard1 = session1.selected_session().unwrap();
        shard1.admit_prompt("session-1-first", None, "typed").unwrap();
        shard1
            .admit_prompt("[Conversation summary]", None, "compaction")
            .unwrap();
        shard1
            .admit_prompt("<task-notification>\n<task-id>1</task-id>\n</task-notification>", None, "task_notification")
            .unwrap();
        shard1
            .admit_prompt("Peer message received", None, "peer")
            .unwrap();
        shard1
            .admit_prompt("session-1-second", None, "typed")
            .unwrap();

        let session2 = Session::open(&cli, &paths, make_selection(), Some(&s2))
            .await
            .unwrap();
        let shard2 = session2.selected_session().unwrap();
        shard2.admit_prompt("session-2-only", None, "typed").unwrap();
        assert_eq!(
            prompt_history(&session1).unwrap(),
            vec!["session-1-first", "session-1-second"]
        );
        assert_eq!(
            prompt_history(&session2).unwrap(),
            vec!["session-2-only"]
        );
    }

    #[tokio::test]
    async fn conversation_renders_steered_turn_in_chronological_order_with_completion() {
        use clap::Parser;
        use deepseek_code_core::db::{message_repo, turn_repo};
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let provider = serde_json::from_value(serde_json::json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"fixture-only","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
        let selection = crate::config::Selection {
            providers: vec![provider],
            provider_id: "fixture".into(),
            model: "fixture".into(),
        };
        let cli = crate::args::Cli::parse_from(["dcl", "--print"]);
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(dir.path(), "fixture", "fixture").unwrap();
        let session = Session::open(&cli, &paths, selection, Some(&id))
            .await
            .unwrap();
        let shard = session.selected_session().unwrap();

        shard.admit_prompt("start task", None, "typed").unwrap();
        let mut turn = turn_repo::TurnTimer::in_session(shard.clone()).unwrap();
        let a1 = turn.ensure_segment().unwrap();
        shard
            .write(|w| {
                w.tool(
                    &message_repo::ToolCallRow {
                        id: format!("{a1}:t1"),
                        message_id: a1.clone(),
                        name: "Read".into(),
                        input: Some(r#"{"file_path":"a.txt"}"#.into()),
                        output: Some("ok".into()),
                        is_error: false,
                        sort_order: 0,
                    },
                    None,
                )
            })
            .unwrap();
        shard.admit_prompt("follow-up steer", None, "typed").unwrap();
        let a2 = turn.new_segment().unwrap();
        turn.history()
            .save_segment(
                &a2,
                deepseek_code_core::db::session_store::SegmentUpdate {
                    text: Some("final answer"),
                    ..Default::default()
                },
            )
            .unwrap();
        turn.finish(turn_repo::TurnStatus::Completed).unwrap();

        let rendered =
            crate::terminal::change_view::plain(&conversation(&session, &id, false, None, false, None, None).unwrap());
        let start_idx = rendered.find("start task").unwrap();
        let tool_idx = rendered.find("#1 Read").unwrap();
        let steer_idx = rendered.find("follow-up steer").unwrap();
        let answer_idx = rendered.find("final answer").unwrap();
        let done_idx = rendered.find("✻ Worked for").unwrap();
        assert!(
            start_idx < tool_idx && tool_idx < steer_idx && steer_idx < answer_idx && answer_idx < done_idx,
            "{rendered}"
        );
    }
}

fn record_lines(
    recorded: &mut crate::terminal::scrollback::Scrollback,
    lines: &[crate::terminal::change_view::Line],
    width: usize,
) {
    for line in lines {
        let text = crate::terminal::change_view::render(
            line,
            usize::MAX,
            std::env::var_os("NO_COLOR").is_none(),
        );
        if line.is_compaction_rule() {
            recorded.push(text, None);
            continue;
        }
        for row in crate::terminal::markdown::wrap_styled(&text, "", "", width) {
            recorded.push(row, None);
        }
    }
}

fn separate_block(lines: &mut Vec<crate::terminal::change_view::Line>) {
    if lines.last().is_some_and(|line| {
        !crate::terminal::change_view::plain(std::slice::from_ref(line))
            .trim()
            .is_empty()
    }) {
        lines.push(crate::terminal::change_view::body(""));
    }
}

#[cfg(test)]
mod block_spacing_tests {
    #[test]
    fn separators_are_single_and_do_not_add_a_leading_blank() {
        let mut lines = Vec::new();
        super::separate_block(&mut lines);
        assert!(lines.is_empty());
        lines.push(crate::terminal::change_view::body("thought"));
        super::separate_block(&mut lines);
        super::separate_block(&mut lines);
        lines.push(crate::terminal::change_view::body("answer"));
        assert_eq!(lines.len(), 3);
        assert!(crate::terminal::change_view::plain(&lines[1..2])
            .trim()
            .is_empty());
    }
}

#[cfg(test)]
pub(crate) fn golden_resumed_rows(session: &Session) -> Vec<String> {
    let mut history = crate::terminal::scrollback::Scrollback::default();
    conversation(
        session,
        &session.id,
        false,
        Some(&mut history),
        false,
        None,
        None,
    )
    .unwrap();
    history.all()
}
