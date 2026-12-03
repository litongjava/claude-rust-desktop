//! Lifetime and cleanup of one foreground attachment.
use super::{
    jobs, log_job_observation, restore, PresentedFailure, Session, TerminalInput, WorkerDisplay,
};
use crate::terminal_output::StdoutWriteFailed;
use anyhow::{Context, Result};
use deepseek_code_core::db::session_store::SessionDb;
use std::{future::Future, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{oneshot, watch},
    time::Instant,
};

const GRACE: Duration = Duration::from_secs(5);
// Leave time within the original budget to deliver the real SQLite or worker
// diagnostic to the job log, even when the terminal cannot consume a footer.
const DIAGNOSTIC_TIME: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
struct Deadline(Instant);

impl Deadline {
    fn from_request(at: Instant) -> Self {
        Self(at + GRACE)
    }

    async fn wait<T>(self, work: impl Future<Output = T>) -> Result<T> {
        tokio::time::timeout_at(self.0, work)
            .await
            .context("Foreground shutdown deadline expired")
    }

    fn cleanup_end(self) -> Instant {
        self.0 - DIAGNOSTIC_TIME
    }
}

/// A blocked filesystem or terminal thread cannot hold the async runtime open.
/// The caller owns the receiver, so dropping a wait never joins the thread.
pub(super) fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> impl Future<Output = Result<T>> {
    let (tx, rx) = oneshot::channel();
    let started = std::thread::Builder::new()
        .name("worker-cleanup".into())
        .spawn(move || {
            let _ = tx.send(work());
        });
    async move {
        drop(started?);
        rx.await.context("Worker cleanup stopped")?
    }
}

#[derive(Clone, Default)]
struct Request {
    deadline: Option<Deadline>,
    epoch: u64,
    cancel: Vec<&'static str>,
    terminate: bool,
    stdout: Option<StdoutWriteFailed>,
    pause_goal: Option<String>,
    attachment: Option<std::sync::Weak<Attachment>>,
}

impl Request {
    fn add_cancel(&mut self, cause: &'static str) {
        if !self.cancel.contains(&cause) {
            self.cancel.push(cause);
        }
    }

    fn cancelling(&self) -> bool {
        self.terminate || !self.cancel.is_empty()
    }

    fn reason(&self) -> String {
        let mut reasons = Vec::new();
        if let Some(error) = &self.stdout {
            reasons.push(error.to_string());
        }
        for cause in &self.cancel {
            reasons.push(format!("Worker observation interrupted by {cause}"));
        }
        if self.terminate {
            reasons.push("Worker observation interrupted by termination".to_string());
        }
        reasons.join(". ")
    }
}

#[derive(Clone)]
pub(crate) struct Shutdown {
    request: watch::Sender<Request>,
    process: Option<std::sync::mpsc::Sender<crate::MainEvent>>,
}

static PROCESS: std::sync::OnceLock<Shutdown> = std::sync::OnceLock::new();

impl Shutdown {
    fn new() -> Self {
        Self {
            request: watch::channel(Request::default()).0,
            process: crate::MAIN_EVENTS.try_with(Clone::clone).ok(),
        }
    }

    pub(crate) fn install() -> Result<()> {
        PROCESS.get_or_init(Self::new);
        crate::signals::install().map_err(anyhow::Error::msg)
    }

    pub(crate) fn process_signal(at: Instant, terminate: bool) {
        if let Some(owner) = PROCESS.get() {
            owner.signal(at, terminate);
        }
    }

    fn signal(&self, at: Instant, terminate: bool) {
        self.request(at, |state| {
            if terminate {
                state.terminate = true;
            } else {
                state.add_cancel("Ctrl+C");
            }
        });
    }

    pub(super) fn foreground() -> Result<(Self, Option<Arc<crate::signals::SignalObserver>>)> {
        if let Some(owner) = PROCESS.get() {
            return Ok((owner.clone(), None));
        }
        // Embedded test frontends don't go through cli_main.
        let (owner, guard) = Self::listen()?;
        Ok((owner, Some(guard)))
    }

    pub(super) fn listen() -> Result<(Self, Arc<crate::signals::SignalObserver>)> {
        let this = Self::new();
        let signals = this.clone();
        let guard =
            crate::signals::observe_signals(move |at, terminate| signals.signal(at, terminate))?;
        Ok((this, guard))
    }

    // The editor records the scope it returned to. A signal received after
    // that point belongs to the new submission and cannot be acknowledged here.
    pub(crate) fn editor_interrupt() -> Option<u64> {
        let state = PROCESS.get()?.request.borrow();
        (state.cancelling() && !state.terminate && state.stdout.is_none()).then_some(state.epoch)
    }

    pub(crate) fn explicit_prompt(interrupted: Option<u64>) {
        if let (Some(owner), Some(epoch)) = (PROCESS.get(), interrupted) {
            owner.rearm(epoch);
        }
    }

    fn rearm(&self, epoch: u64) {
        self.request.send_if_modified(|state| {
            if state.epoch != epoch || state.terminate || state.stdout.is_some() {
                return false;
            }
            *state = Request {
                epoch: epoch.wrapping_add(1),
                ..Request::default()
            };
            true
        });
    }

    fn request(&self, at: Instant, update: impl FnOnce(&mut Request)) {
        self.update(|state| {
            let deadline = *state
                .deadline
                .get_or_insert_with(|| Deadline::from_request(at));
            let was_exiting = state.terminate || state.stdout.is_some();
            update(state);
            state.epoch = state.epoch.wrapping_add(1);
            if !was_exiting && (state.terminate || state.stdout.is_some()) {
                if let Some(process) = &self.process {
                    let _ = process.send(crate::MainEvent::ExitBy(deadline.0.into_std()));
                }
            }
        });
    }

    /// Publication and stop can race. Whichever arrives second starts durable
    /// cancellation, without waiting for an observer poll or a terminal write.
    pub(super) fn arm(&self, attachment: &Arc<Attachment>) {
        self.update(|state| state.attachment = Some(Arc::downgrade(attachment)));
    }

    fn update(&self, change: impl FnOnce(&mut Request)) {
        let mut pending = None;
        self.request.send_modify(|state| {
            change(state);
            if state.cancelling() {
                pending = state
                    .attachment
                    .take()
                    .and_then(|weak| weak.upgrade())
                    .map(|attachment| (attachment, state.deadline.expect("stop has a deadline")));
            }
        });
        if let Some((attachment, deadline)) = pending {
            let request = self.request.subscribe();
            let settlement = attachment.settlement.clone();
            let started = std::thread::Builder::new()
                .name("worker-cancel".into())
                .spawn(move || {
                    let result = attachment
                        .settle_cancel(request, deadline)
                        .map_err(|e| format!("{e:#}"));
                    attachment.settlement.send_replace(Some(result));
                });
            if let Err(error) = started {
                settlement.send_replace(Some(Err(error.to_string())));
            }
        }
    }

    pub(super) fn cancel(&self, cause: &'static str) {
        self.request(Instant::now(), |state| {
            state.add_cancel(cause);
        });
    }

    pub(super) fn interrupt_goal(&self, goal: String) {
        self.request(Instant::now(), |state| {
            state.add_cancel("new user input");
            state.pause_goal = Some(goal);
        });
    }

    pub(super) fn stdout_failed(&self, error: StdoutWriteFailed) {
        self.request(Instant::now(), |state| {
            state.stdout.get_or_insert(error);
        });
    }

    pub(super) async fn requested(&self) {
        let mut rx = self.request.subscribe();
        let _ = rx.wait_for(|s| s.deadline.is_some()).await;
    }

    pub(super) fn started(&self) -> bool {
        self.request.borrow().deadline.is_some()
    }

    /// Admit a nonblocking send or authorization check under the stop latch.
    pub(crate) fn enqueue<T>(&self, send: impl FnOnce() -> T) -> Option<T> {
        let request = self.request.borrow();
        request.deadline.is_none().then(send)
    }

    /// Both entry and wakeup are stop-biased, including a stop already latched
    /// before this phase's future has ever been polled.
    pub(super) async fn running<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.requested() => Err(PresentedFailure(self.request.borrow().reason()).into()),
            result = work => result,
        }
    }

    /// Linearize IPC admission with input publication. Each poll of this
    /// nonblocking IPC future may advance its write only under a running latch.
    pub(super) async fn submit<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::pin!(work);
        self.running(std::future::poll_fn(|cx| {
            let request = self.request.borrow();
            if request.deadline.is_some() {
                return std::task::Poll::Ready(Err(PresentedFailure(request.reason()).into()));
            }
            work.as_mut().poll(cx)
        }))
        .await
    }

    pub(super) async fn finish(
        &self,
        attachment: Option<Arc<Attachment>>,
        mut view: Option<&mut WorkerDisplay>,
        input: &mut Option<TerminalInput>,
        proposal: Option<Arc<deepseek_code_core::services::goal_proposals::Frontend>>,
    ) -> Result<()> {
        let first = self.request.borrow().clone();
        let deadline = first.deadline.expect("shutdown was requested");
        if let Some(reader) = input.as_mut() {
            reader.abandon_answer();
        }
        let reason = first.reason();
        let (report_settlement, settlement) = std::sync::mpsc::channel();
        let output = view
            .as_ref()
            .map(|view| view.drain(reason.clone(), first.cancelling().then_some(settlement)));
        let release = off_thread({
            let attachment = attachment.clone();
            let detach = !first.cancelling();
            move || {
                if let Some(attachment) = attachment {
                    attachment.log(&reason);
                    if detach {
                        let _ = jobs::detach(
                            &attachment.root,
                            &attachment.job.id,
                            &attachment.job.parent_session_id,
                        );
                    }
                }
                drop(proposal);
                Ok(())
            }
        });
        let drain = async {
            let actions = async {
                match output {
                    Some(output) => output.await.ok().flatten().unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            let (_, actions) = tokio::join!(release, actions);
            actions
        };
        tokio::pin!(drain);

        // A view-only exit may be promoted while an output operation is
        // pending. Once promoted, cancellation and rendering run independently.
        let mut rx = self.request.subscribe();
        let mut actions = None;
        if !first.cancelling() {
            tokio::select! {
                biased;
                _ = rx.wait_for(Request::cancelling) => {}
                drained = tokio::time::timeout_at(deadline.cleanup_end(), &mut drain) => {
                    actions = Some(drained.unwrap_or_default());
                }
            }
        }
        let cancellation = async {
            let settled = match &attachment {
                Some(attachment) if self.request.borrow().cancelling() => {
                    let mut settlement = attachment.settlement.subscribe();
                    let result = match tokio::time::timeout_at(
                        deadline.cleanup_end(),
                        settlement.wait_for(Option::is_some),
                    )
                    .await
                    {
                        Ok(result) => result
                            .expect("attachment owns sender")
                            .as_ref()
                            .expect("settled")
                            .clone()
                            .map_err(anyhow::Error::msg),
                        Err(_) => Ok(None),
                    };
                    Some(result)
                }
                _ => None,
            };
            let interrupted = matches!(
                &settled,
                Some(Ok(Some(job))) if matches!(job.status.as_str(), "failed" | "cancelled")
            );
            let _ = report_settlement.send(interrupted);
            settled
        };
        let remaining_output = async {
            match actions {
                Some(actions) => actions,
                None => tokio::time::timeout_at(deadline.cleanup_end(), &mut drain)
                    .await
                    .unwrap_or_default(),
            }
        };
        let (settled, actions) = tokio::join!(cancellation, remaining_output);
        for action in actions
            .into_iter()
            .chain(view.as_mut().into_iter().flat_map(|v| v.pending_actions()))
        {
            restore(input, action);
        }
        // A pending batch can fail on stdout after the worker has acknowledged
        // cancellation. Select both the durable diagnostic and the result here.
        let timed_out = matches!(settled, Some(Ok(None)));
        let completed = matches!(&settled, Some(Ok(Some(job))) if job.status == "completed");
        loop {
            let state = rx.borrow_and_update().clone();
            let reason = state.reason();
            let diagnostic = match &settled {
                Some(Err(e)) => format!(
                    "Could not cancel worker on {}: {e:#}. {reason}",
                    if state.terminate {
                        "termination"
                    } else {
                        "interrupt"
                    }
                ),
                _ if timed_out => format!("Timed out waiting for worker cancellation. {reason}"),
                _ => reason,
            };
            if let Some(attachment) = attachment.clone() {
                let log = diagnostic.clone();
                let _ = deadline
                    .wait(off_thread(move || {
                        attachment.log(&log);
                        Ok(())
                    }))
                    .await;
            }
            if timed_out && Instant::now() < deadline.0 && deadline.wait(rx.changed()).await.is_ok()
            {
                continue;
            }
            if let Some(error) = state.stdout {
                let error = anyhow::Error::new(error);
                return Err(
                    if settled.is_some() || state.terminate || !state.cancel.is_empty() {
                        error.context(diagnostic)
                    } else {
                        error
                    },
                );
            }
            if completed && !state.terminate {
                return Ok(());
            }
            return Err(PresentedFailure(diagnostic).into());
        }
    }
}

fn active(job: &jobs::Job) -> bool {
    matches!(job.status.as_str(), "starting" | "running")
}

/// All control and off-thread cleanup retain the exact participants authorized
/// at admission, even if the observer exhausts its budget before an I/O returns.
pub(super) struct Attachment {
    root: PathBuf,
    selected: SessionDb,
    pub(super) job: jobs::Job,
    _participants: Box<dyn Send + Sync>,
    settlement: watch::Sender<Option<Result<Option<jobs::Job>, String>>>,
}

impl Attachment {
    fn open(root: PathBuf, selected: SessionDb, job: jobs::Job) -> Result<Arc<Self>> {
        let participants = jobs::hold_attachment(&root, &job, &selected)?;
        Ok(Arc::new(Self {
            root,
            selected,
            job,
            settlement: watch::channel(None).0,
            _participants: Box::new(participants),
        }))
    }

    pub(super) async fn admit(
        session: &Session,
        job: &jobs::Job,
        shutdown: &Shutdown,
    ) -> Result<Arc<Self>> {
        let root = session.paths.data_dir.clone();
        let selected = session.selected_session()?;
        let job = job.clone();
        let work = off_thread(move || Self::open(root, selected, job));
        tokio::pin!(work);
        tokio::select! {
            biased;
            _ = shutdown.requested() => {
                let deadline = shutdown.request.borrow().deadline.expect("shutdown was requested");
                deadline.wait(work).await?
            }
            admission = &mut work => admission,
        }
    }

    fn settle_cancel(
        &self,
        request: watch::Receiver<Request>,
        deadline: Deadline,
    ) -> Result<Option<jobs::Job>> {
        let mut state = jobs::get(&self.root, &self.job.id)?;
        if active(&state) {
            self.cancel(deadline)?;
            let goal = request.borrow().pause_goal.clone();
            if let Some(goal) = goal {
                deepseek_code_core::services::session_goals::pause(
                    &self.selected,
                    self.selected.id(),
                    &goal,
                    "New user input interrupted the retry delay",
                )?;
            }
            while active(&state) {
                let remaining = deadline
                    .cleanup_end()
                    .saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(None);
                }
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
                state = jobs::get(&self.root, &self.job.id)?;
            }
        }
        if !request.borrow().terminate
            && state.session_id == state.parent_session_id
            && matches!(state.status.as_str(), "completed" | "failed" | "cancelled")
        {
            jobs::acknowledge_foreground(&self.root, &state.id, &state.parent_session_id)?;
        }
        Ok(Some(state))
    }

    fn log(&self, message: &str) {
        log_job_observation(
            &self.root,
            &self.job.id,
            &format!("Frontend observed: {message}"),
        );
    }

    fn cancel(&self, deadline: Deadline) -> Result<()> {
        anyhow::ensure!(
            Instant::now() < deadline.0,
            "Foreground cancellation deadline expired"
        );
        let job = jobs::cancel(&self.root, &self.job.id)?;
        let execution =
            deepseek_code_core::services::session_worker::job_execution_session(&self.root, &job)?;
        deepseek_code_core::services::async_hooks::signal_cancel(&self.root, &execution);
        if job.session_id == self.selected.id() && execution == self.selected.id() {
            deepseek_code_core::services::goal_proposals::discard_before(
                &self.selected,
                self.selected.id(),
                (deadline.cleanup_end() - DIAGNOSTIC_TIME).into_std(),
            )?;
        }
        Ok(())
    }
}

/// A standalone SDK or /tasks stop is a new request. An already pending
/// process termination is inherited when registering its scope.
pub(crate) async fn cancel_job(session: &Session, id: &str) -> Result<()> {
    let deadline =
        Deadline::from_request(crate::signals::termination_started().unwrap_or_else(Instant::now));
    let selected = session.selected_session()?;
    let root = session.paths.data_dir.clone();
    let id = id.to_owned();
    deadline
        .wait(off_thread(move || {
            let job = jobs::get(&root, &id)?;
            Attachment::open(root, selected, job)?.cancel(deadline)
        }))
        .await?
}

/// Panel selection is a parent-only operation. Retain the participant guards
/// across admission and cancellation, even if a lifecycle lock delayed opening.
pub(crate) fn cancel_panel_job(
    root: PathBuf,
    selected: SessionDb,
    job: jobs::Job,
    authorize: &impl Fn() -> bool,
) -> Result<()> {
    anyhow::ensure!(
        job.parent_session_id == selected.id(),
        "Task belongs to another parent"
    );
    let attachment = Attachment::open(root, selected, job)?;
    if authorize() {
        attachment.cancel(Deadline::from_request(Instant::now()))?;
    }
    Ok(())
}

#[cfg(test)]
mod owner_tests {
    use super::*;

    #[test]
    fn explicit_prompt_acknowledges_only_the_interrupt_seen_by_the_editor() {
        let owner = Shutdown::new();
        let view = owner.clone();
        owner.cancel("Ctrl+C");
        let first = owner.request.borrow().epoch;
        assert!(view.enqueue(|| ()).is_none());
        view.cancel("Ctrl+C");
        owner.rearm(first);
        assert!(owner.started());
        let latest = owner.request.borrow().epoch;
        owner.rearm(latest);
        assert!(view.enqueue(|| ()).is_some());
        owner.signal(Instant::now(), true);
        let terminal = owner.request.borrow().epoch;
        owner.rearm(terminal);
        assert!(view.enqueue(|| ()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn second_signal_after_application_runtime_teardown() {
        const CHILD: &str = "DCL_TEST_FOREGROUND_SIGNAL_TEARDOWN";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "worker_frontend::shutdown::owner_tests::second_signal_after_application_runtime_teardown"])
                .env(CHILD, "1")
                .status().unwrap();
            assert!(result.success());
            return;
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async { Shutdown::install().unwrap() });
        drop(runtime);
        let owner = PROCESS.get().unwrap();
        for signal in [libc::SIGINT, libc::SIGTERM] {
            assert_eq!(unsafe { libc::raise(signal) }, 0);
            let limit = std::time::Instant::now() + Duration::from_secs(2);
            while if signal == libc::SIGTERM {
                !owner.request.borrow().terminate
            } else {
                !owner.started()
            } {
                assert!(std::time::Instant::now() < limit);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(owner.request.borrow().cancel, ["Ctrl+C"]);
    }
}
