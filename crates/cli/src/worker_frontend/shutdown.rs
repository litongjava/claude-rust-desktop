//! Lifetime and cleanup of one foreground attachment.
use super::{
    jobs, log_job_observation, restore, PresentedFailure, Session, TerminalInput, WorkerDisplay,
};
use crate::terminal_output::StdoutWriteFailed;
use anyhow::{Context, Result};
use deepseek_code_core::db::session_store::SessionDb;
use std::{
    future::Future,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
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
    let scope = deepseek_code_core::foreground::scope();
    let started = std::thread::Builder::new()
        .name("worker-cleanup".into())
        .spawn(move || {
            let _ = tx.send(deepseek_code_core::foreground::SCOPE.sync_scope(scope.into(), work));
        });
    async move {
        drop(started?);
        rx.await.context("Worker cleanup stopped")?
    }
}

/// Captured at input, before command expansion, lock waits or delayed dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionOrigin {
    Automatic(u64),
    Explicit(u64),
}

impl Default for ActionOrigin {
    fn default() -> Self {
        Self::Automatic(deepseek_code_core::foreground::scope())
    }
}

#[derive(Clone, Default)]
struct Request {
    deadline: Option<Deadline>,
    epoch: u64,
    scope: u64,
    revision: u64,
    reported: Option<u64>,
    final_log: bool,
    single: bool,
    sealed: bool,
    cancel: Vec<&'static str>,
    terminate: bool,
    stdout: Option<StdoutWriteFailed>,
    pause_goal: Option<String>,
    attachment: Option<Arc<Attachment>>,
    dispatched: bool,
    may_run: bool,
    in_entry: bool,
    resolving: bool,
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
    fn proof(&self) -> bool {
        !self.cancelling()
            || (!self.resolving && self.attachment.as_ref().is_none_or(|a| a.proved()))
    }

    fn reported(&self) -> bool {
        self.attachment.is_none() || self.reported == Some(self.revision)
    }

    fn diagnostic(&self) -> String {
        let reason = self.reason();
        if let Some(target) = self.attachment.as_ref().filter(|_| self.cancelling()) {
            let settled = target.settlement.borrow();
            if let Some(Err(error)) = settled.as_ref() {
                let cause = if self.terminate {
                    "termination"
                } else {
                    "interrupt"
                };
                return format!("Could not cancel worker on {cause}: {error}. {reason}");
            }
            if matches!(settled.as_ref(), Some(Ok(None)))
                || (settled.is_none() && Instant::now() >= self.deadline.unwrap().cleanup_end())
            {
                if !target.proved() {
                    if let Some(error) = target.marker_error.lock().unwrap().as_ref() {
                        return format!(
                            "Timed out publishing worker cancellation: {error}. {reason}"
                        );
                    }
                }
                return format!("Timed out waiting for worker cancellation. {reason}");
            }
        }
        reason
    }

    fn completed(&self) -> bool {
        self.attachment
            .as_ref()
            .and_then(|a| a.terminal_job.get())
            .is_some_and(|job| job.status == "completed")
    }
}

type CancelWork = (Arc<Attachment>, Shutdown, Deadline);

struct CancelDriver {
    pending: Arc<AtomicUsize>,
    diagnostics: std::sync::mpsc::SyncSender<Shutdown>,
    marker: std::sync::mpsc::Sender<CancelWork>,
    observer: std::sync::mpsc::Sender<CancelWork>,
}

impl CancelDriver {
    fn start() -> Result<Self> {
        let pending = Arc::new(AtomicUsize::new(0));
        let writing = pending.clone();
        let observing = pending.clone();
        let (marker, writes) = std::sync::mpsc::channel::<CancelWork>();
        std::thread::Builder::new()
            .name("worker-cancel".into())
            .spawn(move || {
                for (target, owner, deadline) in writes {
                    target.publish_marker(deadline);
                    owner.notify_main();
                    writing.fetch_sub(1, Ordering::Release);
                }
            })?;
        // State reads and ancillary cleanup can block independently of a marker
        // retry. Neither lane allocates a thread after execution is granted.
        let (observer, stops) = std::sync::mpsc::channel::<CancelWork>();
        std::thread::Builder::new()
            .name("worker-settle".into())
            .spawn(move || {
                for (target, owner, deadline) in stops {
                    let result = target
                        .settle_cancel(owner.request.subscribe(), deadline)
                        .map_err(|e| format!("{e:#}"));
                    observing.fetch_sub(1, Ordering::Release);
                    owner.settled(&target, result);
                }
            })?;
        let (diagnostics, dirty) = std::sync::mpsc::sync_channel::<Shutdown>(1);
        std::thread::Builder::new()
            .name("worker-cleanup".into())
            .spawn(move || {
                for owner in dirty {
                    owner.write_diagnostic();
                }
            })?;
        Ok(Self {
            marker,
            observer,
            pending,
            diagnostics,
        })
    }

    fn dispatch(&self, work: CancelWork) {
        self.pending.fetch_add(2, Ordering::AcqRel);
        let _ = self.marker.send(work.clone());
        let _ = self.observer.send(work);
    }
}

#[derive(Clone)]
pub(crate) struct Shutdown {
    request: watch::Sender<Request>,
    scope: Option<u64>,
    process: Option<std::sync::mpsc::Sender<crate::MainEvent>>,
    driver: Arc<CancelDriver>,
    restore: Option<std::sync::mpsc::SyncSender<std::time::Instant>>,
}

// An IPC poll already holds this owner's read guard. Do not acquire it recursively.
tokio::task_local! { static GRANTED_POLL: u64; }
static PROCESS: std::sync::OnceLock<Shutdown> = std::sync::OnceLock::new();

impl Shutdown {
    fn new() -> Result<Self> {
        let process = crate::MAIN_EVENTS.try_with(Clone::clone).ok();
        let restore = if process.is_some() {
            crate::terminal::screen_mode::reserve_exit_restore()?
        } else {
            None
        };
        Ok(Self {
            restore,
            scope: None,
            driver: Arc::new(CancelDriver::start()?),
            request: watch::channel(Request::default()).0,
            process,
        })
    }

    pub(crate) fn install() -> Result<()> {
        if PROCESS.get().is_none() {
            let _ = PROCESS.set(Self::new()?);
        }
        let _ = deepseek_code_core::foreground::ADMITTED.set(|scope| {
            if GRANTED_POLL.try_with(|held| *held == scope).unwrap_or(false) {
                return true;
            }
            let state = PROCESS.get().expect("installed owner").request.borrow();
            !state.sealed && state.deadline.is_none() && state.scope == scope
        });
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
            deepseek_code_core::foreground::check()?;
            return Ok((
                Self {
                    scope: Some(deepseek_code_core::foreground::scope()),
                    ..owner.clone()
                },
                None,
            ));
        }
        // Embedded test frontends don't go through cli_main.
        let (owner, guard) = Self::listen()?;
        Ok((owner, Some(guard)))
    }

    #[cfg(test)]
    fn for_current_scope(&self) -> Self {
        Self {
            scope: Some(self.request.borrow().scope),
            ..self.clone()
        }
    }

    fn current(&self, state: &Request) -> bool {
        !state.sealed && self.scope.is_none_or(|scope| scope == state.scope)
    }

    pub(super) fn listen() -> Result<(Self, Arc<crate::signals::SignalObserver>)> {
        let this = Self::new()?;
        let signals = this.clone();
        let guard =
            crate::signals::observe_signals(move |at, terminate| signals.signal(at, terminate))?;
        Ok((this, guard))
    }

    pub(crate) fn explicit_action() -> ActionOrigin {
        ActionOrigin::Explicit(
            PROCESS
                .get()
                .map_or(0, |owner| owner.request.borrow().epoch),
        )
    }

    pub(crate) fn dispatch(origin: ActionOrigin) -> Result<()> {
        if let Some(owner) = PROCESS.get() {
            deepseek_code_core::foreground::SCOPE
                .try_with(|current| -> Result<()> {
                    current.set(owner.admit_action(origin)?);
                    Ok(())
                })
                .context("Missing foreground task scope")??;
        }
        Ok(())
    }

    fn admit_action(&self, origin: ActionOrigin) -> Result<u64> {
        let mut admitted = None;
        let mut previous = None;
        self.request.send_if_modified(|s| {
            if s.sealed {
                return false;
            }
            if s.deadline.is_none() {
                if origin == ActionOrigin::Automatic(s.scope) || origin == ActionOrigin::Explicit(s.epoch) {
                    admitted = Some(s.scope);
                }
                return false;
            }
            if origin != ActionOrigin::Explicit(s.epoch)
                || s.single
                || s.terminate
                || s.stdout.is_some()
                || !s.proof() && s.deadline.is_some_and(|d| Instant::now() < d.0)
            {
                return false;
            }
            previous = s.attachment.take();
            *s = Request {
                epoch: s.epoch,
                scope: s.scope.wrapping_add(1),
                revision: s.revision.wrapping_add(1),
                ..Request::default()
            };
            admitted = Some(s.scope);
            true
        });
        drop(previous);
        admitted.context("Foreground admission is closed")
    }

    fn request(&self, at: Instant, update: impl FnOnce(&mut Request)) {
        self.update(|state| {
            state
                .deadline
                .get_or_insert_with(|| Deadline::from_request(at));
            update(state);
            state.epoch = state.epoch.wrapping_add(1);
            state.revision = state.revision.wrapping_add(1);
        });
    }

    fn notify_main(&self) {
        if let Some(main) = &self.process {
            let _ = main.send(crate::MainEvent::Changed);
        }
    }

    fn wake(&self) {
        self.notify_main();
        if let Some(restore) = &self.restore {
            let state = self.request.borrow();
            if let Some(d) = state
                .deadline
                .filter(|_| state.terminate || state.stdout.is_some() || state.single)
            {
                let _ = restore.try_send(d.cleanup_end().into_std());
            }
        }
        let log = {
            let s = self.request.borrow();
            s.final_log && !s.reported()
        };
        if log {
            let _ = self.driver.diagnostics.try_send(self.clone());
        }
    }

    fn settled(&self, target: &Arc<Attachment>, result: Result<Option<jobs::Job>, String>) {
        self.request.send_modify(|s| {
            target.settlement.send_replace(Some(result));
            if s.attachment
                .as_ref()
                .is_some_and(|a| Arc::ptr_eq(a, target))
            {
                s.revision = s.revision.wrapping_add(1);
            }
        });
        self.wake();
    }

    fn write_diagnostic(&self) {
        let state = self.request.borrow().clone();
        if state.reported() || state.sealed || !state.final_log {
            return;
        }
        if let Some(target) = &state.attachment {
            let message = format!("Frontend observed: {}", state.diagnostic());
            if super::append_job_observation(
                &target.root,
                &target.job.id,
                &message,
                state.deadline.map(|end| end.0.into_std()),
            )
            .is_err()
            {
                // No receipt for an open failure or short write. Recheck the
                // current revision before retrying within the original deadline.
                if state.deadline.is_some_and(|end| Instant::now() < end.0) {
                    std::thread::sleep(Duration::from_millis(20));
                    self.wake();
                }
                return;
            }
        }
        self.request.send_if_modified(|s| {
            if s.revision != state.revision {
                return false;
            }
            s.reported = Some(state.revision);
            true
        });
        self.notify_main();
    }

    pub(crate) fn single_command(single: bool) {
        if let Some(owner) = PROCESS.get() {
            owner.request.send_modify(|s| s.single = single);
            owner.wake();
        }
    }

    pub(crate) fn output_result() -> Result<()> {
        if let Some(owner) = PROCESS.get() {
            let state = owner.request.borrow();
            if let Some(error) = &state.stdout {
                return Err(anyhow::Error::new(error.clone()).context(state.diagnostic()));
            }
        }
        Ok(())
    }

    pub(crate) fn process_stdout(error: StdoutWriteFailed) {
        if let Some(owner) = PROCESS.get() {
            owner.stdout_failed(error);
        }
    }

    pub(crate) fn installed() -> bool {
        PROCESS.get().is_some()
    }

    /// OS main alone can seal an exit. A completed runtime is a candidate while
    /// a marker or the receipt for the current diagnostic is still outstanding.
    pub(crate) fn seal(
        candidate: Option<std::process::ExitCode>,
        handoff: &mut Option<(u64, std::sync::mpsc::Sender<()>)>,
    ) -> crate::MainDecision {
        use crate::MainDecision::*;
        use std::process::ExitCode;
        let Some(owner) = PROCESS.get() else {
            return candidate.map_or(Wait(None), |c| Exit(c, true));
        };
        let mut decision = Wait(None);
        let mut log = false;
        owner.request.send_modify(|s| {
            let stopping = s.deadline.is_some();
            let must_exit = s.terminate || s.stdout.is_some() || s.single && s.cancelling();
            let end = s.deadline.filter(|_| must_exit || candidate.is_some());
            let expired = end.is_some_and(|d| Instant::now() >= d.0);
            if !stopping && candidate == Some(ExitCode::SUCCESS) {
                if let Some((scope, ready)) = handoff.take() {
                    // This nonblocking send consumes the handoff under the stop gate.
                    decision = if scope == s.scope && ready.send(()).is_ok() {
                        Transferred
                    } else {
                        Exit(ExitCode::FAILURE, false)
                    };
                    return;
                }
            }
            if (candidate.is_some() && (!stopping || s.proof() && s.reported())) || expired {
                let failed = handoff.is_some()
                    || s.terminate
                    || s.stdout.is_some()
                    || s.single && s.cancelling() && !s.completed();
                s.sealed = true;
                decision = Exit(
                    if failed {
                        ExitCode::FAILURE
                    } else {
                        candidate.unwrap_or(ExitCode::FAILURE)
                    },
                    !stopping,
                );
            } else {
                if candidate.is_some() && stopping && !s.reported() {
                    s.final_log = true;
                    log = true;
                }
                decision = Wait(end.map(|d| d.0.into_std()));
            }
        });
        if log {
            let _ = owner.driver.diagnostics.try_send(owner.clone());
        }
        decision
    }

    pub(super) fn begin_entry(&self) -> Result<impl Drop + '_> {
        struct Entry<'a>(&'a Shutdown);
        impl Drop for Entry<'_> {
            fn drop(&mut self) {
                self.0.request.send_modify(|state| state.in_entry = false);
            }
        }
        let entered = self.request.send_if_modified(|state| {
            if !self.current(state) || state.deadline.is_some() || state.in_entry {
                return false;
            }
            state.in_entry = true;
            true
        });
        anyhow::ensure!(entered, "Foreground admission is closed");
        let entry = Entry(self);
        let previous = self.request.borrow().attachment.clone();
        if let Some(previous) = previous {
            // A lost grant reply can leave the job executing. Reuse the slot
            // only after the original supervisor has published terminal proof.
            let job = jobs::get(&previous.root, &previous.job.id)?;
            anyhow::ensure!(
                terminal(&job),
                "Previous foreground job may still be executing"
            );
            self.release();
        }
        Ok(entry)
    }

    /// Publication and stop can race. Whichever arrives second starts durable
    /// cancellation, without waiting for an observer poll or a terminal write.
    pub(super) fn arm(&self, attachment: &Arc<Attachment>) {
        self.update(|state| {
            debug_assert!(state.attachment.is_none());
            state.attachment = Some(attachment.clone());
            state.resolving = false;
            state.dispatched = false;
            state.may_run = false;
        });
    }

    /// Only ordinary completed views and intentional handoffs give up their
    /// target. A failed stdout remains promotable through final diagnostics.
    pub(super) fn release(&self) {
        let mut released = None;
        self.request.send_modify(|state| {
            if state.deadline.is_none() {
                released = state.attachment.take();
            }
        });
        drop(released);
    }

    fn update(&self, change: impl FnOnce(&mut Request)) {
        self.request.send_modify(|state| {
            if !self.current(state) {
                return;
            }
            change(state);
            if state.cancelling() && !state.dispatched {
                if let Some(target) = &state.attachment {
                    state.dispatched = true;
                    self.driver.dispatch((
                        target.clone(),
                        self.clone(),
                        state.deadline.expect("stop deadline"),
                    ));
                }
            }
        });
        self.wake();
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
        let _ = rx
            .wait_for(|s| !self.current(s) || s.deadline.is_some())
            .await;
    }

    pub(super) fn started(&self) -> bool {
        self.request.borrow().deadline.is_some()
    }

    async fn await_reservation<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::pin!(work);
        tokio::select! {
            biased;
            _ = self.requested() => {
                let deadline = self.request.borrow().deadline.expect("requested stop");
                deadline.wait(work).await?
            }
            result = &mut work => result,
        }
    }

    /// Admit a nonblocking send or authorization check under the stop latch.
    pub(crate) fn enqueue<T>(&self, send: impl FnOnce() -> T) -> Option<T> {
        let request = self.request.borrow();
        (self.current(&request) && request.deadline.is_none()).then(send)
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
            if !self.current(&request) || request.deadline.is_some() {
                return std::task::Poll::Ready(Err(PresentedFailure(request.reason()).into()));
            }
            GRANTED_POLL.sync_scope(request.scope, || work.as_mut().poll(cx))
        }))
        .await
    }

    /// No caller can obtain the execution grant without reserving and installing
    /// this stream's exact prepared UUID. Each write is polled under admission.
    pub(super) async fn submit_turn(
        &self,
        session: &Session,
        worker: &deepseek_code_core::services::session_worker::Worker,
        request: &deepseek_code_core::services::session_worker::Request,
        id: &str,
        admission: impl Drop,
    ) -> Result<Arc<Attachment>> {
        use deepseek_code_core::services::session_worker as ipc;
        let (generation, intent) = (worker.clone(), id.to_owned());
        off_thread(move || ipc::record_unattached_submit(&generation, &intent)).await?;
        let (stream, job) = self
            .submit(ipc::submit_for_attachment(worker, request))
            .await?;
        drop(admission);
        let target = Attachment::admit(session, &job, self).await?;
        self.arm(&target);
        let stream = self.submit(ipc::acknowledge_attachment(stream, id)).await?;
        self.grant(stream, id).await?;
        Ok(target)
    }

    async fn grant(
        &self,
        stream: deepseek_code_core::services::session_worker::LocalStream,
        id: &str,
    ) -> Result<()> {
        // Even an error from flush can mean the worker received all sixteen bytes.
        self.request.send_modify(|state| state.may_run = true);
        self.submit(deepseek_code_core::services::session_worker::grant_turn_start(stream, id))
            .await
    }

    pub(super) async fn finish_entry(
        &self,
        result: Result<Option<String>>,
        display: Option<&mut WorkerDisplay>,
        input: &mut Option<TerminalInput>,
        proposal: Option<Arc<deepseek_code_core::services::goal_proposals::Frontend>>,
    ) -> Result<Option<String>> {
        let may_run = self.request.borrow().may_run;
        if result.is_ok() || !may_run {
            self.release();
        }
        if self.started() {
            let target = self.request.borrow().attachment.clone();
            self.finish(target, display, input, proposal).await?;
            return Ok(None);
        }
        result
    }

    pub(super) async fn finish(
        &self,
        attachment: Option<Arc<Attachment>>,
        mut view: Option<&mut WorkerDisplay>,
        input: &mut Option<TerminalInput>,
        proposal: Option<Arc<deepseek_code_core::services::goal_proposals::Frontend>>,
    ) -> Result<()> {
        let first = self.request.borrow().clone();
        let deadline = first.deadline.expect("shutdown requested");
        if let Some(reader) = input.as_mut() {
            reader.abandon_answer();
        }
        let reason = first.reason();
        let target = attachment.clone();
        let output = view.as_ref().map(|v| v.drain(reason.clone(), move || {
            let Some(target) = target.filter(|_| first.cancelling()) else { return false };
            loop {
                if let Some(result) = target.settlement.borrow().as_ref() {
                    return matches!(result, Ok(Some(job)) if terminal(job) && job.status != "completed");
                }
                if Instant::now() >= deadline.cleanup_end() { return false; }
                std::thread::sleep(Duration::from_millis(10));
            }
        }));
        let detach = !self.request.borrow().cancelling();
        let release = off_thread(move || {
            if let Some(target) = attachment {
                target.log(&reason);
                if detach {
                    let _ =
                        jobs::detach(&target.root, &target.job.id, &target.job.parent_session_id);
                }
            }
            drop(proposal);
            Ok(())
        });
        let output = async {
            match output {
                Some(done) => done.await.ok().flatten().unwrap_or_default(),
                None => Vec::new(),
            }
        };
        let report_after_release = async {
            let _ = tokio::time::timeout_at(deadline.cleanup_end(), release).await;
            // Preserve the initial observation's order, then record settlement
            // even while terminal output is blocked. Later revisions wake the writer.
            self.request.send_modify(|s| s.final_log = true);
            self.wake();
        };
        let (actions, ()) = tokio::join!(
            tokio::time::timeout_at(deadline.cleanup_end(), output),
            report_after_release,
        );
        for action in actions
            .unwrap_or_default()
            .into_iter()
            .chain(view.as_mut().into_iter().flat_map(|v| v.pending_actions()))
        {
            restore(input, action);
        }
        let mut changes = self.request.subscribe();
        let settled = |s: &Request| {
            !s.cancelling()
                || s.attachment
                    .as_ref()
                    .is_none_or(|a| a.settlement.borrow().is_some())
        };
        if tokio::time::timeout_at(
            deadline.cleanup_end(),
            changes.wait_for(|s| settled(s) && s.proof() && s.reported()),
        )
        .await
        .is_err()
        {
            self.request
                .send_modify(|s| s.revision = s.revision.wrapping_add(1));
            self.wake();
            let _ = deadline
                .wait(changes.wait_for(|s| settled(s) && s.proof() && s.reported()))
                .await;
        }
        let state = self.request.borrow().clone();
        let diagnostic = state.diagnostic();
        if let Some(error) = &state.stdout {
            let error = anyhow::Error::new(error.clone());
            return Err(if state.cancelling() {
                error.context(diagnostic)
            } else {
                error
            });
        }
        if state.completed() && !state.terminate {
            return Ok(());
        }
        Err(PresentedFailure(diagnostic).into())
    }
}

pub(super) fn terminal(job: &jobs::Job) -> bool {
    job.finished_ms.is_some() && matches!(job.status.as_str(), "completed" | "failed" | "cancelled")
}

/// All control and off-thread cleanup retain the exact participants authorized
/// at admission, even if the observer exhausts its budget before an I/O returns.
pub(super) struct Attachment {
    root: PathBuf,
    selected: SessionDb,
    pub(super) job: jobs::Job,
    _participants: Box<dyn Send + Sync>,
    marker: Option<jobs::ForegroundCancelMarker>,
    visible: AtomicBool,
    terminal_job: std::sync::OnceLock<jobs::Job>,
    marker_error: std::sync::Mutex<Option<String>>,
    settlement: watch::Sender<Option<Result<Option<jobs::Job>, String>>>,
}

impl Attachment {
    fn open(
        root: PathBuf,
        selected: SessionDb,
        job: jobs::Job,
        reserve: bool,
    ) -> Result<Arc<Self>> {
        let participants = jobs::hold_attachment(&root, &job, &selected)?;
        let marker = (reserve && !terminal(&job))
            .then(|| jobs::ForegroundCancelMarker::reserve(&root, &job.id))
            .transpose()?;
        let terminal_job = std::sync::OnceLock::new();
        if terminal(&job) {
            let _ = terminal_job.set(job.clone());
        }
        Ok(Arc::new(Self {
            marker,
            visible: Default::default(),
            terminal_job,
            marker_error: Default::default(),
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
        anyhow::ensure!(
            shutdown.driver.pending.load(Ordering::Acquire) == 0,
            "Previous foreground cancellation is still using its reserved driver"
        );
        let root = session.paths.data_dir.clone();
        let selected = session.selected_session()?;
        let job = job.clone();
        let work = off_thread(move || Self::open(root, selected, job, true));
        shutdown.await_reservation(work).await
    }

    fn proved(&self) -> bool {
        self.visible.load(Ordering::Acquire) || self.terminal_job.get().is_some()
    }

    /// Pin the requested identity before the first fallible state read. A stop
    /// during resolution may finish authorization and cancel only this job.
    pub(super) async fn resolve(
        session: &Session,
        id: &str,
        shutdown: &Shutdown,
    ) -> Result<Arc<Self>> {
        let accepted = shutdown.request.send_if_modified(|state| {
            if state.deadline.is_some() || state.attachment.is_some() || state.resolving {
                return false;
            }
            state.resolving = true;
            true
        });
        anyhow::ensure!(accepted, "Foreground attachment is closed");
        loop {
            let root = session.paths.data_dir.clone();
            let binding = session.binding.clone();
            let (session_id, id) = (session.id.clone(), id.to_owned());
            let driver = shutdown.driver.clone();
            let work = off_thread(move || {
                let job = jobs::get(&root, &id)?;
                let parent = binding.selected_session(&session_id)?;
                anyhow::ensure!(
                    driver.pending.load(Ordering::Acquire) == 0,
                    "Previous cancellation driver is busy"
                );
                Self::open(root, parent, job, true)
            });
            match shutdown.await_reservation(work).await {
                Ok(target) => {
                    shutdown.arm(&target);
                    shutdown.request.send_modify(|state| state.may_run = true);
                    return Ok(target);
                }
                Err(error) => {
                    let mut retry = None;
                    shutdown.request.send_modify(|state| {
                        retry = state
                            .deadline
                            .filter(|d| state.cancelling() && Instant::now() < d.0);
                        state.resolving = retry.is_some();
                    });
                    let Some(end) = retry else { return Err(error) };
                    tokio::time::sleep_until(end.0.min(Instant::now() + Duration::from_millis(20)))
                        .await;
                }
            }
        }
    }

    fn publish_marker(&self, deadline: Deadline) {
        let Some(marker) = &self.marker else { return };
        while Instant::now() < deadline.0 && !self.proved() {
            match marker.publish() {
                Ok(()) => {
                    self.visible
                        .store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                Err(error) => *self.marker_error.lock().unwrap() = Some(error.to_string()),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn settle_cancel(
        &self,
        request: watch::Receiver<Request>,
        deadline: Deadline,
    ) -> Result<Option<jobs::Job>> {
        let mut cleanup = true;
        loop {
            let visible = self.visible.load(std::sync::atomic::Ordering::Acquire);
            if let Ok(job) = jobs::get(&self.root, &self.job.id) {
                if job.id == self.job.id && terminal(&job) {
                    let _ = self.terminal_job.set(job.clone());
                    if !request.borrow().terminate && job.session_id == job.parent_session_id {
                        if let Err(error) = jobs::acknowledge_foreground(
                            &self.root,
                            &job.id,
                            &job.parent_session_id,
                        ) {
                            self.log(&format!("Could not acknowledge finished task: {error:#}"));
                        }
                    }
                    return Ok(Some(job));
                }
            }
            if visible && cleanup {
                cleanup = false;
                self.after_marker(&self.job, deadline)?;
                let goal = request.borrow().pause_goal.clone();
                if let Some(goal) = goal {
                    deepseek_code_core::services::session_goals::pause(
                        &self.selected,
                        self.selected.id(),
                        &goal,
                        "New user input interrupted the retry delay",
                    )?;
                }
            }
            let remaining = deadline.0.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if !visible {
                    if let Some(error) = self.marker_error.lock().unwrap().as_ref() {
                        anyhow::bail!("Publishing cancel marker: {error}");
                    }
                }
                return Ok(None);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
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
        self.after_marker(&job, deadline)
    }

    fn after_marker(&self, job: &jobs::Job, deadline: Deadline) -> Result<()> {
        let execution =
            deepseek_code_core::services::session_worker::job_execution_session(&self.root, job)?;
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
            Attachment::open(root, selected, job, false)?.cancel(deadline)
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
    let attachment = Attachment::open(root, selected, job, false)?;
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
        let owner = Shutdown::new().unwrap();
        let view = owner.for_current_scope();
        owner.cancel("Ctrl+C");
        let first = owner.request.borrow().epoch;
        assert!(view.enqueue(|| ()).is_none());
        view.cancel("Ctrl+C");
        assert!(owner.admit_action(ActionOrigin::Explicit(first)).is_err());
        assert!(owner.started());
        let latest = owner.request.borrow().epoch;
        assert!(owner.admit_action(ActionOrigin::Explicit(latest)).is_ok());
        assert!(view.enqueue(|| ()).is_none());
        view.cancel("stale view");
        assert!(owner.enqueue(|| ()).is_some());
        owner.signal(Instant::now(), true);
        let terminal = owner.request.borrow().epoch;
        assert!(owner
            .admit_action(ActionOrigin::Explicit(terminal))
            .is_err());
        assert!(view.enqueue(|| ()).is_none());
    }

    #[test]
    fn action_admission_after_handled_stop() {
        let owner = Shutdown::new().unwrap();
        let explicit = [
            "prompt",
            "images",
            "alias",
            "skill",
            "/continue",
            "/tasks attach",
            "/restart",
            "/remote-control handoff",
            "/plan",
            "/goal",
            "/loop",
            "/btw",
            "/compact",
            "/fork",
            "/subtask",
            "/background",
            "/workflows run",
            "fresh remote",
            "voice",
            "MCP prompt",
            "SDK user",
        ];
        let automatic = [
            "startup/print",
            "initial prompt",
            "initial hook",
            "hook wake",
            "goal kickoff",
            "goal continuation",
            "restart request",
            "restart continuation",
            "reattach continuation",
            "queued draft/alias",
            "SDK queued frame",
            "SDK notification",
            "background notice",
            "scheduled/loop",
            "deferred remote",
            "title follow-up",
            "error resume",
        ];
        for (name, explicit) in explicit
            .map(|n| (n, true))
            .into_iter()
            .chain(automatic.map(|n| (n, false)))
        {
            for terminate in [false, true] {
                owner.request.send_replace(Request::default());
                let prior = owner.for_current_scope();
                owner.signal(Instant::now() - Duration::from_secs(6), terminate);
                let observed = owner.request.borrow().epoch;
                let origin = if explicit {
                    ActionOrigin::Explicit(observed)
                } else {
                    ActionOrigin::Automatic(0)
                };
                let expected = explicit && !terminate;
                assert_eq!(
                    owner.admit_action(origin).is_ok(),
                    expected,
                    "{name}, term={terminate}"
                );
                assert_eq!(owner.enqueue(|| ()).is_some(), expected, "{name}");
                assert!(prior.enqueue(|| ()).is_none(), "{name}");
                assert_eq!(
                    owner.request.borrow().deadline.is_none(),
                    expected,
                    "{name}"
                );
            }
        }
        owner.request.send_replace(Request {
            single: true,
            ..Request::default()
        });
        owner.signal(Instant::now(), false);
        let epoch = owner.request.borrow().epoch;
        assert!(owner.admit_action(ActionOrigin::Explicit(epoch)).is_err());
    }

    #[tokio::test]
    async fn full_grant_with_failed_flush_retains_execution_uncertainty() {
        use std::{
            io,
            pin::Pin,
            task::{Context, Poll},
        };
        use tokio::io::AsyncWrite;
        struct FailedFlush(Arc<std::sync::Mutex<Vec<u8>>>);
        impl AsyncWrite for FailedFlush {
            fn poll_write(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                bytes: &[u8],
            ) -> Poll<io::Result<usize>> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Poll::Ready(Ok(bytes.len()))
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        let owner = Shutdown::new().unwrap();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stream = tokio::io::join(tokio::io::empty(), FailedFlush(received.clone()));
        let id = uuid::Uuid::new_v4();
        let error = owner
            .grant(Box::new(stream), &id.to_string())
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(received.lock().unwrap().as_slice(), id.as_bytes());
        assert!(owner.request.borrow().may_run);
    }

    #[tokio::test]
    async fn stop_between_grant_bytes_revokes_the_remaining_write() {
        use deepseek_code_core::services::session_worker::grant_turn_start;
        use tokio::io::AsyncReadExt;
        for prefix in [1, 7, 15] {
            let owner = Shutdown::new().unwrap();
            let (stream, mut peer) = tokio::io::duplex(prefix);
            let id = uuid::Uuid::new_v4();
            let text = id.to_string();
            let mut bytes = vec![0; prefix];
            let grant = owner.submit(grant_turn_start(Box::new(stream), &text));
            tokio::pin!(grant);
            tokio::select! {
                biased;
                result = &mut grant => panic!("premature grant: {result:?}"),
                result = peer.read_exact(&mut bytes) => result.unwrap(),
            };
            assert_eq!(&bytes, &id.as_bytes()[..prefix]);
            owner.cancel("Ctrl+C");
            assert!(grant.await.is_err());
            let mut rest = Vec::new();
            peer.read_to_end(&mut rest).await.unwrap();
            assert!(rest.is_empty());
        }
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
