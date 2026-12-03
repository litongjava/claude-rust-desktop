//! Persist the complete opaque Responses compact window without converting it to text.
use super::*;
use crate::native_engine::{
    openai_client::OpenAIMessage,
    provider_manager::{ApiFormat, ResolvedProvider},
    provider_runtime,
};
use rusqlite::OptionalExtension;
use std::{
    collections::HashSet,
    sync::{Mutex, OnceLock},
    time::Duration,
};

fn unsupported_compact_endpoints() -> &'static Mutex<HashSet<String>> {
    static ENDPOINTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ENDPOINTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_compact_endpoint_unsupported(url: &str) -> bool {
    unsupported_compact_endpoints()
        .lock()
        .is_ok_and(|set| set.contains(url))
}

fn mark_compact_endpoint_unsupported(url: &str) {
    if let Ok(mut set) = unsupported_compact_endpoints().lock() {
        set.insert(url.to_owned());
    }
}

pub(crate) fn key(message: &str) -> String {
    format!("compaction.native.{message}")
}

pub(crate) fn load(conn: &rusqlite::Connection, message: &str) -> Result<Option<Value>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM deepseek_code_peripheral_settings WHERE key=?1",
            [key(message)],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(crate) fn supports(provider: &ResolvedProvider) -> bool {
    let eligible = provider
        .model
        .id
        .rsplit('/')
        .next()
        .is_some_and(|id| id.starts_with("gpt-") || id.starts_with("chatgpt-"))
        && compact_transport(provider);
    if !eligible {
        return false;
    }
    if let Ok((url, _)) = provider_runtime::compact_endpoint(provider) {
        if is_compact_endpoint_unsupported(url.as_str()) {
            return false;
        }
    }
    true
}

fn compact_transport(provider: &ResolvedProvider) -> bool {
    matches!(provider.provider.api_format, ApiFormat::OpenAI)
        && provider.provider.builtin_id.is_some()
        && provider_runtime::resolved_transport(provider).is_ok_and(|(protocol, _)| {
            matches!(protocol, "openai-responses" | "openai-codex-responses")
        })
}

pub(crate) fn matches_provider(native: &Value, provider: &ResolvedProvider) -> bool {
    compact_transport(provider)
        && native["provider"] == provider.provider.id
        && native["base_url"] == provider.provider.base_url.trim_end_matches('/')
        && native["model"] == provider.model.id
}

pub(crate) fn has_foreign_window(messages: &[Value], provider: &ResolvedProvider) -> bool {
    messages.iter().any(|message| {
        message
            .get("provider_content")
            .filter(|value| value["compaction"] == true)
            .is_some_and(|native| !matches_provider(native, provider))
    })
}

pub(crate) fn validate_history(messages: &[Value], provider: &ResolvedProvider) -> Result<()> {
    if has_foreign_window(messages, provider) {
        anyhow::bail!(
            "This session contains an opaque Responses compact window for another provider/model. Switch back to its original provider/model or branch from before compaction; the original transcript is retained."
        );
    }
    Ok(())
}

/// Only the native endpoint is being replaced. Authentication, billing, local
/// validation and storage errors must keep their original disposition.
pub(crate) async fn with_summary_fallback<T>(
    native: Result<T>,
    summary: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    use crate::performance::{find_failure, ErrorClass};
    let error = match native {
        Ok(result) => return Ok(result),
        Err(error) => error,
    };
    let eligible = find_failure(&error).is_some_and(|failure| {
        matches!(
            failure.class(),
            ErrorClass::Transient | ErrorClass::RateLimit
        ) || matches!(failure.status(), Some(400 | 404 | 405 | 413))
    });
    if !eligible {
        return Err(error);
    }
    tracing::info!(%error, "Trying summary compaction on the same provider");
    summary.await.map_err(|summary| {
        let reason = |error: &anyhow::Error| match find_failure(error).and_then(|f| f.status()) {
            Some(status) => format!("HTTP {status}"),
            None => format!("{error:#}"),
        };
        let message = format!(
            "Native compaction failed ({}); summary compaction failed ({})",
            reason(&error),
            reason(&summary)
        );
        summary.context(message)
    })
}

pub(crate) async fn generate(
    history: &[Value],
    id: &str,
    provider: &ResolvedProvider,
    instructions: &str,
    root: Option<&std::path::Path>,
    options: crate::native_engine::request_options::RequestOptions,
) -> Result<GeneratedSummary> {
    use serde::Deserialize;
    let messages = history
        .iter()
        .filter(|row| row["origin"] != "memory_change")
        .map(OpenAIMessage::deserialize)
        .collect::<serde_json::Result<Vec<_>>>()?;
    generate_messages_with_options(
        provider,
        options.compaction("native"),
        messages,
        instructions,
        Some(id),
        root,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn generate_messages(
    provider: &ResolvedProvider,
    session: Option<&str>,
    messages: Vec<OpenAIMessage>,
    instructions: &str,
) -> Result<GeneratedSummary> {
    generate_messages_with_options(
        provider,
        crate::native_engine::request_options::RequestOptions::for_session(session)
            .compaction("native"),
        messages,
        instructions,
        session,
        None,
    )
    .await
}

pub(crate) async fn generate_messages_with_options(
    provider: &ResolvedProvider,
    options: crate::native_engine::request_options::RequestOptions,
    messages: Vec<OpenAIMessage>,
    instructions: &str,
    session: Option<&str>,
    root: Option<&std::path::Path>,
) -> Result<GeneratedSummary> {
    let provider = &provider.current()?;
    let previous_window = messages
        .iter()
        .filter_map(|m| m.provider_content.as_ref())
        .find(|v| v["compaction"] == true)
        .cloned();
    let body = provider_runtime::compaction_request(provider, messages, instructions, session)?;
    let (url, headers) = provider_runtime::compact_endpoint(provider)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut options = options;
    let mut metrics = crate::native_engine::compaction_metrics::CompactionMetrics::start(
        &mut options,
        provider,
        "openai-responses-compact",
    )?;
    let identity = crate::native_engine::request_identity::RequestIdentity::for_explicit(
        provider,
        "compaction",
        session,
        options
            .recording
            .as_ref()
            .and_then(|context| context.parent_session_id.as_deref()),
        options.model_request_id.as_deref(),
    );
    let url_key = url.as_str().to_owned();
    let request = client
        .post(url)
        .headers(headers)
        .headers(options.headers(provider)?)
        .headers(identity.headers())
        .json(&body);
    // Use a single fast attempt on `/responses/compact` so 404/405/503
    // immediately fall back to prompt-based summary compaction instead of
    // hammering an unsupported or degraded compact endpoint.
    let budget = crate::performance::AttemptBudget::new(1);
    let bytes = crate::performance::retry_with_backoff_budget(
        || async {
            let attempt = request
                .try_clone()
                .context("Cannot replay native compaction request")?;
            let response = crate::native_engine::request_recording::send(
                attempt,
                &options,
                provider,
                "openai-responses-compact",
                false,
            )
            .await?;
            let status = response.status().as_u16();
            if matches!(status, 404 | 405) {
                mark_compact_endpoint_unsupported(&url_key);
            }
            let mut response = crate::performance::checked_response(response).await?;
            const LIMIT: usize = 32 * 1024 * 1024;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(
                    bytes.len() + chunk.len() <= LIMIT,
                    "Native compaction response exceeds 32 MiB"
                );
                bytes.extend_from_slice(&chunk);
            }
            Ok(bytes)
        },
        &budget,
    )
    .await
    .context("Native compaction gateway request failed")?;
    let result: Value = serde_json::from_slice(&bytes).context("Invalid native compaction JSON")?;
    if let Some(metrics) = &mut metrics {
        metrics.observe_usage(&result["usage"]);
    }
    ensure!(
        result["object"] == "response.compaction",
        "Gateway did not return a native response.compaction result"
    );
    let items = result["output"]
        .as_array()
        .context("Native compaction output must be an array")?;
    ensure!(
        items.iter().any(|v| v["type"] == "compaction"
            && v["encrypted_content"]
                .as_str()
                .is_some_and(|s| !s.is_empty())),
        "Native compaction output has no encrypted compaction item"
    );
    let mut native = json!({"api":"openai-responses","compaction":true,"items":items,"usage":result["usage"],
            "provider":provider.provider.id,"base_url":provider.provider.base_url.trim_end_matches('/'),"model":provider.model.id});
    crate::native_engine::tool_loop::seal_native_window(
        &mut native,
        root,
        session.unwrap_or_default(),
    );
    if let Some(metrics) = metrics {
        metrics.finish("compact", "completed")?;
    }
    let context_tokens_before = result["usage"]["input_tokens"].as_u64().or_else(|| {
        crate::native_engine::request_context::ContextUsage::with_native_window(
            "openai-responses",
            &body,
            None,
            0,
            previous_window.as_ref(),
        )
        .estimated_input_tokens
    });
    Ok(GeneratedSummary {
        text: "Native Responses compaction completed. The encrypted context is saved and will be restored for this provider/model. Earlier messages remain in session history.".into(),
        context_tokens_before,
        native: Some(native),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_compaction_commit_is_atomic_and_rejects_changed_history() {
        for conflict in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let paths = crate::runtime::RuntimePaths::new(temp.path().join("data")).unwrap();
            let store = crate::runtime::SessionStore::new(paths.open_database().unwrap());
            let id = store.create(temp.path(), "model", "provider").unwrap();
            store.append(&id, "user", "Task").unwrap();
            store.append(&id, "assistant", "Pending").unwrap();
            let prepared = prepare(&store.db, &id).unwrap();
            if conflict {
                store.append(&id, "user", "New instruction").unwrap();
            } else {
                store.db.fixture_shard(&id, |conn| conn.execute_batch("CREATE TRIGGER fail_native BEFORE UPDATE ON deepseek_code_compaction_state BEGIN SELECT RAISE(ABORT, 'failure'); END;")).unwrap().unwrap();
            }
            let before = store.history(&id).unwrap();
            let summary = GeneratedSummary {
                context_tokens_before: None,
                text: "Native context".into(),
                native: Some(json!({"items":[{"type":"compaction","encrypted_content":"opaque"}]})),
            };
            assert!(commit_with_context(&store.db, prepared, &summary, None).is_err());
            assert_eq!(store.history(&id).unwrap(), before);
            let count = store
                .db
                .fixture_shard(&id, |conn| {
                    conn.query_row("SELECT COUNT(*) FROM deepseek_code_native_boundaries", [], |r| {
                        r.get::<_, i64>(0)
                    })
                })
                .unwrap()
                .unwrap();
            assert_eq!(count, 0);
        }
    }
}
