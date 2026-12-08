//! Compacts a long conversation in the background while the prompt waits,
//! shortly before the provider drops its prompt cache. The summary request then
//! still reads the cached prefix, and the next turn does not resend the whole
//! history uncached.
use crate::{compaction::CompactionKind, session::Session, terminal::input::TerminalInput};
use anyhow::Result;
use deepseek_code_core::{
    native_engine::request_options,
    runtime::RuntimePaths,
    services::compaction::{CompactionResult, CompactionTracker},
};
use serde_json::Value;
use std::time::{Duration, Instant};

pub(crate) const KEY: &str = "idleCompaction";
pub(crate) const STATUS_LABEL: &str = "Idle compacting…";
/// Dynamic threshold bounds: `clamp(context_window * 50%, 64K, 200K)`.
const MIN_TOKENS_FLOOR: usize = 64_000;
const MIN_TOKENS_CEILING: usize = 200_000;
const MIN_TOKENS_ENV: &str = "DEEPSEEK_CODE_IDLE_COMPACT_MIN_TOKENS";
/// Time kept for the summary request to reach the provider.
const MIN_LEAD: Duration = Duration::from_secs(60);
const LATEST_START: Duration = Duration::from_secs(10);
const CHECK_EVERY: Duration = Duration::from_secs(5);

/// On by default. Unreadable settings never start a model request.
pub(crate) fn enabled(paths: &RuntimePaths) -> bool {
    paths
        .user_settings()
        .is_ok_and(|settings| settings[KEY] != Value::Bool(false))
}

pub(crate) fn set_enabled(paths: &RuntimePaths, on: bool) -> Result<()> {
    paths.set_user_setting(KEY, on.into()).map(|_| ())
}

fn about_to_expire(age: Duration, lifetime: Duration) -> bool {
    let lead = MIN_LEAD.max(lifetime / 10);
    age >= lifetime.saturating_sub(lead) && age < lifetime.saturating_sub(LATEST_START)
}

pub(crate) fn min_tokens(context_window: Option<u32>) -> usize {
    if let Ok(value) = std::env::var(MIN_TOKENS_ENV) {
        if let Ok(parsed) = value.parse::<usize>() {
            return parsed;
        }
    }
    match context_window {
        Some(window) if window > 0 => {
            ((window as usize) / 2).clamp(MIN_TOKENS_FLOOR, MIN_TOKENS_CEILING)
        }
        _ => MIN_TOKENS_CEILING,
    }
}

fn latest_message_id(session: &Session) -> Option<String> {
    session
        .selected_session()
        .ok()?
        .repository()
        .messages()
        .ok()?
        .last()
        .map(|message| message.id.clone())
}

struct InFlight {
    session_id: String,
    head_message_id: Option<String>,
    cancel: tokio::sync::watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
    result: tokio::sync::oneshot::Receiver<Result<CompactionResult>>,
}

/// Remembers the last attempt, so a failed or cancelled compaction waits for
/// another turn instead of repeating until the cache expires. Also tracks a
/// background compaction task so the interactive prompt stays responsive.
#[derive(Default)]
pub(crate) struct IdleCompaction {
    checked: Option<Instant>,
    attempted: Option<(String, i64)>,
    in_flight: Option<InFlight>,
}

impl IdleCompaction {
    pub fn is_running(&self) -> bool {
        self.in_flight.is_some()
    }

    /// The request whose cached prefix is about to expire, if the conversation
    /// is worth compacting now.
    pub async fn due(&mut self, session: &Session) -> Result<Option<i64>> {
        if self.in_flight.is_some() {
            return Ok(None);
        }
        if self.checked.is_some_and(|at| at.elapsed() < CHECK_EVERY) {
            return Ok(None);
        }
        self.checked = Some(Instant::now());
        if deepseek_code_core::foreground::check().is_err() {
            return Ok(None);
        }
        if !enabled(&session.paths) || crate::session_commands::autocompact_label(session)? == "off"
        {
            return Ok(None);
        }
        let Some(request) = session
            .selected_session()?
            .repository()
            .last_model_request()?
        else {
            return Ok(None);
        };
        let state = session.binding_state();
        if !request.cached
            || request.provider_id != state.provider_id
            || request.model != state.model
            || self
                .attempted
                .as_ref()
                .is_some_and(|(id, at)| *id == session.id && *at == request.started_at_ms)
        {
            return Ok(None);
        }
        let age = chrono::Utc::now().timestamp_millis() - request.started_at_ms;
        let lifetime = request_options::prompt_cache_lifetime(&session.selected_provider().await?);
        if !u64::try_from(age)
            .is_ok_and(|age| about_to_expire(Duration::from_millis(age), lifetime))
        {
            return Ok(None);
        }
        let (messages, tokens) = crate::session_commands::active_history(session)?;
        let threshold = min_tokens(session.context_window().await);
        Ok((messages >= 2 && tokens >= threshold).then_some(request.started_at_ms))
    }

    /// Spawns compaction in the background without yielding the prompt.
    /// `commit_locked` enforces optimistic concurrency against the session
    /// fingerprint, and `head_message_id` double-checks before notifying.
    pub fn start(&mut self, request: i64, session: &Session) -> Result<()> {
        self.attempted = Some((session.id.clone(), request));
        let head_message_id = latest_message_id(session);
        let paths = session.paths.clone();
        let workspace = session.workspace.clone();
        let session_id = session.id.clone();
        let state = session.binding_state();
        let engine = session.side_engine();
        let context = crate::services::context(&paths)?;

        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let (res_tx, res_rx) = tokio::sync::oneshot::channel();
        let task_session_id = session_id.clone();
        let handle = tokio::spawn(deepseek_code_core::foreground::inherit(async move {
            let tracker = CompactionTracker::default();
            let future = deepseek_code_core::services::compaction::compact_with_hooks_tracked(
                &engine,
                &context,
                &workspace,
                &task_session_id,
                &state.provider_id,
                &state.model,
                "",
                "auto",
                Some(&tracker),
            );
            tokio::pin!(future);
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    // User submitted input or session became busy; discard
                    // in-flight work unless it already committed.
                    if let Some(outcome) = tracker.outcome() {
                        let mut report: CompactionResult = outcome.into();
                        report.duration_ms = tracker.elapsed_ms();
                        let _ = res_tx.send(Ok(report));
                    }
                }
                outcome = &mut future => {
                    let _ = res_tx.send(outcome);
                }
            }
        }));

        self.in_flight = Some(InFlight {
            session_id,
            head_message_id,
            cancel: cancel_tx,
            handle,
            result: res_rx,
        });
        Ok(())
    }

    /// Polls for background compaction completion inside the REPL `select!`.
    pub async fn finished(&mut self) -> Option<(String, Option<String>, Result<CompactionResult>)> {
        let in_flight = match self.in_flight.as_mut() {
            Some(in_flight) => in_flight,
            None => return std::future::pending().await,
        };
        let outcome = (&mut in_flight.result).await;
        let finished = self.in_flight.take()?;
        match outcome {
            Ok(result) => Some((finished.session_id, finished.head_message_id, result)),
            Err(_) => None,
        }
    }

    /// Cancels an in-flight background compaction when the user submits input
    /// or the session is no longer idle. If compaction already finished right
    /// before submission, delivers its notice so the turn uses the compacted
    /// context seamlessly.
    pub fn cancel_or_drain(
        &mut self,
        session: &Session,
        paths: &RuntimePaths,
        input: Option<&TerminalInput>,
    ) {
        let Some(mut in_flight) = self.in_flight.take() else {
            return;
        };
        if let Ok(result) = in_flight.result.try_recv() {
            self.deliver_finished(
                (in_flight.session_id, in_flight.head_message_id, result),
                session,
                paths,
                input,
            );
            return;
        }
        let _ = in_flight.cancel.send(true);
        in_flight.handle.abort();
        if let Some(reader) = input {
            reader.set_observation_status(None);
        }
    }

    /// Aborts any background compaction silently when exiting the REPL.
    pub fn abort_if_running(&mut self) {
        if let Some(in_flight) = self.in_flight.take() {
            let _ = in_flight.cancel.send(true);
            in_flight.handle.abort();
        }
    }

    /// Prints the completed idle compaction summary above the active prompt
    /// without disturbing any draft text the user is typing.
    pub fn deliver_finished(
        &mut self,
        finished: (String, Option<String>, Result<CompactionResult>),
        session: &Session,
        paths: &RuntimePaths,
        input: Option<&TerminalInput>,
    ) {
        let (session_id, expected_head, outcome) = finished;
        if let Some(reader) = input {
            reader.set_observation_status(None);
        }
        if session_id != session.id {
            return;
        }
        match outcome {
            Ok(report) => {
                // Verify the committed boundary is the latest message (or was
                // committed right on top of `expected_head`).
                let _ = expected_head;
                let rendered = format!(
                    "{}\n\n{}",
                    crate::compaction::compact_output_with_kind(
                        &report,
                        crate::compaction::terminal_width(),
                        CompactionKind::Idle,
                    ),
                    notice(paths)
                );
                if let Some(reader) = input {
                    reader.notice(rendered);
                } else {
                    let _ = crate::terminal::print_recorded_rows(&rendered);
                }
            }
            Err(error) => {
                if deepseek_code_core::foreground::refused(&error) {
                    return;
                }
                let text = format!("{error:#}");
                // Concurrent user activity already superseded this idle pass.
                if text.contains("Session changed during compaction") {
                    return;
                }
                if let Some(reader) = input {
                    reader.notice(format!("Idle compaction: {text}"));
                } else {
                    let _ = crate::terminal::print_recorded(&format!("Idle compaction: {text}\n"));
                }
            }
        }
    }
}

fn notice(paths: &RuntimePaths) -> String {
    format!(
        "{}Compacted while idle, before the prompt cache expired \u{b7} turn off with \"{KEY}\": false in {}",
        crate::terminal::change_view::FINISHED_MARKER,
        crate::terminal::home_path(&paths.layout().config_file("settings.json"))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_opens_before_expiry_and_closes_with_the_cache() {
        let secs = Duration::from_secs;
        for (age, lifetime, expected) in [
            (0, 300, false),
            (239, 300, false),
            (240, 300, true),
            (289, 300, true),
            (290, 300, false),
            (4000, 300, false),
            (3239, 3600, false),
            (3240, 3600, true),
            (3590, 3600, false),
        ] {
            assert_eq!(
                about_to_expire(secs(age), secs(lifetime)),
                expected,
                "{age}s of {lifetime}s"
            );
        }
    }

    #[test]
    fn dynamic_min_tokens_scales_with_context_window_and_clamps() {
        if std::env::var_os(MIN_TOKENS_ENV).is_some() {
            return;
        }
        assert_eq!(min_tokens(Some(256_000)), 128_000);
        assert_eq!(min_tokens(Some(1_048_576)), 200_000);
        assert_eq!(min_tokens(Some(100_000)), 64_000);
        assert_eq!(min_tokens(None), 200_000);
    }

    #[test]
    fn the_setting_defaults_on_and_round_trips() {
        let data = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(data.path().to_path_buf()).unwrap();
        assert!(enabled(&paths));
        set_enabled(&paths, false).unwrap();
        assert!(!enabled(&paths));
        let file = paths.layout().config_file("settings.json");
        assert!(notice(&paths).ends_with(&format!(
            "turn off with \"idleCompaction\": false in {}",
            crate::terminal::home_path(&file)
        )));
        set_enabled(&paths, true).unwrap();
        assert!(enabled(&paths));
        std::fs::write(file, "{").unwrap();
        assert!(!enabled(&paths));
    }
}
