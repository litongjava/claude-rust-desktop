//! The foreground view and every terminal write belong to one output thread.
use super::{render, render_text, result_text, Action, Shutdown, TurnDisplay};
use crate::terminal::live::LiveControls;
use anyhow::{Context, Result};
use serde_json::Value;
use std::sync::mpsc;
use tokio::sync::{mpsc::UnboundedReceiver, oneshot};

type Work = Box<dyn FnOnce(&mut Option<TurnDisplay>) + Send>;

pub(super) struct WorkerDisplay {
    shutdown: Shutdown,
    output: mpsc::Sender<Work>,
    pub(super) live: Option<LiveControls>,
    actions: Option<UnboundedReceiver<Action>>,
}

impl WorkerDisplay {
    pub(super) async fn start(
        shutdown: &Shutdown,
        open: impl FnOnce() -> Result<TurnDisplay> + Send + 'static,
    ) -> Result<Self> {
        let (output, queue) = mpsc::channel::<Work>();
        let (ready, opened) = oneshot::channel();
        let stop = shutdown.clone();
        std::thread::Builder::new()
            .name("worker-view".into())
            .spawn(move || {
                crate::terminal_output::observe_stdout_on_this_thread(move |e| {
                    stop.stdout_failed(e)
                });
                let mut view = match open() {
                    Ok(view) => view,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let controls = view.live.as_ref().map(|live| live.controls.clone());
                let actions = view.live.as_mut().map(|live| {
                    std::mem::replace(&mut live.actions, tokio::sync::mpsc::unbounded_channel().1)
                });
                if ready.send(Ok((controls, actions))).is_err() {
                    return;
                }
                let mut view = Some(view);
                for work in queue {
                    work(&mut view);
                }
            })?;
        let (live, actions) = opened
            .await
            .context("Worker output stopped during startup")??;
        Ok(Self {
            shutdown: shutdown.clone(),
            output,
            live,
            actions,
        })
    }

    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Option<TurnDisplay>) -> T + Send + 'static,
    ) -> oneshot::Receiver<T> {
        let (send, receive) = oneshot::channel();
        let _ = self.output.send(Box::new(move |view| {
            let _ = send.send(work(view));
        }));
        receive
    }

    pub(super) fn dispatch<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<oneshot::Receiver<T>> {
        self.shutdown
            .enqueue(|| self.run(move |_| work()))
            .context("Worker observation stopped")
    }

    pub(super) fn update(&self, work: impl FnOnce(&mut TurnDisplay) + Send + 'static) {
        self.shutdown.enqueue(|| {
            let _ = self.output.send(Box::new(move |view| {
                if let Some(view) = view {
                    work(view);
                }
            }));
        });
    }

    pub(super) fn notice(&self, text: &str) {
        let text = text.to_owned();
        self.update(move |view| view.notice(&text));
    }

    pub(super) fn hook_progress(&self, id: &str, message: Option<&str>) {
        let id = id.to_owned();
        let message = message.map(str::to_owned);
        self.update(move |view| view.hook_progress(&id, message.as_deref()));
    }

    pub(super) fn inspection(&self, command: &str, text: &str) {
        let command = command.to_owned();
        let text = text.to_owned();
        self.update(move |view| view.inspection(&command, &text));
    }

    pub(super) async fn action(&mut self) -> Option<Action> {
        match &mut self.actions {
            Some(actions) => actions.recv().await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn pending_actions(&mut self) -> Vec<Action> {
        let mut pending = Vec::new();
        if let Some(actions) = &mut self.actions {
            while let Ok(action) = actions.try_recv() {
                pending.push(action);
            }
        }
        pending
    }

    pub(super) async fn events(&self, events: Vec<Value>, streamed: &mut bool) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut streaming = *streamed;
        let render_batch = move |view: &mut Option<TurnDisplay>| {
            let view = view.as_mut().context("Worker view already finished")?;
            for event in &events {
                if event["type"] == "text" {
                    streaming = true;
                } else if event["type"] == "result" {
                    if let Some(text) = result_text(event, streaming) {
                        render_text(view, text)?;
                    }
                    streaming = false;
                }
                render(view, event)?;
            }
            Ok::<_, anyhow::Error>(streaming)
        };
        *streamed = self
            .shutdown
            .enqueue(|| self.run(render_batch))
            .context("Worker observation stopped")?
            .await
            .context("Worker output stopped")??;
        Ok(())
    }

    pub(super) fn drain(
        &self,
        reason: String,
        interrupted: impl FnOnce() -> bool + Send + 'static,
    ) -> oneshot::Receiver<Option<Vec<Action>>> {
        self.finalize(move |view| {
            // A pending tool row can gain a durable result while the worker cancels.
            // Only the output thread waits for the deadline-bounded settlement.
            if view.has_pending_calls() {
                if interrupted() {
                    view.finish_interrupted_calls();
                } else {
                    view.detach_pending();
                }
            }
            if !view.is_live() {
                view.notice(&reason);
            }
            view.finish(Some(&reason))
        })
    }

    pub(super) fn finish_with<T: Send + 'static>(
        &self,
        finish: impl FnOnce(&mut TurnDisplay) -> T + Send + 'static,
    ) -> Result<oneshot::Receiver<Option<T>>> {
        self.shutdown
            .enqueue(|| self.finalize(finish))
            .context("Worker observation stopped")
    }

    fn finalize<T: Send + 'static>(
        &self,
        finish: impl FnOnce(&mut TurnDisplay) -> T + Send + 'static,
    ) -> oneshot::Receiver<Option<T>> {
        // A stop can interrupt a normal finalization. The queue barrier waits
        // for that work without finishing the same terminal twice.
        self.run(move |slot| slot.take().map(|mut view| finish(&mut view)))
    }
}
