//! A read-only command center. Both the standalone command and the REPL use this view.
use crate::background_commands::HistoryAddress;
use crate::terminal::{input::editor::clipped, paste_input::RawReader};
use anyhow::Result;
use crossterm::{
    cursor,
    event::{Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use deepseek_code_core::{
    db::session_store::{settings, DirectoryFilter, Projects},
    services::{background_sessions, session_messages, ServiceContext},
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, IsTerminal, Write},
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    NeedsYou,
    Working,
    Ready,
    Inactive,
}
const FILTERS: [&str; 5] = ["All", "Needs you", "Working", "Ready", "Inactive"];
impl Status {
    fn label(self) -> &'static str {
        FILTERS[self as usize + 1]
    }
    fn marker(self) -> &'static str {
        match self {
            Self::NeedsYou | Self::Working => "●",
            Self::Ready => "○",
            Self::Inactive => "◌",
        }
    }
}

struct Task {
    address: HistoryAddress,
    title: String,
    project: String,
    group: String,
    kind: &'static str,
    status: Status,
    updated: String,
    model: String,
    prompt: String,
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn load(context: &ServiceContext, parent: Option<&str>) -> Result<Vec<Task>> {
    let db = &context.db;
    let root = &context.paths.data_dir;
    let projects: HashMap<_, _> = db
        .projects()?
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();
    let children: HashMap<_, _> = if let Some(parent) = parent {
        crate::terminal::subagents::entries(context, parent)?
            .into_iter()
            .map(|e| (e.address.incarnation, e.label))
            .collect()
    } else {
        db.agent_children(None)?
            .into_iter()
            .map(|(_, inc, owner)| (inc, owner.description))
            .collect()
    };
    let mut activity = HashMap::new();
    for job in background_sessions::list(root, parent)? {
        if !matches!(job.status.as_str(), "starting" | "running")
            || background_sessions::authorize_attachment(root, &job, &job.session_id).is_err()
        {
            continue;
        }
        let waiting =
            background_sessions::pending_question(root, &job.id, &job.parent_session_id)?.is_some();
        activity
            .entry(job.session_id)
            .and_modify(|w| *w |= waiting)
            .or_insert(waiting);
    }
    let mut tasks = Vec::new();
    for entry in db.global().list_sessions(DirectoryFilter {
        mode: Some("code"),
        archived: Some(false),
        ..Default::default()
    })? {
        let child = children.get(&entry.incarnation);
        if parent.is_some() && child.is_none() {
            continue;
        }
        let active = activity.get(&entry.conversation.id);
        let working =
            active.is_some() || session_messages::execution_active(root, &entry.incarnation)?;
        let status = if active == Some(&true)
            || (working
                && !db
                    .open_listed(&entry)?
                    .repository()
                    .pending_approvals()?
                    .is_empty())
        {
            Status::NeedsYou
        } else if working {
            Status::Working
        } else if session_messages::session_open(root, &entry.incarnation)? {
            Status::Ready
        } else {
            Status::Inactive
        };
        let row = entry.conversation;
        let project = row.project_id.as_ref().and_then(|id| projects.get(id));
        let path = project
            .and_then(|p| p.workspace_path.as_deref())
            .or(row.workspace_path.as_deref())
            .or_else(|| project.map(|p| p.name.as_str()))
            .unwrap_or("No project");
        let group = row
            .project_id
            .map(|id| format!("id:{id}"))
            .unwrap_or_else(|| format!("path:{path}"));
        let title = child
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .or(row.title.as_deref())
            .filter(|s| !s.trim().is_empty() && *s != "CLI session")
            .unwrap_or("Untitled task");
        tasks.push(Task {
            address: HistoryAddress {
                store: db.global().store_uuid().into(),
                session: row.id,
                incarnation: entry.incarnation,
            },
            title: clean(title),
            project: clean(path),
            group,
            kind: if child.is_some() { "sub" } else { "main" },
            status,
            updated: clean(&row.updated_at),
            model: clean(row.model.as_deref().unwrap_or("Not recorded")),
            prompt: clean(
                entry
                    .latest_prompt
                    .or(entry.first_prompt)
                    .as_deref()
                    .unwrap_or("No prompt available."),
            ),
        });
    }
    Ok(tasks)
}

fn counts(tasks: &[Task], filter: usize) -> String {
    FILTERS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let n = tasks
                .iter()
                .filter(|r| i == 0 || i == r.status as usize + 1)
                .count();
            if i == filter {
                format!("[{name} {n}]")
            } else {
                format!("{name} {n}")
            }
        })
        .collect::<Vec<_>>()
        .join("   ")
}
fn visible(tasks: &[Task], filter: usize, grouped: bool) -> Vec<&Task> {
    let mut rows: Vec<_> = tasks
        .iter()
        .filter(|r| filter == 0 || filter == r.status as usize + 1)
        .collect();
    if grouped {
        rows.sort_by(|a, b| (&a.project, &a.group).cmp(&(&b.project, &b.group)));
    }
    rows
}
fn pad(s: &str, n: usize) -> String {
    let s = clipped(s, n);
    let spaces = n.saturating_sub(s.width());
    format!("{s}{}", " ".repeat(spaces))
}
fn age(time: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(time) else {
        return clean(time);
    };
    let s = (chrono::Utc::now() - t.to_utc()).num_seconds().max(0);
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}
enum Row<'a> {
    Project {
        key: &'a str,
        name: &'a str,
        count: usize,
        folded: bool,
    },
    Task(&'a Task),
}

impl<'a> Row<'a> {
    fn task(&self) -> Option<&'a Task> {
        match self {
            Self::Task(t) => Some(t),
            _ => None,
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Project { key: a, .. }, Self::Project { key: b, .. }) => a == b,
            (Self::Task(a), Self::Task(b)) => a.address == b.address,
            _ => false,
        }
    }

    fn line(&self, selected: Option<bool>, width: usize, grouped: bool) -> String {
        let cursor = if selected == Some(true) { "›" } else { " " };
        match self {
            Self::Project {
                name,
                count,
                folded,
                ..
            } if selected.is_some() => {
                format!(
                    "{cursor} {} {name} ({count})",
                    if *folded { "▸" } else { "▾" }
                )
            }
            Self::Project { name, count, .. } => format!("{name} ({count})"),
            Self::Task(row) => {
                let indent = if grouped { "  " } else { "" };
                format!(
                    "{cursor} {indent}{} {} {:4}  {:8}  {}",
                    row.status.marker(),
                    pad(&row.title, width.saturating_sub(30 + indent.len()).max(1)),
                    row.kind,
                    row.status.label(),
                    age(&row.updated)
                )
            }
        }
    }
}

fn list_rows<'a>(
    tasks: &'a [Task],
    filter: usize,
    grouped: bool,
    folded: &HashSet<String>,
) -> Vec<Row<'a>> {
    let tasks = visible(tasks, filter, grouped);
    if !grouped {
        return tasks.into_iter().map(Row::Task).collect();
    }
    let mut rows = Vec::new();
    for group in tasks.chunk_by(|a, b| a.group == b.group) {
        let first = group[0];
        let closed = folded.contains(&first.group);
        rows.push(Row::Project {
            key: &first.group,
            name: &first.project,
            count: group.len(),
            folded: closed,
        });
        if !closed {
            rows.extend(group.iter().copied().map(Row::Task));
        }
    }
    rows
}

// Keep Enter on a task when opening an expanded list, as before.
fn initial_row(rows: &[Row<'_>]) -> usize {
    usize::from(matches!(
        rows.first(),
        Some(Row::Project { folded: false, .. })
    ))
}

pub(crate) fn text(context: &ServiceContext, parent: Option<&str>) -> Result<String> {
    let tasks = load(context, parent)?;
    let rows = list_rows(&tasks, 0, true, &HashSet::new());
    let mut lines = vec![
        "Agent command center  Group: Project".into(),
        counts(&tasks, 0),
        column_header(84),
    ];
    if rows.is_empty() {
        lines.push("No tasks.".into());
    }
    lines.extend(rows.iter().map(|row| row.line(None, 84, true)));
    Ok(lines.join("\n"))
}
fn column_header(width: usize) -> String {
    format!(
        "↑   {} Type  Status    Updated",
        pad("Tasks", width.saturating_sub(30).max(1))
    )
}
fn details(context: &ServiceContext, task: &Task) -> Vec<String> {
    let effort = context
        .db
        .resume_history(&task.address)
        .and_then(|s| s.repository().preference(settings::PREFERENCES))
        .ok()
        .flatten()
        .and_then(|p| p.effort)
        .map(|effort| format!("{effort:?}").to_ascii_lowercase())
        .unwrap_or_else(|| "Default".into());
    vec![
        task.title.clone(),
        format!("{} {}", task.status.marker(), task.status.label()),
        String::new(),
        format!("Model: {}", task.model),
        format!("Reasoning: {effort}"),
        String::new(),
        "Project".into(),
        task.project.clone(),
        String::new(),
        "Prompt".into(),
        task.prompt.clone(),
        String::new(),
        format!("Session: {}", task.address.session),
        format!("Updated: {}", task.updated),
    ]
}

pub(crate) struct View {
    context: ServiceContext,
    parent: Option<String>,
    tasks: Vec<Task>,
    grouped: bool,
    folded: HashSet<String>,
    filter: usize,
    selected: usize,
    pub(crate) resume: Option<String>,
    transcript: bool,
    scroll: usize,
    history: crate::terminal::scrollback::Scrollback,
    history_text: Option<Vec<String>>,
    first_history_row: isize,
    selection: crate::terminal::mouse_selection::Selection,
    rendered: Vec<String>,
    copy_feedback: Option<String>,
    refreshed: Instant,
    dirty: bool,
    size: (u16, u16),
    entered: bool,
    raw: bool,
}
impl View {
    pub(crate) fn new(context: ServiceContext, parent: Option<String>) -> Result<Self> {
        let tasks = load(&context, parent.as_deref())?;
        let selected = usize::from(!tasks.is_empty());
        Ok(Self {
            context,
            parent,
            tasks,
            grouped: true,
            folded: HashSet::new(),
            filter: 0,
            selected,
            resume: None,
            transcript: false,
            scroll: 0,
            history: Default::default(),
            history_text: None,
            first_history_row: 0,
            selection: Default::default(),
            rendered: Vec::new(),
            copy_feedback: None,
            refreshed: Instant::now(),
            dirty: true,
            size: (0, 0),
            entered: false,
            raw: false,
        })
    }
    pub(crate) fn enter(&mut self) -> io::Result<()> {
        if !terminal::is_raw_mode_enabled()? {
            terminal::enable_raw_mode()?;
            self.raw = true;
            crossterm::execute!(
                crate::terminal_output::stderr(),
                crossterm::event::EnableMouseCapture
            )?;
        }
        crossterm::execute!(
            crate::terminal_output::stderr(),
            terminal::EnterAlternateScreen,
            crossterm::style::ResetColor,
            terminal::Clear(terminal::ClearType::All),
            cursor::MoveTo(0, 0)
        )?;
        self.entered = true;
        Ok(())
    }
    pub(crate) fn event(&mut self, event: &Event) -> bool {
        if let Event::Mouse(mouse) = event {
            use crossterm::event::{MouseButton, MouseEventKind};
            match mouse.kind {
                MouseEventKind::ScrollUp if self.transcript => {
                    let _ = self.selection.clear();
                    self.copy_feedback = None;
                    self.scroll = self.scroll.saturating_add(3);
                    self.dirty = true;
                }
                MouseEventKind::ScrollDown if self.transcript => {
                    let _ = self.selection.clear();
                    self.copy_feedback = None;
                    self.scroll = self.scroll.saturating_sub(3);
                    self.dirty = true;
                }
                MouseEventKind::ScrollUp => {
                    let _ = self.selection.clear();
                    self.copy_feedback = None;
                    self.selected = self.selected.saturating_sub(3);
                    self.dirty = true;
                }
                MouseEventKind::ScrollDown => {
                    let _ = self.selection.clear();
                    self.copy_feedback = None;
                    self.selected = (self.selected + 3).min(
                        list_rows(&self.tasks, self.filter, self.grouped, &self.folded)
                            .len()
                            .saturating_sub(1),
                    );
                    self.dirty = true;
                }
                _ => {
                    if let Ok(click) = self
                        .selection
                        .screen_event(*mouse, self.rendered.clone())
                    {
                        if let Some((chars, copied)) = self.selection.take_copy_feedback() {
                            self.copy_feedback = Some(if copied {
                                format!("Copied {chars} chars")
                            } else {
                                format!("Selected {chars} chars (clipboard unavailable)")
                            });
                            if !self.selection.retained() {
                                self.dirty = true;
                            }
                        }
                        if let Some(click) = click {
                            if click.kind == MouseEventKind::Down(MouseButton::Left)
                                || click.kind == MouseEventKind::Up(MouseButton::Left)
                            {
                                self.copy_feedback = None;
                                if !self.transcript && self.grouped {
                                    let width = usize::from(self.size.0.saturating_sub(1));
                                    let left = if width >= 76 { width * 3 / 5 } else { width };
                                    if click.row >= 4
                                        && click.row + 1 < self.size.1
                                        && usize::from(click.column) < left
                                    {
                                        let body = usize::from(self.size.1.saturating_sub(5));
                                        let i = (self.selected + 1).saturating_sub(body)
                                            + usize::from(click.row - 4);
                                        let rows =
                                            list_rows(&self.tasks, self.filter, true, &self.folded);
                                        if let Some(Row::Project { key, .. }) = rows.get(i) {
                                            self.selected = i;
                                            if !self.folded.remove(*key) {
                                                self.folded.insert((*key).into());
                                            }
                                            self.dirty = true;
                                        }
                                    }
                                } else if self.transcript
                                    && click.row >= 4
                                    && click.row + 1 < self.size.1
                                {
                                    let index = self.first_history_row + click.row as isize - 4;
                                    if index >= 0 {
                                        self.history.click_presentation(
                                            index as usize,
                                            usize::from(self.size.0.saturating_sub(1)).max(1),
                                        );
                                        self.dirty = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            return false;
        }
        let Event::Key(key) = event else { return false };
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if self.selection.retained()
            && key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            if let Ok(true) = self.selection.copy_retained() {
                if let Some((chars, copied)) = self.selection.take_copy_feedback() {
                    self.copy_feedback = Some(if copied {
                        format!("Copied {chars} chars")
                    } else {
                        format!("Selected {chars} chars (clipboard unavailable)")
                    });
                }
                self.dirty = true;
                return false;
            }
        }
        let _ = self.selection.clear();
        self.copy_feedback = None;
        self.dirty = true;
        let rows = list_rows(&self.tasks, self.filter, self.grouped, &self.folded);
        let len = rows.len();
        let row = rows.get(self.selected);
        let page = usize::from(self.size.1.saturating_sub(5)).max(1);
        if self.transcript && crate::terminal::scrollback::compact_key(*key) {
            crate::terminal::scrollback::toggle_compact();
            return false;
        }
        if len > 0
            && key.modifiers.contains(KeyModifiers::ALT)
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
        {
            let step = if key.code == KeyCode::Left {
                len - 1
            } else {
                1
            };
            let mut i = self.selected;
            for _ in 0..len {
                i = (i + step) % len;
                if rows[i].task().is_some() {
                    self.selected = i;
                    self.transcript = true;
                    self.scroll = 0;
                    self.history_text = None;
                    break;
                }
            }
            return false;
        }
        match key.code {
            KeyCode::Esc if self.transcript => {
                self.transcript = false;
                self.scroll = 0;
            }
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Up | KeyCode::PageUp if self.transcript => {
                self.scroll =
                    self.scroll
                        .saturating_add(if key.code == KeyCode::Up { 1 } else { page })
            }
            KeyCode::Down | KeyCode::PageDown if self.transcript => {
                self.scroll =
                    self.scroll
                        .saturating_sub(if key.code == KeyCode::Down { 1 } else { page })
            }
            _ if self.transcript => {}
            KeyCode::Tab | KeyCode::BackTab => {
                self.filter = (self.filter
                    + if key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT)
                    {
                        4
                    } else {
                        1
                    })
                    % 5;
                self.selected = initial_row(&list_rows(
                    &self.tasks,
                    self.filter,
                    self.grouped,
                    &self.folded,
                ));
            }
            KeyCode::Char('g') => {
                self.grouped = !self.grouped;
                self.selected = initial_row(&list_rows(
                    &self.tasks,
                    self.filter,
                    self.grouped,
                    &self.folded,
                ));
            }
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(len.saturating_sub(1))
            }
            KeyCode::PageDown => self.selected = (self.selected + page).min(len.saturating_sub(1)),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(page),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = len.saturating_sub(1),
            KeyCode::Left if self.grouped && row.is_some() => {
                if let Some(i) = rows[..=self.selected]
                    .iter()
                    .rposition(|r| matches!(r, Row::Project { .. }))
                {
                    if let Row::Project { key, .. } = rows[i] {
                        self.selected = i;
                        self.folded.insert(key.into());
                    }
                }
            }
            KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ')
                if matches!(row, Some(Row::Project { .. })) =>
            {
                if let Some(Row::Project {
                    key: project,
                    folded,
                    ..
                }) = row
                {
                    if *folded {
                        self.folded.remove(*project);
                    } else if key.code == KeyCode::Right {
                        self.selected += 1;
                    } else {
                        self.folded.insert((*project).into());
                    }
                }
            }
            KeyCode::Enter => {
                self.resume = row.and_then(Row::task).map(|t| t.address.session.clone());
                return self.resume.is_some();
            }
            KeyCode::Char(' ') if row.and_then(Row::task).is_some() => {
                self.transcript = true;
                self.scroll = 0;
                self.history_text = None;
            }
            _ => {}
        }
        false
    }
    pub(crate) fn draw(&mut self) -> io::Result<()> {
        let size = crate::terminal::size();
        let refresh = self.refreshed.elapsed() >= Duration::from_secs(3);
        if refresh {
            let old_rows = list_rows(&self.tasks, self.filter, self.grouped, &self.folded);
            let tasks = load(&self.context, self.parent.as_deref()).map_err(io::Error::other)?;
            let rows = list_rows(&tasks, self.filter, self.grouped, &self.folded);
            let pos = old_rows
                .get(self.selected)
                .and_then(|old| rows.iter().position(|r| r.same(old)));
            if pos.is_none() {
                self.transcript = false;
                self.scroll = 0;
            }
            self.selected = pos.unwrap_or_else(|| self.selected.min(rows.len().saturating_sub(1)));
            self.tasks = tasks;
            self.refreshed = Instant::now();
            self.dirty = true;
        }
        let resized = size != self.size;
        if resized {
            self.selection.discard();
        }
        if self.selection.retained() && !resized {
            return Ok(());
        }
        if !self.dirty && !resized {
            return Ok(());
        }
        self.size = size;
        self.dirty = false;
        let width = usize::from(size.0.saturating_sub(1));
        let height = usize::from(size.1);
        let rows = list_rows(&self.tasks, self.filter, self.grouped, &self.folded);
        let row = rows.get(self.selected);
        let task = row.and_then(Row::task);
        let mut lines = vec![
            format!(
                "Agent command center  Group: {}  g",
                if self.grouped { "Project" } else { "None" }
            ),
            format!(
                "{}   tab/shift+tab filter",
                counts(&self.tasks, self.filter)
            ),
            "─".repeat(width),
        ];
        let body = height.saturating_sub(lines.len() + 2);
        let left = if width >= 76 { width * 3 / 5 } else { width };
        let mut more = false;
        if self.transcript {
            if let Some(task) = task {
                lines.push(format!("{} · {}", task.title, task.address.session));
                if refresh || resized || self.history_text.is_none() {
                    let history =
                        crate::background_commands::agent_transcript(&self.context, &task.address);
                    let text = history.all();
                    if resized || self.history_text.as_ref() != Some(&text) {
                        self.history = history;
                        self.history_text = Some(text);
                    }
                }
                let mut wrapped = details(&self.context, task)
                    .iter()
                    .flat_map(|s| crate::terminal::markdown::wrap_styled(s, "", "", width.max(1)))
                    .collect::<Vec<_>>();
                let details_len = wrapped.len();
                wrapped.extend(
                    self.history.presentation().iter().flat_map(|s| {
                        crate::terminal::markdown::wrap_styled(s, "", "", width.max(1))
                    }),
                );
                self.scroll = self.scroll.min(wrapped.len().saturating_sub(body));
                let start = wrapped.len().saturating_sub(body + self.scroll);
                self.first_history_row = start as isize - details_len as isize;
                lines.extend(wrapped.into_iter().skip(start).take(body));
            }
        } else {
            let split = left < width;
            let right = width.saturating_sub(left + 3).max(1);
            let header = column_header(left);
            lines.push(if split {
                format!("{} │ Task details", pad(&header, left))
            } else {
                header
            });
            let start = (self.selected + 1).saturating_sub(body);
            more = rows.len() > start + body;
            let detail: Vec<_> = if split {
                task.map(|r| details(&self.context, r))
                    .unwrap_or_default()
                    .iter()
                    .flat_map(|s| crate::terminal::markdown::wrap_styled(s, "", "", right))
                    .collect()
            } else {
                Vec::new()
            };
            for i in 0..body {
                let index = start + i;
                let line = match rows.get(index) {
                    Some(r) => r.line(Some(index == self.selected), left, self.grouped),
                    None if index == 0 => "No tasks.".into(),
                    _ => String::new(),
                };
                lines.push(if split {
                    format!(
                        "{} │ {}",
                        pad(&line, left),
                        detail.get(i).map(String::as_str).unwrap_or("")
                    )
                } else {
                    line
                });
            }
        }
        let hint = if self.transcript {
            "↑/↓ scroll · click expand · alt+m compact · alt+←/→ switch · Esc back"
        } else if matches!(row, Some(Row::Project { .. })) {
            "Enter toggle project · ← collapse · → expand · ↑/↓ select · Esc close"
        } else if self.grouped && more {
            "← collapse project · Enter resume · Space preview · ↓ Show more · Esc close"
        } else if self.grouped {
            "← collapse project · Enter resume · Space preview · ↑/↓ select · Esc close"
        } else if more {
            "Enter resume · Space preview · ↓ Show more · Esc close"
        } else {
            "Enter resume · Space preview · ↑/↓ select · Esc close"
        };
        let hint = match &self.copy_feedback {
            Some(feedback) => format!("{feedback} · {hint}"),
            None => hint.to_owned(),
        };
        let mut rendered = Vec::with_capacity(height);
        let mut out = crate::terminal_output::stderr_locked();
        out.write_all(b"\x1b[?2026h\x1b[?25l")?;
        for i in 0..height {
            let line = if i + 1 == height {
                hint.as_str()
            } else {
                lines.get(i).map(String::as_str).unwrap_or("")
            };
            let display = if self.transcript && i >= 4 && i + 1 < height {
                line.to_owned()
            } else {
                clipped(line, width)
            };
            crossterm::queue!(
                out,
                cursor::MoveTo(0, i as u16),
                crossterm::style::ResetColor,
                terminal::Clear(terminal::ClearType::CurrentLine)
            )?;
            write!(out, "{display}\x1b[0m")?;
            rendered.push(display);
        }
        out.write_all(b"\x1b[?25h\x1b[?2026l")?;
        out.flush()?;
        self.rendered = rendered;
        Ok(())
    }
}
impl Drop for View {
    fn drop(&mut self) {
        if self.entered {
            let _ = crossterm::execute!(
                crate::terminal_output::stderr(),
                terminal::LeaveAlternateScreen
            );
        }
        if self.raw {
            let _ = crossterm::execute!(
                crate::terminal_output::stderr(),
                crossterm::event::DisableMouseCapture
            );
            let _ = terminal::disable_raw_mode();
        }
    }
}

#[cfg(test)]
mod tests;

pub(crate) fn run(context: &ServiceContext, parent: Option<&str>) -> Result<Option<String>> {
    if !crate::terminal::picker::available() || !io::stdout().is_terminal() {
        command_println!("{}", text(context, parent)?);
        return Ok(None);
    }
    let mut view = View::new(context.clone(), parent.map(str::to_owned))?;
    view.enter()?;
    let mut input = RawReader::new()?;
    loop {
        view.draw()?;
        if input
            .next(Duration::from_millis(150))?
            .as_ref()
            .is_some_and(|e| view.event(e))
        {
            return Ok(view.resume.take());
        }
    }
}
