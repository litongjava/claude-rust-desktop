//! Shared interactive /tasks list and details for the idle and running prompts.
use super::{
    background_sessions, job_runtime, runtime, safe_output, session_tasks, shell_control,
    stop_task, task_rows, Session, Task,
};
use crate::terminal::{
    change_view,
    input::editor::{wrap_detail, DisplayLine, Screen, TextStyle},
    picker::{self, Entry, Picker, PickerState, PickerStep},
};
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use deepseek_code_core::runtime::RuntimePaths;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

pub(crate) enum Request {
    List,
    Detail(Task),
    Stop(Task),
    Transcript(background_sessions::Job),
}

pub(crate) enum Response {
    List(Vec<Task>),
    Detail(Task, Value),
    Transcript(Vec<change_view::Line>),
}

impl Request {
    pub(super) async fn execute(self, paths: &RuntimePaths, session: &Session) -> Result<Response> {
        match self {
            Self::List => Ok(Response::List(session_tasks(paths, session)?)),
            Self::Detail(task) => {
                let output = match &task {
                    Task::Shell(record) | Task::Monitor(record) => shell_control(
                        paths,
                        &session.id,
                        record["id"].as_str().unwrap_or_default(),
                        false,
                    )
                    .await
                    .unwrap_or_default(),
                    Task::Job(_) => Value::Null,
                };
                Ok(Response::Detail(task, output))
            }
            Self::Stop(task) => {
                stop_task(paths, session, &task).await?;
                Ok(Response::List(session_tasks(paths, session)?))
            }
            Self::Transcript(job) => {
                let owner = session.selected_session()?;
                let child = background_sessions::owned_execution(&paths.data_dir, &owner, &job)?;
                let _selected = child.hold_incarnation()?;
                let _participants =
                    background_sessions::hold_owned_attachment(&paths.data_dir, &job, &owner)?;
                Ok(Response::Transcript(crate::repl::transcript_of(
                    session,
                    child.id(),
                )?))
            }
        }
    }
}

// Dropping the receiver when the user closes the live panel also discards
// late replies, even if the panel has since been reopened.
pub(crate) struct Call(
    pub Request,
    pub tokio::sync::oneshot::Sender<Result<Response>>,
);

impl Call {
    pub(crate) async fn answer(self, session: &Session) {
        let _ = self.1.send(self.0.execute(&session.paths, session).await);
    }
}

#[derive(Default)]
pub(crate) struct Panel {
    tasks: Vec<Task>,
    active: usize,
    earlier_open: bool,
    picker: PickerState,
    detail: Option<(Task, Value)>,
    transcript: Option<String>,
    offset: usize,
}

pub(crate) enum Step {
    Stay,
    Close,
    Request(Request),
}

const LIST_HINT: &str = "↑/↓ to select · Esc to close";
const DETAIL_HINT: &str = "← to go back · Esc/Enter/Space to close";

impl Panel {
    pub(crate) fn opened(&self) -> bool {
        !self.tasks.is_empty()
    }

    pub(crate) fn apply(&mut self, response: Response) -> bool {
        self.back_to_list();
        match response {
            Response::List(tasks) => {
                let active = tasks.partition_point(Task::active);
                if active == 0 {
                    return false;
                }
                let selected = self
                    .selected_task()
                    .and_then(|old| tasks.iter().position(|task| task.id() == old.id()));
                self.active = active;
                self.tasks = tasks;
                self.picker.selected = match selected {
                    Some(i) if i < active => i,
                    Some(i) if self.earlier_open => i + 1,
                    _ => self.picker.selected.min(active.saturating_sub(1)),
                };
            }
            Response::Detail(task, output) => self.detail = Some((task, output)),
            Response::Transcript(lines) => self.transcript = Some(change_view::plain(&lines)),
        }
        true
    }

    pub(super) fn back_to_list(&mut self) {
        self.detail = None;
        self.transcript = None;
        self.offset = 0;
    }

    fn selected_task(&self) -> Option<&Task> {
        let i = self.picker.selected;
        if i < self.active {
            self.tasks.get(i)
        } else if self.earlier_open && i > self.active {
            self.tasks.get(i - 1)
        } else {
            None
        }
    }

    fn entries(&self, width: usize) -> (String, Vec<Entry>) {
        let visible = if self.earlier_open {
            &self.tasks[..]
        } else {
            &self.tasks[..self.active]
        };
        let (subtitle, mut entries) = task_rows(visible, width);
        entries.insert(
            self.active,
            Entry {
                title: format!(
                    "  Earlier in this session ({})",
                    self.tasks.len() - self.active
                ),
                detail: String::new(),
            },
        );
        (subtitle, entries)
    }

    pub(crate) fn render(&mut self, cols: usize, height: usize) -> (Vec<DisplayLine>, usize) {
        let width = cols.saturating_sub(1).max(1);
        let plain = |text: String| (text, TextStyle::Plain);
        let rule = plain("─".repeat(width));
        let detail = if let Some((task, output)) = &self.detail {
            Some(detail_rows(task, output, width.saturating_sub(2)))
        } else {
            self.transcript.as_ref().map(|text| {
                (
                    "Task transcript",
                    wrap_detail(text, width.saturating_sub(2)),
                    DETAIL_HINT.to_owned(),
                )
            })
        };
        if let Some((heading, body, hint)) = detail {
            let hints = picker::wrap_hint(&hint, width.saturating_sub(1));
            // Header, blank line above the fields and blank line before the controls.
            let room = height.saturating_sub(4 + hints.len()).max(1);
            self.offset = self.offset.min(body.len().saturating_sub(room));
            let mut lines = vec![rule, plain(format!("  {heading}")), plain(String::new())];
            lines.extend(
                body.iter()
                    .skip(self.offset)
                    .take(room)
                    .map(|line| plain(format!("  {line}"))),
            );
            lines.push(plain(String::new()));
            lines.extend(hints.into_iter().map(|row| plain(format!(" {row}"))));
            let cursor = lines.len() - 1;
            return (lines, cursor);
        }
        if !self.opened() {
            return (
                vec![
                    rule,
                    plain("  Background".into()),
                    plain("  Loading tasks…".into()),
                ],
                1,
            );
        }
        let (subtitle, entries) = self.entries(width.saturating_sub(1));
        let subtitle = format!("{subtitle}\n");
        let picker = list_picker(&subtitle, &entries);
        let (mut lines, cursor) = picker.render_lines(
            self.picker.selected,
            "",
            cols.saturating_sub(1),
            height.saturating_sub(2),
            true,
        );
        for (text, style) in &mut lines {
            if !text.trim().is_empty() {
                text.insert(0, ' ');
            }
            *style = TextStyle::Plain;
        }
        lines.insert(0, rule);
        let hint_rows = picker::wrap_hint(LIST_HINT, width.saturating_sub(1)).len();
        lines.insert(lines.len() - hint_rows, plain(String::new()));
        (lines, cursor + 1)
    }

    pub(crate) fn key(&mut self, key: KeyEvent, cols: usize, height: usize) -> Step {
        if key.kind == KeyEventKind::Release {
            return Step::Stay;
        }
        if key.code == KeyCode::Esc
            || key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Step::Close;
        }
        if self.detail.is_some() || self.transcript.is_some() {
            return match key.code {
                KeyCode::Enter | KeyCode::Char(' ') => Step::Close,
                KeyCode::Left => Step::Request(Request::List),
                KeyCode::Char('x') => match &self.detail {
                    Some((task, _)) if task.active() => Step::Request(Request::Stop(task.clone())),
                    _ => Step::Stay,
                },
                KeyCode::Char('t') => match &self.detail {
                    Some((Task::Job(job), _)) => Step::Request(Request::Transcript(job.clone())),
                    _ => Step::Stay,
                },
                code => {
                    match code {
                        KeyCode::Up | KeyCode::Char('k') => {
                            self.offset = self.offset.saturating_sub(1)
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            self.offset = self.offset.saturating_add(1)
                        }
                        KeyCode::PageUp => {
                            self.offset =
                                self.offset.saturating_sub(height.saturating_sub(6).max(1))
                        }
                        KeyCode::PageDown => {
                            self.offset =
                                self.offset.saturating_add(height.saturating_sub(6).max(1))
                        }
                        KeyCode::Home => self.offset = 0,
                        KeyCode::End => self.offset = usize::MAX,
                        _ => {}
                    }
                    Step::Stay
                }
            };
        }
        if key.code == KeyCode::Char('x') {
            return self
                .selected_task()
                .filter(|t| t.active())
                .map_or(Step::Stay, |t| Step::Request(Request::Stop(t.clone())));
        }
        let (subtitle, entries) = self.entries(cols.saturating_sub(2));
        match self
            .picker
            .handle_key(&list_picker(&subtitle, &entries), key)
        {
            PickerStep::Cancel => Step::Close,
            PickerStep::Chosen(_) => match self.selected_task() {
                Some(task) => Step::Request(Request::Detail(task.clone())),
                None => {
                    self.earlier_open = !self.earlier_open;
                    Step::Stay
                }
            },
            PickerStep::Continue => Step::Stay,
        }
    }

    pub(super) fn read(
        &mut self,
        screen: &mut Screen,
        reader: &mut crate::terminal::paste_input::Reader,
    ) -> std::io::Result<Option<Request>> {
        loop {
            let (cols, height) = crate::terminal::size();
            let (lines, cursor) = self.render(cols.into(), height.into());
            screen.draw(&lines, cursor, 1)?;
            loop {
                match reader.next(std::time::Duration::from_millis(100))? {
                    Some(Event::Key(key)) => match self.key(key, cols.into(), height.into()) {
                        Step::Close => return Ok(None),
                        Step::Request(request) => return Ok(Some(request)),
                        Step::Stay => break,
                    },
                    Some(Event::Resize(..)) => break,
                    _ => {}
                }
            }
        }
    }
}

fn list_picker<'a>(subtitle: &'a str, entries: &'a [Entry]) -> Picker<'a> {
    Picker {
        heading: "Background",
        subtitle: Some(subtitle),
        entries,
        search: false,
        hint: LIST_HINT,
        selected: 0,
    }
}

/// Width is the number of display cells available to a body row, including its label.
fn detail_rows(task: &Task, output: &Value, width: usize) -> (&'static str, Vec<String>, String) {
    let mut rows = vec![format!("Status:   {}", task.status())];
    let mut hint = DETAIL_HINT.to_owned();
    let heading = match task {
        Task::Shell(record) | Task::Monitor(record) => {
            if let Some(started) = record["metadata"]["started_ms"].as_u64() {
                let finished = record["metadata"]["finished_ms"].as_u64();
                if task.active() || finished.is_some() {
                    rows.push(format!("Runtime:  {}", runtime(started, finished)));
                }
            }
            let script = record["metadata"]["command"]
                .as_str()
                .or_else(|| record["subject"].as_str())
                .unwrap_or_default();
            let label = "Script:   ";
            let label = if width < label.width() + 2 {
                rows.extend(wrap_detail(label.trim_end(), width.max(2)));
                ""
            } else {
                label
            };
            let indent = " ".repeat(label.width());
            for (index, part) in wrap_detail(script, width.saturating_sub(label.width()).max(2))
                .into_iter()
                .enumerate()
            {
                rows.push(format!(
                    "{}{part}",
                    if index == 0 { label } else { &indent }
                ));
            }
            rows.push(String::new());
            rows.push("Output:".into());
            let mut output_lines = ["stdout", "stderr"]
                .into_iter()
                .filter_map(|stream| output[stream].as_str())
                .flat_map(str::lines)
                .rev()
                .take(12)
                .collect::<Vec<_>>();
            output_lines.reverse();
            if output_lines.is_empty() {
                rows.push("No output available".into());
            } else {
                for line in output_lines {
                    rows.extend(wrap_detail(line, width.max(2)));
                }
            }
            if matches!(task, Task::Monitor(_)) {
                "Monitor details"
            } else {
                "Shell details"
            }
        }
        Task::Job(job) => {
            rows.push(format!("Runtime:  {}", job_runtime(job)));
            rows.extend(wrap_detail(
                &format!("Task:     {}", safe_output(&job.title)),
                width.max(2),
            ));
            rows.push(format!("Session:  {}", job.session_id));
            hint = "← to go back · t to view transcript · Esc/Enter/Space to close".into();
            "Task details"
        }
    };
    if task.active() {
        hint.push_str(" · x to stop");
    }
    (heading, rows, hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shell(script: &str, status: &str) -> Task {
        Task::Shell(json!({"status":status, "metadata":{"command":script}}))
    }

    #[test]
    fn background_panel_rows_keep_titles_single_line_and_status_visible() {
        let mut panel = Panel::default();
        panel.apply(Response::List(vec![
            shell("检查日志\nabcdefghijklmnopqrstuvwxyz", "running"),
            Task::Monitor(json!({"status":"running","subject":"watch log"})),
            shell("done", "completed"),
        ]));
        let (lines, selected) = panel.render(36, 20);
        let rows: Vec<_> = lines
            .iter()
            .map(|(text, style)| {
                assert_eq!(style, &TextStyle::Plain);
                assert!(text.width() < 36);
                text.as_str()
            })
            .collect();
        assert_eq!(rows[2], "  2 active shells");
        assert_eq!(rows[selected], "  ❯ ● 检查日志 abcdefghi…   running");
        assert_eq!(rows[selected + 1], "    ● watch log             running");
        assert_eq!(rows[selected + 2], "      Earlier in this session (1)");
        assert_eq!(rows.last().copied(), Some("  ↑/↓ to select · Esc to close"));
        panel.picker.selected = 2;
        panel.key(KeyCode::Enter.into(), 36, 20);
        let (lines, _) = panel.render(36, 20);
        assert!(lines
            .iter()
            .any(|(line, _)| line.contains("done") && line.ends_with("completed")));
        panel.picker.selected = 3;
        assert!(matches!(
            panel.key(KeyCode::Char('x').into(), 36, 20),
            Step::Stay
        ));
    }

    #[test]
    fn background_panel_script_wraps_at_60_and_100_terminal_columns() {
        let script = r#"low=0; while true; do printf '监控:%s\n' "$low"; check=abcdefghijklmnopqrstuABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789; low=$((low+1)); done"#;
        let mut panel = Panel::default();
        for task in [
            shell(script, "running"),
            Task::Monitor(json!({"status":"running","metadata":{"command":script}})),
        ] {
            panel.apply(Response::Detail(task, Value::Null));
            for (cols, expected) in [
                (
                    60,
                    vec![
                        r#"  Script:   low=0; while true; do printf '监控:%s\n' "$low""#,
                        "            ; check=abcdefghijklmnopqrstuABCDEFGHIJKLMNOPQR",
                        "            STUVWXYZ0123456789; low=$((low+1)); done",
                    ],
                ),
                (
                    100,
                    vec![
                        r#"  Script:   low=0; while true; do printf '监控:%s\n' "$low"; check=abcdefghijklmnopqrstuABCDEFGHIJK"#,
                        "            LMNOPQRSTUVWXYZ0123456789; low=$((low+1)); done",
                    ],
                ),
            ] {
                let (lines, _) = panel.render(cols, 40);
                let rows: Vec<_> = lines
                    .iter()
                    .map(|(text, style)| {
                        assert_eq!(style, &TextStyle::Plain);
                        assert!(text.width() < cols, "{text:?}");
                        text.as_str()
                    })
                    .skip_while(|line| !line.starts_with("  Script:"))
                    .take_while(|line| !line.trim().is_empty())
                    .collect();
                assert_eq!(rows, expected);
            }
        }
    }

    #[test]
    fn background_panel_closes_after_the_last_task_stops() {
        let mut panel = Panel::default();
        assert!(!panel.apply(Response::List(vec![shell("previous", "completed")])));
        assert!(panel.apply(Response::List(vec![shell("sleep 90", "running")])));
        assert!(!panel.apply(Response::List(vec![shell("sleep 90", "cancelled")])));
    }

    #[test]
    fn background_panel_multiline_script_preserves_indentation_and_blank_lines() {
        let mut panel = Panel::default();
        panel.apply(Response::Detail(
            shell("if true; then\n  echo 👩‍💻\n\nfi", "running"),
            Value::Null,
        ));
        let (lines, _) = panel.render(60, 40);
        let start = lines
            .iter()
            .position(|row| row.0.starts_with("  Script:"))
            .unwrap();
        assert_eq!(
            lines[start..start + 4]
                .iter()
                .map(|row| row.0.as_str())
                .collect::<Vec<_>>(),
            [
                "  Script:   if true; then",
                "              echo 👩‍💻",
                "            ",
                "            fi"
            ]
        );
    }
}
