//! Per-`context_token` outbound quota ledger (10 messages per reply window).
//!
//! WeChat iLink enforces a hard limit of 10 outbound sends per `context_token`
//! window; the 11th send is refused with `ret=-2 errmsg=prepare failed`.
//! Changing `context_token` (when the user sends a new message) resets the counter.

use crate::channels::wechat::constants::{QUOTA_PER_TOKEN, QUOTA_WARN_AT};
use crate::state::ImStateStore;
use crate::ImResult;
use std::sync::Arc;

pub fn quota_warning_text() -> &'static str {
    crate::i18n::t(
        "⚠️ This WeChat reply window is almost used up; send any message to refresh it.",
        "⚠️ 当前微信回复窗口即将用尽（剩余额度不足），请回复任意消息以刷新窗口。",
    )
}

pub struct QuotaLedger {
    state: Arc<ImStateStore>,
}

impl QuotaLedger {
    pub fn new(state: Arc<ImStateStore>) -> Self {
        Self { state }
    }

    /// Update the active `context_token` for a conversation, resetting the counter
    /// if the token changed.
    pub async fn observe_token(&self, conv_key: &str, token: &str) -> ImResult<()> {
        self.state
            .update(|s| {
                let entry = s.quotas.entry(conv_key.to_string()).or_default();
                if entry.token.as_deref() != Some(token) {
                    entry.token = Some(token.to_string());
                    entry.used = 0;
                    entry.warned = false;
                }
            })
            .await
    }

    /// Record one outbound send. Returns `true` if the caller should immediately
    /// send [`quota_warning_text`] (at slot 8, once per token window).
    pub async fn record_send(&self, conv_key: &str) -> ImResult<bool> {
        self.state
            .update(|s| {
                let entry = s.quotas.entry(conv_key.to_string()).or_default();
                entry.used = entry.used.saturating_add(1);
                if entry.used >= QUOTA_WARN_AT && !entry.warned {
                    entry.warned = true;
                    true
                } else {
                    false
                }
            })
            .await
    }

    /// Check whether the current window has already reached [`QUOTA_PER_TOKEN`].
    pub async fn is_exhausted(&self, conv_key: &str) -> bool {
        self.state
            .read(|s| {
                s.quotas
                    .get(conv_key)
                    .map(|e| e.used >= QUOTA_PER_TOKEN)
                    .unwrap_or(false)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn warns_at_8_and_resets_on_new_token() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ImStateStore::open(dir.path().join("s.json")).unwrap());
        let ledger = QuotaLedger::new(store);

        ledger.observe_token("k", "tok1").await.unwrap();
        for i in 1..=7 {
            assert!(!ledger.record_send("k").await.unwrap(), "slot {i}");
        }
        assert!(ledger.record_send("k").await.unwrap(), "slot 8 should warn");
        assert!(!ledger.record_send("k").await.unwrap(), "slot 9 no repeat");
        assert!(!ledger.is_exhausted("k").await);
        ledger.record_send("k").await.unwrap();
        assert!(ledger.is_exhausted("k").await);

        // New token resets counter
        ledger.observe_token("k", "tok2").await.unwrap();
        assert!(!ledger.is_exhausted("k").await);
    }
}
