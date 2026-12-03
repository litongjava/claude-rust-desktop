//! Shared interactive /tasks list and details for the idle and running prompts.
use super::{
    background_sessions, job_runtime, runtime, safe_output, session_tasks, task_rows,
    Session, Task,
};
use crate::terminal::{
    change_view,
    input::editor::{wrap_detail, DisplayLine, Screen, TextStyle},
    picker::{self, Entry, Picker, PickerState, PickerStep},
};
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use deepseek_code_core::{db::session_store::SessionDb, runtime::RuntimePaths, tools::background_shell};
use tokio::sync::oneshot;
use serde_json::Value;
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use deepseek_code_core::db::session_store::panel_access;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Clone)]
pub(crate) enum View {
    List,
    Detail(String),
}

impl View {
    fn read(self, paths: &RuntimePaths, owner: &SessionDb) -> Result<Response> {
        let _parent = owner.hold_incarnation()?;
        let tasks = session_tasks(paths, owner)?;
        match self {
            Self::List => Ok(Response::List(tasks)),
            Self::Detail(id) => read_detail(paths, owner.id(), tasks, &id),
        }
    }

}

#[derive(Clone)]
pub(crate) enum Request {
    View(View),
    Stop { id: String, from_detail: bool },
    Transcript(background_sessions::Job),
}

pub(crate) enum Response {
    List(Vec<Task>),
    Stopped(Vec<Task>),
    Detail(Task, Value),
    Transcript(Vec<change_view::Line>),
}

impl Request {
    #[cfg(test)]
    pub(super) async fn execute(self, session: &Session) -> Result<Response> {
        let mut reply = Client::new(session, None).submit(self)?;
        (&mut reply.result).await?
    }

    fn run(
        self,
        paths: &RuntimePaths,
        owner: &SessionDb,
        workspace: std::path::PathBuf,
        model: String,
        authorize: impl Fn() -> bool,
        claimed: &std::cell::Cell<bool>,
    ) -> Result<Response> {
        match self {
            Self::View(view) => view.read(paths, owner),
            Self::Stop { id, from_detail } => {
                // The last paint may predate a natural exit. Check the same
                // session and ID again before issuing any cancellation.
                let _parent = owner.hold_incarnation()?;
                let tasks = session_tasks(paths, owner)?;
                anyhow::ensure!(authorize(), "Task panel closed");
                if let Some(task) = tasks.iter().find(|t| t.id() == id && t.stoppable()) {
                    let claim = || {
                        let accepted = authorize();
                        claimed.set(accepted);
                        accepted
                    };
                    match task {
                        Task::Job(job) => crate::worker_frontend::cancel_panel_job(
                            paths.data_dir.clone(),
                            owner.clone(),
                            job.clone(),
                            &claim,
                        )?,
                        Task::Super(_) => unreachable!("router tasks are read only"),
                        Task::Shell(_) | Task::Monitor(_) => {
                            background_shell::stop_managed_if(
                                &paths.data_dir,
                                owner.id(),
                                &id,
                                &claim,
                            )?;
                        }
                    }
                    drop(_parent);
                    // Allow the owner to publish terminal status before repainting.
                    let deadline = Instant::now() + Duration::from_secs(2);
                    let mut latest = tasks;
                    panel_access::begin_refresh();
                    loop {
                        if Instant::now() >= deadline {
                            return Ok(Response::Stopped(latest));
                        }
                        anyhow::ensure!(authorize(), "Task panel closed");
                        let tasks = match session_tasks(paths, owner) {
                            Err(error)
                                if panel_access::busy(&error) && Instant::now() < deadline =>
                            {
                                std::thread::sleep(Duration::from_millis(25));
                                continue;
                            }
                            result => result?,
                        };
                        if Instant::now() >= deadline
                            || !tasks.iter().any(|t| t.id() == id && t.stoppable())
                        {
                            return Ok(Response::Stopped(tasks));
                        }
                        latest = tasks;
                        panel_access::begin_refresh();
                        std::thread::sleep(Duration::from_millis(25));
                    }
                } else if from_detail {
                    read_detail(paths, owner.id(), tasks, &id)
                } else {
                    Ok(Response::List(tasks))
                }
            }
            Self::Transcript(job) => {
                let child = background_sessions::owned_execution(&paths.data_dir, owner, &job)?;
                let _selected = child.hold_incarnation()?;
                let _participants =
                    background_sessions::hold_owned_attachment(&paths.data_dir, &job, owner)?;
                anyhow::ensure!(authorize(), "Task panel closed");
                let mut lines = crate::repl::TranscriptSource::from_owner(
                    child.clone(),
                    paths.data_dir.clone(),
                    workspace,
                    model,
                )
                .details()?;
                if let Some(task) = crate::super_agent_tick::tasks(paths, owner)?
                    .into_iter()
                    .find(|t| t.tester.session_id.as_deref() == Some(&job.session_id))
                {
                    lines.push(super::task_detail_line("Current task status"));
                    lines.extend(
                        crate::super_agent_tick::lines(&task)
                            .lines()
                            .map(super::task_detail_line),
                    );
                }
                Ok(Response::Transcript(lines))
            }
        }
    }
}

fn read_detail(
    paths: &RuntimePaths,
    session: &str,
    tasks: Vec<Task>,
    id: &str,
) -> Result<Response> {
    let Some(task) = tasks.iter().find(|task| task.id() == id) else {
        return Ok(Response::List(tasks));
    };
    match task {
        Task::Shell(_) | Task::Monitor(_) => {
            let mut record = background_shell::display_snapshot(
                &paths.data_dir,
                session,
                id,
                background_shell::LogWindow::Preview,
            )?;
            let output = serde_json::json!({"stdout": record["stdout"].take(), "stderr": record["stderr"].take()});
            let task = if matches!(task, Task::Monitor(_)) {
                Task::Monitor(record)
            } else {
                Task::Shell(record)
            };
            Ok(Response::Detail(task, output))
        }
        Task::Job(job) => {
            let status = tasks.iter().find_map(|t| match t {
                Task::Super(t) if t.tester.session_id.as_deref() == Some(&job.session_id) => {
                    Some(crate::super_agent_tick::lines(t))
                }
                _ => None,
            });
            Ok(Response::Detail(task.clone(), serde_json::json!(status)))
        }
        Task::Super(_) => Ok(Response::Detail(task.clone(), Value::Null)),
    }
}

type Work = Box<dyn FnOnce() + Send>;
#[derive(Default)]
struct Queue {
    running: bool,
    waiting: Option<(Arc<AtomicBool>, Work)>,
}
static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    running: false,
    waiting: None,
});

struct Reply {
    #[cfg(test)]
    retried: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    result: oneshot::Receiver<Result<Response>>,
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        let mut queue = QUEUE.lock().unwrap();
        if queue
            .waiting
            .as_ref()
            .is_some_and(|(id, _)| Arc::ptr_eq(id, &self.closed))
        {
            let revoked = queue.waiting.take();
            drop(queue);
            drop(revoked);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Client {
    paths: RuntimePaths,
    binding: deepseek_code_core::native_engine::session_binding::ActiveBinding,
    id: String,
    workspace: std::path::PathBuf,
    shutdown: Option<crate::worker_frontend::Shutdown>,
}

impl Client {
    pub(crate) fn new(
        session: &Session,
        shutdown: Option<crate::worker_frontend::Shutdown>,
    ) -> Self {
        Self {
            paths: session.paths.clone(),
            binding: session.binding.clone(),
            id: session.id.clone(),
            workspace: session.workspace.clone(),
            shutdown,
        }
    }

    fn submit(&self, request: Request) -> Result<Reply> {
        let (send, result) = oneshot::channel();
        let closed = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let retried = Arc::new(AtomicBool::new(false));
        let reply = Reply {
            #[cfg(test)]
            retried: retried.clone(),
            closed: closed.clone(),
            result,
        };
        let client = self.clone();
        let until = Instant::now() + Duration::from_secs(2);
        let mut work: Work = Box::new(move || {
            let budget = std::rc::Rc::new(panel_access::Budget::new(until));
            let stop = client.shutdown.clone();
            let authorized: std::rc::Rc<dyn Fn() -> bool> = std::rc::Rc::new(move || {
                let open = || !closed.load(Ordering::Acquire);
                stop.as_ref()
                    .map_or_else(open, |stop| stop.enqueue(open).unwrap_or(false))
            });
            let authorize = || budget.open() && authorized();
            let claimed = std::cell::Cell::new(false);
            let result = loop {
                let attempt = panel_access::attempt(budget.clone(), authorized.clone(), || {
                    anyhow::ensure!(authorize(), "Task panel closed");
                    request.clone().run(
                        &client.paths,
                        &client.binding.selected_session(&client.id)?,
                        client.workspace.clone(),
                        client.binding.snapshot().model.clone(),
                        authorize,
                        &claimed,
                    )
                });
                match attempt {
                    Err(e) if panel_access::busy(&e) && authorize() && !claimed.get() => {
                        #[cfg(test)]
                        retried.store(true, Ordering::Release);
                        #[cfg(test)]
                        if let Some(path) = std::env::var_os("DCL_TEST_PANEL_RETRY") {
                            let kind = match &request {
                                Request::Stop { .. } => "stop",
                                Request::Transcript(_) => "transcript",
                                _ => "view",
                            };
                            let _ = std::fs::write(path, format!("{kind} {e:#}"));
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    result => break result,
                }
            };
            let _ = send.send(result);
        });
        let mut queue = QUEUE.lock().unwrap();
        anyhow::ensure!(queue.waiting.is_none(), "Task panel busy; try again");
        if queue.running {
            queue.waiting = Some((reply.closed.clone(), work));
        } else {
            std::thread::Builder::new().name("tasks-panel".into()).spawn(move || loop {
                work();
                let mut queue = QUEUE.lock().unwrap();
                match queue.waiting.take() {
                    Some((_, next)) => work = next,
                    None => { queue.running = false; return; }
                }
            })?;
            queue.running = true;
        }
        Ok(reply)
    }
}

#[derive(Default)]
pub(crate) struct Panel {
    pending: Option<Reply>,
    refreshing: bool,
    notice: Option<String>,
    tasks: Vec<Task>,
    active: usize,
    earlier_open: bool,
    picker: PickerState,
    detail: Option<(Task, Value)>,
    transcript: Option<String>,
    offset: usize,
    body_height: usize,
    next_refresh: Option<Instant>,
}

pub(crate) enum Step {
    Stay,
    Close,
    Request(Request),
}

const LIST_HINT: &str = "↑/↓ to select · Enter to view · x to stop · Esc to close";
const DETAIL_HINT: &str = "← to go back · Esc/Enter/Space to close";

impl Panel {
    pub(crate) fn request(&mut self, client: &Client, request: Request, refresh: bool) {
        if self.pending.is_some() && !self.refreshing {
            if matches!(request, Request::Stop { .. }) {
                self.notice = Some("Task panel busy; try again".into());
            }
            return;
        }
        self.pending = None;
        self.refreshing = refresh;
        match client.submit(request) {
            Ok(reply) => {
                self.pending = Some(reply);
                self.notice = None;
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    pub(crate) fn poll(&mut self, client: &Client) -> Option<Result<Response>> {
        if let Some(reply) = self.pending.as_mut() {
            let value = match reply.result.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return None,
                Err(error) => Err(error.into()),
                Ok(value) => value,
            };
            self.pending = None;
            if value.is_ok() || !self.refreshing {
                return Some(value);
            }
        }
        if let Some(view) = self.refresh_due() {
            self.request(client, Request::View(view), true);
        }
        None
    }

    pub(crate) fn opened(&self) -> bool {
        !self.tasks.is_empty()
    }

    pub(crate) fn apply(&mut self, response: Response) -> bool {
        self.next_refresh = Some(Instant::now() + Duration::from_millis(500));
        match response {
            Response::Stopped(tasks) if !tasks.iter().any(Task::active) => return false,
            Response::List(tasks) | Response::Stopped(tasks) => {
                let active = tasks.partition_point(Task::active);
                let was_open = self.opened();
                if tasks.is_empty()
                    || (!was_open
                        && active == 0
                        && !tasks.iter().any(|t| matches!(t, Task::Super(_))))
                {
                    return false;
                }
                let selected = self
                    .detail
                    .as_ref()
                    .map(|(task, _)| task)
                    .or_else(|| self.selected_task())
                    .and_then(|old| tasks.iter().position(|task| task.id() == old.id()));
                self.back_to_list();
                if !was_open && active == 0 {
                    self.earlier_open = true;
                }
                self.active = active;
                self.tasks = tasks;
                self.picker.selected = match selected {
                    Some(i) if i < active => i,
                    Some(i) => {
                        self.earlier_open = true;
                        i + 1
                    }
                    None if !was_open => 0,
                    None => active,
                };
            }
            Response::Detail(task, output) => {
                if self
                    .detail
                    .as_ref()
                    .is_none_or(|(old, _)| old.id() != task.id())
                {
                    self.offset = 0;
                }
                self.detail = Some((task, output));
            }
            Response::Transcript(lines) => {
                self.back_to_list();
                self.transcript = Some(change_view::plain(&lines));
            }
        }
        true
    }

    pub(crate) fn refresh_due(&mut self) -> Option<View> {
        let now = Instant::now();
        if self.transcript.is_some()
            || !self.opened()
            || self.next_refresh.is_some_and(|due| now < due)
        {
            return None;
        }
        self.next_refresh = Some(now + Duration::from_millis(500));
        Some(match &self.detail {
            Some((task, _)) => View::Detail(task.id().to_owned()),
            None => View::List,
        })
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
        let (mut lines, cursor) =
            self.render_body(cols, height.saturating_sub(usize::from(self.notice.is_some())));
        if let Some(notice) = &self.notice {
            lines.push((format!(" {notice}"), TextStyle::Plain));
        }
        (lines, cursor)
    }

    fn render_body(&mut self, cols: usize, height: usize) -> (Vec<DisplayLine>, usize) {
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
            let mut lines: Vec<_> = picker::wrap_words(heading, width.saturating_sub(2))
                .into_iter()
                .map(|line| plain(format!("  {line}")))
                .collect();
            let room = height.saturating_sub(lines.len() + 2 + hints.len()).max(1);
            self.body_height = room;
            self.offset = self.offset.min(body.len().saturating_sub(room));
            lines.push(plain(String::new()));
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
        let mut lines = vec![rule, plain("  Background".into())];
        lines.extend(
            picker::wrap_words(&subtitle, width.saturating_sub(2))
                .into_iter()
                .map(|row| plain(format!("  {row}"))),
        );
        lines.push(plain(String::new()));
        let hints = picker::wrap_actions(LIST_HINT, width.saturating_sub(2));
        let room = height.saturating_sub(lines.len() + 1 + hints.len()).max(1);
        let mut rows = Vec::new();
        let mut cursor = 0;
        let mut selected_end = 0;
        for (i, entry) in entries.iter().enumerate() {
            let selected = i == self.picker.selected;
            let marker = if selected { "  ❯ " } else { "    " };
            if i == self.active && i > 0 {
                rows.push(plain(String::new()));
            }
            if selected {
                cursor = rows.len();
            }
            if i == self.active {
                for (part, text) in
                    picker::wrap_words(entry.title.trim_start(), width.saturating_sub(6))
                        .into_iter()
                        .enumerate()
                {
                    rows.push(plain(format!(
                        "{}  {text}",
                        if part == 0 { marker } else { "    " }
                    )));
                }
            } else {
                rows.push(plain(crate::terminal::input::editor::clipped(
                    &format!("{marker}{}", entry.title),
                    width,
                )));
            }
            if selected {
                selected_end = rows.len();
            }
        }
        let start = selected_end.saturating_sub(room).min(cursor);
        let cursor = lines.len() + cursor - start;
        lines.extend(rows.into_iter().skip(start).take(room));
        lines.push(plain(String::new()));
        lines.extend(hints.into_iter().map(|row| plain(format!("  {row}"))));
        (lines, cursor)
    }

    pub(crate) fn key(&mut self, key: KeyEvent, cols: usize) -> Step {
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
                KeyCode::Left => Step::Request(Request::View(View::List)),
                KeyCode::Char('x') => match &self.detail {
                    Some((task, _)) if task.stoppable() => Step::Request(Request::Stop {
                        id: task.id().to_owned(),
                        from_detail: true,
                    }),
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
                            self.offset = self.offset.saturating_sub(self.body_height.max(1))
                        }
                        KeyCode::PageDown => {
                            self.offset = self.offset.saturating_add(self.body_height.max(1))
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
                .filter(|t| t.stoppable())
                .map_or(Step::Stay, |t| {
                    Step::Request(Request::Stop {
                        id: t.id().to_owned(),
                        from_detail: false,
                    })
                });
        }
        let (subtitle, entries) = self.entries(cols.saturating_sub(2));
        match self
            .picker
            .handle_key(&list_picker(&subtitle, &entries), key)
        {
            PickerStep::Cancel => Step::Close,
            PickerStep::Chosen(_) => match self.selected_task() {
                Some(task) => Step::Request(Request::View(View::Detail(task.id().to_owned()))),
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
        client: &Client,
    ) -> Result<bool> {
        self.request(client, Request::View(View::List), false);
        loop {
            let (cols, height) = crate::terminal::size();
            let (lines, cursor) = self.render(cols.into(), height.into());
            screen.draw(&lines, cursor, 1)?;
            loop {
                match reader.next(std::time::Duration::from_millis(100))? {
                    Some(Event::Key(key)) => match self.key(key, cols.into()) {
                        Step::Close => return Ok(true),
                        Step::Request(request) => {
                            self.request(client, request, false);
                            break;
                        }
                        Step::Stay => {
                            if self.refreshing {
                                self.pending = None;
                            }
                            break;
                        }
                    },
                    Some(Event::Resize(..)) => break,
                    _ => {}
                }
                if let Some(response) = self.poll(client) {
                    match response? {
                        Response::Transcript(lines) => {
                            screen.suspend()?;
                            crate::terminal::transcript_pager::view(&lines)?;
                            self.back_to_list();
                        }
                        response => {
                            let opened = self.opened();
                            if !self.apply(response) {
                                return Ok(opened);
                            }
                        }
                    }
                    break;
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
                let timestamp = |field: &str| {
                    chrono::DateTime::parse_from_rfc3339(record[field].as_str()?)
                        .ok()?
                        .timestamp_millis()
                        .try_into()
                        .ok()
                };
                let finished = matches!(task.status(), "completed" | "failed" | "cancelled")
                    .then(|| {
                        timestamp("finishedAt")
                            .or_else(|| record["metadata"]["finished_ms"].as_u64())
                            .or_else(|| timestamp("updatedAt"))
                    })
                    .flatten();
                if task.active() || finished.is_some() {
                    rows.push(format!("Runtime:  {}", runtime(started, finished)));
                }
            }
            let script = record["metadata"]["command"]
                .as_str()
                .or_else(|| record["subject"].as_str())
                .unwrap_or_default();
            let glyph_width = script
                .chars()
                .filter_map(UnicodeWidthChar::width)
                .max()
                .unwrap_or(1)
                .max(1);
            let field = "Script:   ";
            let field_width = width.saturating_sub(glyph_width).min(field.len());
            let label = if field_width < "Script: ".len() {
                rows.extend(wrap_detail("Script:", width));
                ""
            } else {
                &field[..field_width]
            };
            let indent = " ".repeat(label.width());
            for (index, part) in wrap_detail(script, width.saturating_sub(label.width()).max(1))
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
        Task::Super(task) => {
            rows = crate::super_agent_tick::lines(task)
                .lines()
                .flat_map(|line| wrap_detail(line, width.max(2)))
                .collect();
            "Super Agent task"
        }
        Task::Job(job) => {
            rows.push(format!("Runtime:  {}", job_runtime(job)));
            rows.extend(wrap_detail(
                &format!("Task:     {}", safe_output(&job.title)),
                width.max(2),
            ));
            rows.push(format!("Session:  {}", job.session_id));
            if let Some(status) = output.as_str() {
                rows.extend(status.lines().flat_map(|l| wrap_detail(l, width.max(2))));
            }
            hint = "← to go back · t to view transcript · Esc/Enter/Space to close".into();
            "Task details"
        }
    };
    if task.stoppable() {
        hint.push_str(" · x to stop");
    }
    if rows.iter().any(|row| row.width() > width) {
        rows = rows
            .into_iter()
            .flat_map(|row| {
                if row.width() <= width {
                    vec![row]
                } else {
                    picker::wrap_words(&row, width)
                }
            })
            .collect();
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

    #[tokio::test]
    async fn closed_panels_release_guards() -> Result<()> {
        use clap::Parser;
        use deepseek_code_core::runtime::{provider_from_config, SessionStore};
        let temp = tempfile::tempdir()?;
        let paths = RuntimePaths::new(temp.path().join("data"))?;
        let stores = paths.open_database()?;
        let sessions = SessionStore::new(stores.clone());
        let parent = sessions.create(temp.path(), "fixture", "fixture")?;
        let child = sessions.create(temp.path(), "fixture", "fixture")?;
        let mut provider = provider_from_config(&crate::config::provider_template("fixture"));
        provider.id = "fixture".into();
        let session = Session::open(
            &crate::args::Cli::try_parse_from(["dcl"])?,
            &paths,
            crate::config::Selection {
                providers: vec![provider],
                model: "fixture".into(),
                provider_id: "fixture".into(),
            },
            Some(&parent),
        )
        .await?;
        let client = Client::new(&session, None);
        let id = uuid::Uuid::new_v4().to_string();
        let job = background_sessions::Job {
            id: id.clone(),
            foreground: false,
            parent_session_id: parent.clone(),
            session_id: child.clone(),
            title: "panel child".into(),
            status: "running".into(),
            supervisor_pid: None,
            child_pid: None,
            started_ms: 1,
            heartbeat_ms: 2,
            finished_ms: None,
            exit_code: None,
            error: None,
            launched: true,
        };
        let dir = paths.data_dir.join("tasks/background").join(&id);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("state.json"), serde_json::to_vec(&job)?)?;
        std::fs::write(
            dir.join("session-owners.json"),
            serde_json::to_vec(&json!({
                "parent":stores.open_session(&parent)?.incarnation(), "execution":stores.open_session(&child)?.incarnation()
            }))?,
        )?;
        let locks = paths.layout().lock_path("session");
        let child_lock = std::fs::File::open(locks.join(child))?;
        child_lock.try_lock()?;
        for _ in 0..4 {
            let running = client.submit(Request::Transcript(job.clone()))?;
            tokio::time::timeout(Duration::from_secs(1), async {
                while !running.retried.load(Ordering::Acquire) {
                    tokio::task::yield_now().await;
                }
            })
            .await?;
            let queued = client.submit(Request::Stop {
                id: id.clone(),
                from_detail: true,
            })?;
            let mut excess = Panel::default();
            excess.request(
                &client,
                Request::Stop {
                    id: id.clone(),
                    from_detail: false,
                },
                false,
            );
            assert!(excess
                .render(100, 40)
                .0
                .iter()
                .any(|(s, _)| s.contains("busy")));
            drop(queued);
            assert!(QUEUE.lock().unwrap().waiting.is_none());
            drop(running);
            tokio::time::timeout(Duration::from_secs(1), async {
                while QUEUE.lock().unwrap().running {
                    tokio::task::yield_now().await;
                }
            })
            .await?;
            std::fs::File::open(locks.join(&parent))?.try_lock()?;
            assert!(!dir.join("cancel").exists());
        }
        Ok(())
    }

    #[test]
    fn background_panel_opens_on_first_task_and_x_targets_it() {
        for ids in [&["first"][..], &["first", "second", "third"]] {
            let tasks = ids
                .iter()
                .map(|id| Task::Shell(json!({"id":id,"status":"running"})))
                .collect();
            let mut panel = Panel::default();
            assert!(panel.apply(Response::List(tasks)));
            assert_eq!(panel.picker.selected, 0);
            assert!(matches!(
                panel.key(KeyCode::Char('x').into(), 60),
                Step::Request(Request::Stop { id, from_detail: false }) if id == "first"
            ));
        }
    }

    #[test]
    fn background_panel_refresh_keeps_history_heading_selected() {
        let mut panel = Panel::default();
        panel.apply(Response::List(vec![shell("a", "running")]));
        panel.key(KeyCode::Down.into(), 60);
        assert_eq!(panel.picker.selected, 1);
        panel.apply(Response::List(vec![
            shell("b", "running"),
            shell("a", "running"),
        ]));
        assert_eq!(panel.picker.selected, 2);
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
        assert_eq!(rows[selected + 2], "");
        assert_eq!(rows[selected + 3], "      Earlier in this session (1)");
        assert_eq!(
            rows[selected + 4..],
            [
                "",
                "  ↑/↓ to select · Enter to view",
                "  x to stop · Esc to close"
            ]
        );
        panel.picker.selected = 2;
        assert!(matches!(
            panel.key(KeyCode::Char('x').into(), 36),
            Step::Stay
        ));
        panel.key(KeyCode::Enter.into(), 36);
        let (lines, _) = panel.render(36, 20);
        assert!(lines
            .iter()
            .any(|(line, _)| line.contains("done") && line.ends_with("completed")));
        panel.picker.selected = 3;
        assert!(matches!(
            panel.key(KeyCode::Char('x').into(), 36),
            Step::Stay
        ));
    }

    #[test]
    fn background_panel_list_keeps_the_status_beside_titles_on_a_wide_terminal() {
        let mut panel = Panel::default();
        panel.apply(Response::List(vec![
            Task::Monitor(json!({"status":"running",
                "subject":"MemAvailable below 1.5 GB while 3 build slots run"})),
            shell(
                "/home/dev/code/deepseek-code-dev/runs/dsb-skill-20261101/run.sh --all",
                "running",
            ),
        ]));
        let (lines, _) = panel.render(170, 40);
        let rows: Vec<_> = lines.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(
            rows[1..],
            [
                "  Background",
                "  2 active shells",
                "",
                "  ❯ ● MemAvailable below 1.5 GB while 3 build slots run    running",
                "    ● /home/dev/code/deepseek-code-dev/runs/dsb-skill-2…   running",
                "",
                "      Earlier in this session (0)",
                "",
                "  ↑/↓ to select · Enter to view · x to stop · Esc to close",
            ]
        );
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
        assert!(!panel.apply(Response::Stopped(vec![shell("sleep 90", "cancelled")])));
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
    #[test]
    fn background_panel_oversized_clusters_survive_resize_losslessly() {
        let script = format!("START{}៘END", "ᄀ".repeat(40));
        let mut panel = Panel::default();
        panel.apply(Response::Detail(shell(&script, "running"), Value::Null));
        for cols in [120, 60, 28, 15, 100, 120] {
            let (lines, _) = panel.render(cols, 200);
            assert!(
                lines.iter().all(|row| row.0.width() < cols),
                "{cols}: {lines:?}"
            );
            let rows: Vec<_> = lines
                .iter()
                .map(|r| r.0.as_str())
                .skip_while(|r| !r.starts_with("  Script:"))
                .take_while(|r| !r.trim().is_empty())
                .collect();
            assert!(rows.iter().all(|r| r.width() < cols), "{cols}: {rows:?}");
            let value = rows[0]
                .strip_prefix("  Script:")
                .unwrap()
                .trim_start_matches(' ');
            let indent = " ".repeat(rows[0].len() - value.len());
            let mut restored = value.to_owned();
            for row in &rows[1..] {
                restored.push_str(row.strip_prefix(&indent).unwrap());
            }
            assert_eq!(restored, script, "{cols} columns");
        }
    }

    #[test]
    fn background_panel_complete_detail_frame_uses_stored_completion_time() {
        let record = json!({"id":"1", "status":"completed", "updatedAt":"2023-11-14T22:17:09Z",
            "metadata":{"started_ms":1_700_000_000_000_u64,"command":"echo complete"}});
        for (task, heading) in [
            (Task::Shell(record.clone()), "  Shell details"),
            (Task::Monitor(record), "  Monitor details"),
        ] {
            let mut panel = Panel::default();
            panel.apply(Response::Detail(task, json!({"stdout":"complete\n"})));
            let (lines, _) = panel.render(100, 40);
            assert_eq!(
                lines.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    heading,
                    "",
                    "  Status:   completed",
                    "  Runtime:  3m 49s",
                    "  Script:   echo complete",
                    "  ",
                    "  Output:",
                    "  complete",
                    "",
                    "  ← to go back · Esc/Enter/Space to close",
                ]
            );
        }
    }

    #[test]
    fn background_panel_refresh_preserves_task_and_scroll_through_completion() {
        let task =
            |id: &str, status: &str| Task::Shell(json!({"id":id,"subject":id,"status":status}));
        let mut panel = Panel::default();
        panel.apply(Response::List(vec![
            task("a", "running"),
            task("b", "running"),
        ]));
        panel.key(KeyCode::Down.into(), 60);
        panel.apply(Response::List(vec![
            task("b", "running"),
            task("a", "running"),
        ]));
        assert_eq!(panel.selected_task().unwrap().id(), "b");
        let output = json!({"stdout":"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight"});
        panel.apply(Response::Detail(task("b", "running"), output.clone()));
        panel.render(60, 9);
        panel.key(KeyCode::Down.into(), 60);
        panel.apply(Response::Detail(task("b", "completed"), output));
        panel.render(60, 9);
        assert_eq!(panel.offset, 1);
        assert!(matches!(
            panel.key(KeyCode::Char('x').into(), 60),
            Step::Stay
        ));
        panel.apply(Response::List(vec![
            task("a", "running"),
            task("b", "completed"),
        ]));
        assert_eq!(panel.selected_task().unwrap().id(), "b");
        assert!(panel.earlier_open);
        panel.apply(Response::List(vec![task("a", "running")]));
        assert_eq!(panel.picker.selected, panel.active);
    }

    #[test]
    fn background_panel_paging_uses_rendered_height_and_keeps_narrow_controls() {
        // Even the widest case needs two full pages before the final clamped page.
        let script: String = (0..1000).map(|n| format!("{n:03}中")).collect();
        for cols in [21, 28, 60] {
            let mut panel = Panel::default();
            panel.apply(Response::List(vec![
                shell(&script, "running"),
                shell("done", "completed"),
            ]));
            panel.key(KeyCode::Down.into(), cols);
            let (list, selected) = panel.render(cols, 40);
            let history = list[selected..]
                .iter()
                .take_while(|r| !r.0.is_empty())
                .map(|r| r.0.trim().trim_start_matches('❯').trim())
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(history, "Earlier in this session (1)");
            panel.apply(Response::Detail(shell(&script, "running"), Value::Null));
            let (_heading, body, _) =
                detail_rows(&panel.detail.as_ref().unwrap().0, &Value::Null, cols - 3);
            let (page, _) = panel.render(cols, 40);
            let controls = page
                .iter()
                .skip(3 + panel.body_height)
                .map(|r| r.0.trim())
                .collect::<Vec<_>>()
                .join(" ")
                .replace(" · ", " ");
            assert_eq!(controls, "← to go back Esc/Enter/Space to close x to stop");
            assert_eq!(page.len(), 40);
            let count = panel.body_height;
            assert_eq!(page[1 + count].0.trim_start(), body[count - 1].trim_start());
            panel.key(KeyCode::PageDown.into(), cols);
            let (next, _) = panel.render(cols, 40);
            assert_eq!(next[2].0.trim_start(), body[count].trim_start());
            panel.key(KeyCode::PageUp.into(), cols);
            assert_eq!(panel.render(cols, 40).0, page);
            let mut painted = count;
            while painted < body.len() {
                panel.key(KeyCode::PageDown.into(), cols);
                let (page, _) = panel.render(cols, 40);
                let start = painted.min(body.len() - count);
                assert_eq!(panel.offset, start);
                for (row, expected) in page[2..2 + count].iter().zip(&body[start..]) {
                    assert_eq!(row.0, format!("  {expected}"));
                }
                painted = start + count;
            }
        }
    }
}
