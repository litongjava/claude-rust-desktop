//! Compacts a long conversation while the prompt waits, shortly before the
//! provider drops its prompt cache. The summary request then still reads the
//! cached prefix, and the next turn does not resend the whole history uncached.
use crate::{session::Session, terminal::input::TerminalInput};
use anyhow::Result;
use deepseek_code_core::{native_engine::request_options, runtime::RuntimePaths};
use serde_json::Value;
use std::time::{Duration, Instant};

pub(crate) const KEY: &str = "idleCompaction";
/// Smaller conversations cost little to resend and keep their full detail.
const MIN_TOKENS: usize = 200_000;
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

fn min_tokens() -> usize {
    std::env::var(MIN_TOKENS_ENV)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(MIN_TOKENS)
}

/// Remembers the last attempt, so a failed or cancelled compaction waits for
/// another turn instead of repeating until the cache expires.
#[derive(Default)]
pub(crate) struct IdleCompaction {
    checked: Option<Instant>,
    attempted: Option<(String, i64)>,
}

impl IdleCompaction {
    /// The request whose cached prefix is about to expire, if the conversation
    /// is worth compacting now.
    pub async fn due(&mut self, session: &Session) -> Result<Option<i64>> {
        if self.checked.is_some_and(|at| at.elapsed() < CHECK_EVERY) {
            return Ok(None);
        }
        self.checked = Some(Instant::now());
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
        Ok((messages >= 2 && tokens >= min_tokens()).then_some(request.started_at_ms))
    }

    /// Runs after the prompt yielded. Text typed meanwhile returns to the draft.
    pub async fn run(
        &mut self,
        request: i64,
        session: &Session,
        input: &mut TerminalInput,
    ) -> Result<()> {
        self.attempted = Some((session.id.clone(), request));
        let watch = input.watch_cancel_keeping_text()?;
        let compacted = crate::repl::compact(&session.paths, session, "", "auto", watch).await?;
        crate::terminal::print_recorded_rows(&crate::compaction::compact_output(
            &compacted.report,
            crate::compaction::terminal_width(),
        ))?;
        crate::terminal::print_recorded(&format!("\n{}", notice(&session.paths)))?;
        Ok(())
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
