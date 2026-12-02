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
    cancel: Option<&'static str>,
    terminate: bool,
    stdout: Option<StdoutWriteFailed>,
    pause_goal: Option<String>,
}

impl Request {
    fn reason(&self) -> String {
        let mut reasons = Vec::new();
        if let Some(error) = &self.stdout {
            reasons.push(error.to_string());
        }
        if let Some(cause) = self.cancel {
            reasons.push(format!("Worker observation interrupted by {cause}"));
        }
        if self.terminate {
            reasons.push("Worker observation interrupted by termination".to_string());
        }
        reasons.join(". ")
    }
}

#[derive(Clone)]
pub(super) struct Shutdown(watch::Sender<Request>);

impl Shutdown {
    pub(super) fn listen() -> Result<(Self, impl Drop)> {
        let this = Self(watch::channel(Request::default()).0);
        let signals = this.clone();
        let guard = crate::signals::observe_signals(move |at, terminate| {
            signals.request(at, |state| {
                if terminate {
                    state.terminate = true;
                } else {
                    state.cancel.get_or_insert("Ctrl+C");
                }
            });
        })?;
        Ok((this, guard))
    }

    fn request(&self, at: Instant, update: impl FnOnce(&mut Request)) {
        self.0.send_modify(|state| {
            state
                .deadline
                .get_or_insert_with(|| Deadline::from_request(at));
            update(state);
        });
    }

    pub(super) fn cancel(&self, cause: &'static str) {
        self.request(Instant::now(), |state| {
            state.cancel.get_or_insert(cause);
        });
    }

    pub(super) fn interrupt_goal(&self, goal: String) {
        self.request(Instant::now(), |state| {
            state.cancel.get_or_insert("new user input");
            state.pause_goal = Some(goal);
        });
    }

    pub(super) fn stdout_failed(&self, error: StdoutWriteFailed) {
        self.request(Instant::now(), |state| {
            state.stdout.get_or_insert(error);
        });
    }

    pub(super) async fn requested(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|s| s.deadline.is_some()).await;
    }

    pub(super) fn started(&self) -> bool {
        self.0.borrow().deadline.is_some()
    }

    pub(super) async fn finish(
        &self,
        attachment: Arc<Attachment>,
        view: &mut WorkerDisplay,
        input: &mut Option<TerminalInput>,
        proposal: Option<Arc<deepseek_code_core::services::goal_proposals::Frontend>>,
    ) -> Result<()> {
        let first = self.0.borrow().clone();
        let deadline = first.deadline.expect("shutdown was requested");
        let reason = first.reason();
        let release = off_thread({
            let attachment = attachment.clone();
            let reason = reason.clone();
            let detach = first.stdout.is_some() && !first.terminate && first.cancel.is_none();
            move || {
                attachment.log(&reason);
                if detach {
                    let _ = jobs::detach(
                        &attachment.root,
                        &attachment.job.id,
                        &attachment.job.parent_session_id,
                    );
                }
                drop(proposal);
                Ok(())
            }
        });
        let output = view.drain(Some(reason.clone()), Some(reason));
        let drain = async move {
            let (_, output) = tokio::join!(release, output);
            output
        };
        tokio::pin!(drain);
        let mut rx = self.0.subscribe();
        let mut drained = false;
        if !first.terminate && first.cancel.is_none() {
            // A broken output alone detaches. A signal during the drain promotes
            // this shutdown to cancellation, retaining the original failure.
            drained = tokio::select! {
                biased;
                _ = rx.wait_for(|s| s.terminate || s.cancel.is_some()) => false,
                _ = deadline.wait(&mut drain) => true,
            };
            let current = self.0.borrow().clone();
            if drained && !current.terminate && current.cancel.is_none() {
                return Err(first.stdout.expect("view-only shutdown").into());
            }
        }
        let result = self.finish_cancel(attachment, deadline).await;
        if !drained {
            if let Ok(Ok(Some((display, actions)))) = deadline.wait(&mut drain).await {
                view.restore(display);
                for action in actions {
                    restore(input, action);
                }
            }
        }
        result
    }

    async fn finish_cancel(&self, attachment: Arc<Attachment>, deadline: Deadline) -> Result<()> {
        let stop = self.clone();
        let work = off_thread({
            let attachment = attachment.clone();
            move || {
                let mut state = jobs::get(&attachment.root, &attachment.job.id)?;
                if active(&state) {
                    attachment.cancel(deadline)?;
                    let goal = stop.0.borrow().pause_goal.clone();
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
                if !stop.0.borrow().terminate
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
        let settled = tokio::time::timeout_at(deadline.cleanup_end(), work).await;
        let state = self.0.borrow().clone();
        let reason = state.reason();
        let timed_out = matches!(settled, Ok(Ok(None)) | Err(_));
        let completed = matches!(&settled, Ok(Ok(Some(job))) if job.status == "completed");
        let diagnostic = match settled {
            Ok(Err(e)) => format!(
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
        let log = diagnostic.clone();
        let _ = deadline
            .wait(off_thread(move || {
                attachment.log(&log);
                Ok(())
            }))
            .await;
        if timed_out {
            tokio::time::sleep_until(deadline.0).await;
        }
        if let Some(error) = state.stdout {
            return Err(error.into());
        }
        if completed && !state.terminate {
            return Ok(());
        }
        Err(PresentedFailure(diagnostic).into())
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
                let deadline = shutdown.0.borrow().deadline.expect("shutdown was requested");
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
    let deadline = shutdown.0.borrow().deadline.expect("task stop requested");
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
