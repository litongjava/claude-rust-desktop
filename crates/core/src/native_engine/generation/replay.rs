//! Recovery keeps normalized visual content beside the text span of its source row.
use super::{output_budget, summarize_history, RecoveryContext, Summarizer};
use crate::native_engine::{
    anthropic_client::{AnthropicClient, AnthropicMessage},
    followup::WireRequest,
    openai_client::OpenAIClient,
    provider_manager::{ApiFormat, ResolvedProvider},
    request_context::ContextUsage,
    token_counter::TokenCounter,
    tool_loop::multimodal,
};
use crate::services::compaction::checkpoint::Checkpoint;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::ops::Range;
use std::sync::Arc;

pub(super) struct MediaRow {
    span: Range<usize>,
    wire: WireRequest,
}

pub(super) struct Replay<'a> {
    pub wire: WireRequest,
    pub focus: &'a str,
    pub has_main_turn: bool,
    pub source_tokens: u64,
    pub previous_window: Option<Value>,
    pub media: Vec<MediaRow>,
}

pub(in crate::native_engine) async fn summarize_replay(
    provider: ResolvedProvider,
    system: &str,
    rows: Vec<Value>,
    focus: &str,
    has_main_turn: bool,
    wire: WireRequest,
    window: Option<WireRequest>,
    previous_window: Option<Value>,
    checkpoint: &mut Checkpoint<'_>,
) -> Result<crate::services::compaction::GeneratedSummary> {
    // A cold import or oversized history must still be recoverable from before
    // local compression. Count the typed rows with the normal turn estimator.
    let source_tokens = TokenCounter::estimate(&rows) as u64;
    let focus = focus.trim();
    let mut text = if focus.is_empty() {
        "Conversation JSON:\n[".to_owned()
    } else {
        format!("Summary focus requested by the user:\n{focus}\n\nConversation JSON:\n[")
    };
    let mut media = Vec::new();
    let count = rows.len();
    for (index, mut row) in rows.into_iter().enumerate() {
        let start = if index == 0 { 0 } else { text.len() };
        if index > 0 {
            text.push(',');
        }
        let mut images = Vec::new();
        for part in row["content"].as_array_mut().into_iter().flatten() {
            if part["type"] == "image_url" {
                let reference = json!({"attached_image": images.len() + 1});
                images.push(std::mem::replace(part, reference));
            }
        }
        strip_opaque_provider_content(&mut row);
        text.push_str(&serde_json::to_string(&row)?);
        if !images.is_empty() {
            media.push(MediaRow {
                span: start..text.len() + usize::from(index + 1 == count),
                wire: image_request(&provider, system, checkpoint.session, images)?,
            });
        }
    }
    text.push(']');
    let replay = Replay {
        wire,
        focus,
        has_main_turn,
        source_tokens,
        previous_window,
        media,
    };
    summarize_history(
        provider,
        system,
        &text,
        Some(checkpoint),
        Some(replay),
        window,
    )
    .await
}

/// Feed the normalized content to the same request serializers as a normal
/// user message. A recovery node reuses this body for every split of the row.
fn image_request(
    provider: &ResolvedProvider,
    system: &str,
    session: &str,
    images: Vec<Value>,
) -> Result<WireRequest> {
    let output = output_budget(provider).0;
    let count = images.len() as u64;
    let content = Value::Array(images);
    let wire = if provider.provider.api_format == ApiFormat::Anthropic {
        let message = AnthropicMessage {
            role: "user".into(),
            content: multimodal::anthropic_content(&content)?,
        };
        let body = AnthropicClient::request_body(
            provider,
            vec![message],
            Some(system),
            vec![],
            output,
            false,
            None,
        )?;
        WireRequest {
            api: "anthropic-messages".into(),
            body,
            builtin_vision: None,
        }
    } else {
        let message = serde_json::from_value(json!({"role":"user", "content":content}))?;
        OpenAIClient::request_body(
            provider,
            vec![message],
            Some(system),
            vec![],
            output,
            Some(session),
            None,
        )?
    };
    let usage = ContextUsage::from_body(&wire.api, &wire.body, None, output);
    ensure!(
        usage.history.unknown_parts == count,
        "Cannot represent all images in the selected protocol; original history retained"
    );
    Ok(wire)
}

fn user_parts(wire: &WireRequest) -> impl Iterator<Item = &Value> {
    wire.body[wire.messages_key()]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["role"] == "user")
        .flat_map(|row| {
            row.get("parts")
                .unwrap_or(&row["content"])
                .as_array()
                .into_iter()
                .flatten()
        })
}

impl Replay<'_> {
    /// Local compression can remove an earlier user turn. Compare the emitted
    /// protocol parts in order, allowing cache annotations at different positions.
    pub fn retains_images(&self) -> bool {
        let mut actual = user_parts(&self.wire);
        self.media
            .iter()
            .flat_map(|row| user_parts(&row.wire))
            .all(|image| {
                actual.any(|part| {
                    image.as_object().is_some_and(|fields| {
                        fields.iter().all(|(key, value)| {
                            key == "cache_control" || part.get(key) == Some(value)
                        })
                    })
                })
            })
    }
}

/// Each split of a visual row carries that row's images. Subsequent merges
/// consume the validated fragment summaries in chronological order.
pub(super) fn recovery_sections<'a>(
    input: &'a str,
    media: Vec<MediaRow>,
    summarizer: &Summarizer<'_, '_>,
) -> Result<Vec<(&'a str, Option<Arc<RecoveryContext>>)>> {
    let mut sections = Vec::new();
    let mut offset = 0;
    for row in media {
        if row.span.start > offset {
            sections.push((&input[offset..row.span.start], summarizer.fallback.clone()));
        }
        offset = row.span.end;
        let mut wire = row.wire;
        let output = summarizer.last_budget;
        let mut tokens = ContextUsage::from_body(&wire.api, &wire.body, None, output)
            .history
            .estimated_tokens;
        if let Some(window) = &summarizer.fallback {
            let prefix = window.wire.body["input"]
                .as_array()
                .context("Missing Responses window")?;
            wire.body["input"]
                .as_array_mut()
                .context("Missing Responses input")?
                .splice(..0, prefix.iter().cloned());
            tokens += window.tokens;
        }
        let fallback = RecoveryContext {
            tokens,
            checkpoint_system: Checkpoint::request_key(
                summarizer.system,
                &wire.body.to_string(),
                output,
            ),
            wire,
        };
        sections.push((&input[row.span], Some(Arc::new(fallback))));
    }
    if offset < input.len() {
        sections.push((&input[offset..], summarizer.fallback.clone()));
    }
    Ok(sections)
}

/// Remove unreadable provider ciphertext (`encrypted_content`, `signature`,
/// `thoughtSignature`, `redacted_thinking` `data`) from a row before
/// serializing it into the plain-text summarization JSON. A text summarizer
/// cannot read opaque ciphertext, and leaving hundreds of kilobytes of base64
/// tokens in the prompt bloats token usage and forces unnecessary fragment
/// splitting.
fn strip_opaque_provider_content(row: &mut Value) {
    let Some(object) = row.as_object_mut() else {
        return;
    };
    let Some(provider_content) = object.get_mut("provider_content") else {
        return;
    };
    scrub_opaque_fields(provider_content);
    if is_empty_provider_content(provider_content) {
        object.remove("provider_content");
    }
}

fn scrub_opaque_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("encrypted_content");
            map.remove("signature");
            map.remove("thoughtSignature");
            if map.get("type").and_then(Value::as_str) == Some("redacted_thinking") {
                map.remove("data");
            }
            for child in map.values_mut() {
                scrub_opaque_fields(child);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                scrub_opaque_fields(item);
            }
            items.retain(|item| !is_opaque_only_item(item));
        }
        _ => {}
    }
}

fn is_opaque_only_item(item: &Value) -> bool {
    let Some(map) = item.as_object() else {
        return false;
    };
    let kind = map.get("type").and_then(Value::as_str);
    let has_non_empty_array = |key: &str| {
        map.get(key)
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty())
    };
    let has_non_empty_str = |key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    };
    match kind {
        Some("reasoning") => !has_non_empty_array("summary") && !has_non_empty_array("content"),
        Some("compaction" | "redacted_thinking") => {
            !has_non_empty_str("content") && !has_non_empty_str("text")
        }
        _ => false,
    }
}

fn is_empty_provider_content(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    let items_empty = map
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    let blocks_empty = map
        .get("blocks")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    (items_empty || !map.contains_key("items"))
        && (blocks_empty || !map.contains_key("blocks"))
        && (items_empty || blocks_empty)
}

#[cfg(test)]
mod tests {
    use super::strip_opaque_provider_content;
    use serde_json::json;

    #[test]
    fn strips_opaque_encrypted_reasoning_and_keeps_readable_fields() {
        let mut row = json!({
            "role": "assistant",
            "content": "checked files",
            "provider_content": {
                "api": "openai-responses",
                "items": [
                    {
                        "type": "reasoning",
                        "content": [],
                        "encrypted_content": "gAAAAABr_opaque_ciphertext"
                    }
                ]
            }
        });
        strip_opaque_provider_content(&mut row);
        assert!(row.get("provider_content").is_none());
        assert_eq!(row["content"], "checked files");

        let mut with_summary = json!({
            "role": "assistant",
            "content": "done",
            "provider_content": {
                "api": "openai-responses",
                "items": [
                    {
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "verified plan"}],
                        "encrypted_content": "gAAAAABr_opaque_ciphertext"
                    }
                ]
            }
        });
        strip_opaque_provider_content(&mut with_summary);
        let item = &with_summary["provider_content"]["items"][0];
        assert!(item.get("encrypted_content").is_none());
        assert_eq!(item["summary"][0]["text"], "verified plan");
    }
}
