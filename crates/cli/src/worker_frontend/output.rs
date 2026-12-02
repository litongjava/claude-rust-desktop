//! A blocked terminal write or renderer join must not hold the observation task.
use super::{render, render_text, result_text, Action, Shutdown, TurnDisplay};
use anyhow::{Context, Result};
use serde_json::Value;
use std::ops::{Deref, DerefMut};
use std::sync::mpsc;
use tokio::sync::oneshot;

type Batch = (TurnDisplay, bool, Result<()>);
type Work = Box<dyn FnOnce() + Send>;

pub(super) struct WorkerDisplay {
    view: Option<TurnDisplay>,
    output: mpsc::Sender<Work>,
    pending: Option<oneshot::Receiver<Batch>>,
}

impl WorkerDisplay {
    pub(super) fn new(display: TurnDisplay) -> Result<Self> {
        let (output, queue) = mpsc::channel::<Work>();
        // Unlike a blocking-pool job, a stalled OS write does not keep the
        // Tokio runtime alive when this frontend exits.
        std::thread::Builder::new()
            .name("worker-view".into())
            .spawn(move || {
                for work in queue {
                    work();
                }
            })?;
        Ok(Self {
            view: Some(display),
            output,
            pending: None,
        })
    }

    pub(super) fn dispatch<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> oneshot::Receiver<T> {
        let (send, receive) = oneshot::channel();
        let _ = self.output.send(Box::new(move || {
            let _ = send.send(work());
        }));
        receive
    }

    pub(super) async fn events(
        &mut self,
        events: Vec<Value>,
        streamed: &mut bool,
        shutdown: Shutdown,
    ) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut view = self.view.take().expect("observation owns the display");
        let mut streaming = *streamed;
        self.pending = Some(self.dispatch(move || {
            let result = events.iter().try_for_each(|event| {
                if event["type"] == "text" {
                    streaming = true;
                } else if event["type"] == "result" {
                    if let Some(text) = result_text(event, streaming) {
                        render_text(&mut view, text)?;
                    }
                    streaming = false;
                }
                render(&mut view, event)
            });
            if let Err(error) = &result {
                if let Some(failure) =
                    error.downcast_ref::<crate::terminal_output::StdoutWriteFailed>()
                {
                    shutdown.stdout_failed(failure.clone());
                }
            }
            (view, streaming, result)
        }));
        let (view, streaming, result) = self
            .pending
            .as_mut()
            .unwrap()
            .await
            .context("Worker output stopped")?;
        self.pending = None;
        self.view = Some(view);
        *streamed = streaming;
        result
    }

    pub(super) fn drain(
        &mut self,
        footer: Option<String>,
        notice: Option<String>,
    ) -> oneshot::Receiver<Option<(TurnDisplay, Vec<Action>)>> {
        self.finish_with(move |view| {
            view.map(|mut view| {
                if !view.is_live() {
                    if let Some(message) = notice {
                        view.notice(&message);
                    }
                }
                let actions = view.finish(footer.as_deref());
                (view, actions)
            })
        })
    }

    pub(super) fn finish_with<T: Send + 'static>(
        &mut self,
        finish: impl FnOnce(Option<TurnDisplay>) -> T + Send + 'static,
    ) -> oneshot::Receiver<T> {
        let view = self.view.take();
        let pending = self.pending.take();
        // The earlier batch has sent its view by the time the queue reaches
        // this barrier, even if the observing future was interrupted.
        self.dispatch(move || {
            finish(view.or_else(|| pending?.blocking_recv().ok().map(|batch| batch.0)))
        })
    }

    pub(super) fn restore(&mut self, view: TurnDisplay) {
        self.view = Some(view);
    }
}

impl Deref for WorkerDisplay {
    type Target = TurnDisplay;
    fn deref(&self) -> &Self::Target {
        self.view.as_ref().expect("observation owns the display")
    }
}
impl DerefMut for WorkerDisplay {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.view.as_mut().expect("observation owns the display")
    }
}
