//! Lifetime and cleanup of one foreground attachment.
use super::{
    jobs, log_job_observation, restore, PresentedFailure, Session, TerminalInput, WorkerDisplay,
};
use crate::terminal_output::StdoutWriteFailed;
use anyhow::{Context, Result};
use deepseek_code_core::{
    db::session_store::SessionDb,
    services::session_worker::{self, Worker},
};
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
    cancel: Vec<&'static str>,
    terminate: bool,
    stdout: Option<StdoutWriteFailed>,
    pause_goal: Option<String>,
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
pub(super) struct Shutdown {
    request: watch::Sender<Request>,
    process: Option<std::sync::mpsc::Sender<crate::MainEvent>>,
}

impl Shutdown {
    pub(super) fn listen() -> Result<(Self, impl Drop)> {
        let this = Self {
            request: watch::channel(Request::default()).0,
            process: crate::MAIN_EVENTS.try_with(Clone::clone).ok(),
        };
        let signals = this.clone();
        let guard = crate::signals::observe_signals(move |at, terminate| {
            signals.request(at, |state| {
                if terminate {
                    state.terminate = true;
                } else {
                    state.add_cancel("Ctrl+C");
                }
            });
        })?;
        Ok((this, guard))
    }

    fn request(&self, at: Instant, update: impl FnOnce(&mut Request)) {
        self.request.send_modify(|state| {
            let deadline = *state
                .deadline
                .get_or_insert_with(|| Deadline::from_request(at));
            let was_exiting = state.terminate || state.stdout.is_some();
            update(state);
            if !was_exiting && (state.terminate || state.stdout.is_some()) {
                if let Some(process) = &self.process {
                    let _ = process.send(crate::MainEvent::ExitBy(deadline.0.into_std()));
                }
            }
        });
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

    /// Called only for nonblocking queue sends under the latch's read lock.
    pub(super) fn enqueue<T>(&self, send: impl FnOnce() -> T) -> Option<T> {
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

    /// Reconciliation may never see a published job. Record a cancelling stop
    /// independently, including promotion of a stdout-only stop during cleanup.
    pub(super) async fn finish_startup(
        &self,
        session: &Session,
        in_flight: Option<Worker>,
        id: String,
        view: Option<&mut WorkerDisplay>,
        input: &mut Option<TerminalInput>,
        proposal: Option<Arc<deepseek_code_core::services::goal_proposals::Frontend>>,
    ) -> Result<()> {
        let Some(worker) = in_flight else {
            return self.finish(None, view, input, proposal).await;
        };
        let lookup_id = id.clone();
        let cleanup = async {
            let attachment = self.reconcile(session, lookup_id).await?;
            self.finish(attachment, view, input, proposal).await
        };
        let mut requests = self.request.subscribe();
        tokio::pin!(cleanup);
        let done = tokio::select! {
            biased;
            _ = requests.wait_for(Request::cancelling) => None,
            result = &mut cleanup => Some(result),
        };
        // A stdout-only cleanup may itself have observed promotion during its
        // final poll. Include that stop even when cleanup won the select.
        let saved = if self.request.borrow().cancelling() {
            let deadline = self
                .request
                .borrow()
                .deadline
                .expect("shutdown was requested");
            deadline
                .wait(off_thread(move || {
                    session_worker::cancel_pending_submit(&worker, &id)
                }))
                .await
                .and_then(|result| result)
                .context("Could not persist foreground submit cancellation")
        } else {
            Ok(())
        };
        let result = match done {
            Some(result) => result,
            None => cleanup.await,
        };
        if let Err(error) = saved {
            result.with_context(|| format!("{error:#}"))?;
            return Err(error);
        }
        result
    }

    /// The server may have received the frame even if the reply was interrupted.
    /// Look up the preallocated ID without sending a second request.
    async fn reconcile(&self, session: &Session, id: String) -> Result<Option<Arc<Attachment>>> {
        let deadline = self
            .request
            .borrow()
            .deadline
            .expect("shutdown was requested");
        let root = session.paths.data_dir.clone();
        let selected = session.selected_session()?;
        let find = off_thread(move || loop {
            if let Ok(job) = jobs::get(&root, &id) {
                return Attachment::open(root, selected, job).map(Some);
            }
            let remaining = deadline
                .cleanup_end()
                .saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        });
        tokio::time::timeout_at(deadline.cleanup_end(), find)
            .await
            .unwrap_or(Ok(None))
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
        let output = view.as_ref().map(|view| view.drain(reason.clone()));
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
            match &attachment {
                Some(attachment) if self.request.borrow().cancelling() => {
                    Some(self.finish_cancel(attachment.clone(), deadline).await)
                }
                _ => None,
            }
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

    async fn finish_cancel(
        &self,
        attachment: Arc<Attachment>,
        deadline: Deadline,
    ) -> Result<Option<jobs::Job>> {
        let stop = self.clone();
        let work = off_thread({
            let attachment = attachment.clone();
            move || {
                let mut state = jobs::get(&attachment.root, &attachment.job.id)?;
                if active(&state) {
                    attachment.cancel(deadline)?;
                    let goal = stop.request.borrow().pause_goal.clone();
                    if let Some(goal) = goal {
                        deepseek_code_core::services::session_goals::pause(
                            &attachment.selected,
                            attachment.selected.id(),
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
                        state = jobs::get(&attachment.root, &attachment.job.id)?;
                    }
                }
                if !stop.request.borrow().terminate
                    && state.session_id == state.parent_session_id
                    && matches!(state.status.as_str(), "completed" | "failed" | "cancelled")
                {
                    jobs::acknowledge_foreground(
                        &attachment.root,
                        &state.id,
                        &state.parent_session_id,
                    )?;
                }
                Ok(Some(state))
            }
        });
        tokio::time::timeout_at(deadline.cleanup_end(), work)
            .await
            .unwrap_or(Ok(None))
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
}

impl Attachment {
    fn open(root: PathBuf, selected: SessionDb, job: jobs::Job) -> Result<Arc<Self>> {
        let participants = jobs::hold_attachment(&root, &job, &selected)?;
        Ok(Arc::new(Self {
            root,
            selected,
            job,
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
    let (shutdown, _signals) = Shutdown::listen()?;
    shutdown.cancel("task stop");
    let deadline = shutdown
        .request
        .borrow()
        .deadline
        .expect("task stop requested");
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
