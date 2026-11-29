//! Compaction has no assistant segment of its own. Attach its numeric metrics
//! to the existing history row and keep its HTTP request ID for recording.
use super::{provider_manager::ResolvedProvider, request_options::RequestOptions};
use crate::db::session_store::SessionDb;
use anyhow::Result;
use serde_json::{json, Value};

#[derive(Clone)]
pub(crate) struct MetricsStore(pub SessionDb);

impl std::fmt::Debug for MetricsStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MetricsStore").field(&self.0.id()).finish()
    }
}

pub(crate) struct CompactionMetrics {
    store: SessionDb,
    snapshot: Value,
    message: String,
}

impl CompactionMetrics {
    pub(crate) fn start(
        options: &mut RequestOptions,
        provider: &ResolvedProvider,
        api: &str,
    ) -> Result<Option<Self>> {
        let Some(store) = &options.compaction_metrics else {
            return Ok(None);
        };
        let id = uuid::Uuid::new_v4().to_string();
        options.model_request_id = Some(id.clone());
        let snapshot = json!({
            "id":id, "providerId":provider.provider.id, "model":provider.model.id,
            "apiFormat":api, "startedAt":chrono::Utc::now().timestamp_millis(), "status":"started"
        });
        let metadata = json!({
            "kind": "compaction",
            "stage": options.compaction_stage,
            "label": options.compaction_label,
        });
        let message = store
            .0
            .write(|w| w.start_compaction_metrics(&snapshot, &metadata))?;
        Ok(message.map(|message| Self {
            store: store.0.clone(),
            snapshot,
            message,
        }))
    }

    pub(crate) fn observe_usage(&mut self, usage: &Value) {
        let (raw, tokens) = crate::request_usage::RequestTokens::from_report(
            self.snapshot["apiFormat"].as_str().unwrap_or_default(),
            usage,
        );
        self.record(raw, tokens);
    }

    pub(crate) fn record(&mut self, raw: &Value, tokens: crate::request_usage::RequestTokens) {
        let snapshot = &mut self.snapshot;
        snapshot["reasoningTokens"] = json!(tokens.reasoning);
        snapshot["contentTokens"] = json!(tokens.content);
        snapshot["normalizedUsage"] = json!(tokens);
        snapshot["inputTokens"] = json!(tokens.input_including_cache());
        snapshot["cacheReadTokens"] = json!(tokens.cache_read);
        snapshot["cacheWriteTokens"] = json!(tokens.cache_write);
        snapshot["outputTokens"] = json!(tokens.output);
        snapshot["totalTokens"] = json!(tokens.total());
        snapshot["usage"] = raw.clone();
    }

    pub(crate) fn finish(mut self, reason: &str, status: &str) -> Result<()> {
        self.snapshot["status"] = json!(status);
        self.snapshot["finishReason"] = json!(reason);
        self.snapshot["endedAt"] = json!(chrono::Utc::now().timestamp_millis());
        self.store
            .write(|w| w.finish_compaction_metrics(&self.message, &self.snapshot))
    }
}

impl Drop for CompactionMetrics {
    fn drop(&mut self) {
        // Cancellation or transport failure can end the operation before a
        // provider reports usage. Leave both counters nullable.
        if self.snapshot["status"] == "started" {
            self.snapshot["status"] = json!("incomplete");
            self.snapshot["endedAt"] = json!(chrono::Utc::now().timestamp_millis());
            if let Err(error) = self
                .store
                .write(|w| w.finish_compaction_metrics(&self.message, &self.snapshot))
            {
                tracing::warn!(%error, "Could not finalize compaction request metrics");
            }
        }
    }
}
