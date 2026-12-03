//! Which view of an image is sent to the selected model.
//!
//! The default is `preserve`: nothing about existing image delivery changes.
//! `ocr_text` is opt-in per model, and is also selected for a model known to
//! be text-only. An unknown capability never triggers OCR, so old metadata
//! that says `false` cannot silently change behavior.

use super::{failure_block, sha256_hex, transcript_block, OcrError, OcrService};
use crate::native_engine::anthropic_client::{
    AnthropicContent, AnthropicMessage, ContentBlock, ImageSource,
};
use crate::native_engine::openai_client::{OpenAIContent, OpenAIContentPart, OpenAIMessage};
use crate::native_engine::tool_loop::{ocr_stage_label, OcrProgressEvent};
use deepseek_code_ocr_protocol::{ErrorCode, WorkerProgress};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMode {
    Preserve,
    OcrText,
}

impl ImageMode {
    pub fn is_ocr(self) -> bool {
        self == ImageMode::OcrText
    }
}

pub fn image_mode(model: &crate::native_engine::provider_manager::ModelConfig) -> ImageMode {
    match model.image_mode.as_deref() {
        Some("ocr_text") => ImageMode::OcrText,
        Some("preserve") => ImageMode::Preserve,
        Some(_) | None => {
            let sees_images = model.supports_vision.unwrap_or_else(|| {
                crate::native_engine::provider_manager::default_supports_vision(&model.id)
            });
            let known_text_only = !sees_images
                && !crate::native_engine::provider_manager::default_supports_vision(&model.id);
            if known_text_only {
                ImageMode::OcrText
            } else {
                ImageMode::Preserve
            }
        }
    }
}

/// Applies the stored image policy for `model` to a built OpenAI-protocol
/// request (Chat Completions, Responses and Gemini all share these parts).
/// Returns whether any block was converted.
///
/// This only changes the request copy; saved messages keep their image bytes.
pub async fn apply_openai_messages(
    messages: &mut [OpenAIMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
) -> bool {
    apply_openai_messages_with_progress(messages, model, None).await
}

/// Same as [`apply_openai_messages`], reporting one [`OcrProgressEvent`] per
/// stage. No event is emitted when the request has no image needing OCR.
pub async fn apply_openai_messages_with_progress(
    messages: &mut [OpenAIMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
    on_progress: Option<&mut (dyn FnMut(OcrProgressEvent) + Send)>,
) -> bool {
    if !image_mode(model).is_ocr() {
        return false;
    }
    convert_openai_messages_with_progress(
        messages,
        super::service().map(|service| service.as_ref()),
        on_progress,
    )
    .await
}

/// Same as [`apply_openai_messages`] with an explicit service. `None`
/// produces an explicit failure note instead of sending the original image.
/// Returns whether at least one image block was replaced.
pub async fn convert_openai_messages_with(
    messages: &mut [OpenAIMessage],
    service: Option<&OcrService>,
) -> bool {
    convert_openai_messages_with_progress(messages, service, None).await
}

/// Progress-reporting variant of [`convert_openai_messages_with`].
pub async fn convert_openai_messages_with_progress(
    messages: &mut [OpenAIMessage],
    service: Option<&OcrService>,
    on_progress: Option<&mut (dyn FnMut(OcrProgressEvent) + Send)>,
) -> bool {
    let total = count_openai_images(messages, service.is_some());
    let mut progress = Progress::new("auto_image", total, on_progress);
    let mut views = HashMap::new();
    for message in messages.iter() {
        if let OpenAIContent::Multi(parts) = &message.content {
            for part in parts {
                if let OpenAIContentPart::Image { image_url } = part {
                    if let Some(encoded) = data_url_payload(&image_url.url) {
                        view_for_encoded(encoded, service, &mut views, &mut progress).await;
                    }
                }
            }
        }
    }
    progress.finish();
    replace_openai_images(messages, &views)
}

fn replace_openai_images(messages: &mut [OpenAIMessage], views: &HashMap<String, View>) -> bool {
    let mut converted = false;
    for message in messages.iter_mut() {
        let OpenAIContent::Multi(parts) = &mut message.content else {
            continue;
        };
        for part in parts.iter_mut() {
            let OpenAIContentPart::Image { image_url } = part else {
                continue;
            };
            let text = data_url_payload(&image_url.url)
                .and_then(|encoded| {
                    views
                        .get(&encoded_key(encoded))
                        .map(|view| view.text.clone())
                })
                .unwrap_or_else(|| {
                    unsupported_view("the image is not an inline base64 data URL").text
                });
            *part = OpenAIContentPart::Text { text };
            converted = true;
        }
    }
    converted
}

/// Applies the stored image policy for `model` to a built Anthropic request,
/// including images nested in a `tool_result` content array.
pub async fn apply_anthropic_messages(
    messages: &mut [AnthropicMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
) -> bool {
    apply_anthropic_messages_with_progress(messages, model, None).await
}

/// Same as [`apply_anthropic_messages`], reporting one [`OcrProgressEvent`]
/// per stage. No event is emitted when the request has no image needing OCR.
pub async fn apply_anthropic_messages_with_progress(
    messages: &mut [AnthropicMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
    on_progress: Option<&mut (dyn FnMut(OcrProgressEvent) + Send)>,
) -> bool {
    if !image_mode(model).is_ocr() {
        return false;
    }
    convert_anthropic_messages_with_progress(
        messages,
        super::service().map(|service| service.as_ref()),
        on_progress,
    )
    .await
}

/// Same as [`apply_anthropic_messages`] with an explicit service. Returns
/// whether at least one image block was replaced.
pub async fn convert_anthropic_messages_with(
    messages: &mut [AnthropicMessage],
    service: Option<&OcrService>,
) -> bool {
    convert_anthropic_messages_with_progress(messages, service, None).await
}

/// Progress-reporting variant of [`convert_anthropic_messages_with`].
pub async fn convert_anthropic_messages_with_progress(
    messages: &mut [AnthropicMessage],
    service: Option<&OcrService>,
    on_progress: Option<&mut (dyn FnMut(OcrProgressEvent) + Send)>,
) -> bool {
    let total = count_anthropic_images(messages, service.is_some());
    let mut progress = Progress::new("auto_image", total, on_progress);
    let mut views = HashMap::new();
    for message in messages.iter() {
        let AnthropicContent::Blocks(blocks) = &message.content else {
            continue;
        };
        for block in blocks {
            match block {
                ContentBlock::Image { source } => {
                    if let Some(encoded) = image_source_payload(source) {
                        view_for_encoded(encoded, service, &mut views, &mut progress).await;
                    }
                }
                ContentBlock::ToolResult { content, .. } => {
                    collect_tool_result_images(content, service, &mut views, &mut progress).await;
                }
                _ => {}
            }
        }
    }
    progress.finish();
    replace_anthropic_blocks(messages, &views)
}

fn replace_anthropic_blocks(
    messages: &mut [AnthropicMessage],
    views: &HashMap<String, View>,
) -> bool {
    let mut converted = false;
    for message in messages.iter_mut() {
        let AnthropicContent::Blocks(blocks) = &mut message.content else {
            continue;
        };
        for block in blocks.iter_mut() {
            match block {
                ContentBlock::Image { source } => {
                    let text = image_source_payload(source)
                        .and_then(|encoded| {
                            views
                                .get(&encoded_key(encoded))
                                .map(|view| view.text.clone())
                        })
                        .unwrap_or_else(|| {
                            unsupported_view("the image is not an inline base64 image").text
                        });
                    *block = ContentBlock::Text { text };
                    converted = true;
                }
                ContentBlock::ToolResult { content, .. } => {
                    converted |= replace_tool_result_images(content, views);
                }
                _ => {}
            }
        }
    }
    converted
}

/// Counts how many distinct images will actually be sent through OCR. Payloads
/// are deduplicated by the same key as the request replacement, and a missing
/// service counts as zero because no recognition can start.
fn count_openai_images(messages: &[OpenAIMessage], ocr_enabled: bool) -> usize {
    if !ocr_enabled {
        return 0;
    }
    let mut keys = HashSet::new();
    for message in messages {
        if let OpenAIContent::Multi(parts) = &message.content {
            for part in parts {
                if let OpenAIContentPart::Image { image_url } = part {
                    if let Some(encoded) = data_url_payload(&image_url.url) {
                        keys.insert(encoded_key(encoded));
                    }
                }
            }
        }
    }
    keys.len()
}

fn count_anthropic_images(messages: &[AnthropicMessage], ocr_enabled: bool) -> usize {
    if !ocr_enabled {
        return 0;
    }
    let mut keys = HashSet::new();
    for message in messages {
        let AnthropicContent::Blocks(blocks) = &message.content else {
            continue;
        };
        for block in blocks {
            match block {
                ContentBlock::Image { source } => {
                    if let Some(encoded) = image_source_payload(source) {
                        keys.insert(encoded_key(encoded));
                    }
                }
                ContentBlock::ToolResult { content, .. } => collect_image_keys(content, &mut keys),
                _ => {}
            }
        }
    }
    keys.len()
}

fn collect_image_keys(value: &serde_json::Value, keys: &mut HashSet<String>) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_image_keys(item, keys);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(encoded) = json_image_payload(map) {
                keys.insert(encoded_key(encoded));
                return;
            }
            for nested in map.values() {
                collect_image_keys(nested, keys);
            }
        }
        _ => {}
    }
}

/// Per-request progress state shared by both protocols. It emits `starting`
/// once before the first recognition and always emits a terminal `done` frame
/// after the last one.
struct Progress<'a> {
    phase: &'static str,
    total: usize,
    completed: usize,
    started: bool,
    callback: Option<&'a mut (dyn FnMut(OcrProgressEvent) + Send)>,
}

impl<'a> Progress<'a> {
    fn new(
        phase: &'static str,
        total: usize,
        callback: Option<&'a mut (dyn FnMut(OcrProgressEvent) + Send)>,
    ) -> Self {
        Self {
            phase,
            total,
            completed: 0,
            started: false,
            callback,
        }
    }

    fn send(&mut self, event: OcrProgressEvent) {
        if let Some(callback) = self.callback.as_deref_mut() {
            callback(event);
        }
    }

    fn begin_image(&mut self) {
        if self.started || self.callback.is_none() || self.total == 0 {
            return;
        }
        self.started = true;
        let message = if self.total == 1 {
            "Running local OCR on 1 image...".to_owned()
        } else {
            format!("Running local OCR on {} images...", self.total)
        };
        self.send(OcrProgressEvent::new(self.phase, "starting", message));
    }

    fn image_ordinal(&self) -> usize {
        (self.completed + 1).min(self.total.max(1))
    }

    fn worker(&mut self, frame: WorkerProgress, index: usize) {
        let label = ocr_stage_label(&frame.stage);
        let counts = if frame.total > 0 {
            format!(" {}/{}", frame.current, frame.total)
        } else {
            String::new()
        };
        let message = if self.total > 1 {
            format!("Local OCR image {index}/{}: {label}{counts}", self.total)
        } else {
            format!("Local OCR: {label}{counts}")
        };
        let event = OcrProgressEvent::new(self.phase, frame.stage, message)
            .with_counts(frame.current, frame.total)
            .with_backend(frame.backend);
        self.send(event);
    }

    fn failed(&mut self, index: usize, error: &OcrError) {
        // Without a started phase there is no banner to update; the caller's
        // failure block still tells the model what happened.
        if !self.started {
            return;
        }
        let message = if self.total > 1 {
            format!(
                "Local OCR image {index}/{} failed: {}",
                self.total, error.message
            )
        } else {
            format!("Local OCR failed: {}", error.message)
        };
        self.send(OcrProgressEvent::new(self.phase, "failed", message));
    }

    fn image_finished(&mut self) {
        self.completed += 1;
    }

    fn finish(&mut self) {
        if !self.started {
            return;
        }
        self.started = false;
        self.send(OcrProgressEvent::finished(self.phase, "Local OCR finished"));
    }
}

#[derive(Debug, Clone)]
struct View {
    /// The structured block, used when the caller works on JSON values.
    block: serde_json::Value,
    /// The same content as plain text, used by typed message builders.
    text: String,
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        // A cancelled turn drops this future without reaching `finish`; the
        // host must still receive a terminal frame or its banner never clears.
        // `finish` clears `started` first, so an explicit call stays idempotent.
        self.finish();
    }
}

fn data_url_payload(url: &str) -> Option<&str> {
    url.strip_prefix("data:")?
        .split_once(";base64,")
        .map(|(_, data)| data)
}

/// The embedded base64 payload of an Anthropic image source.
fn image_source_payload(source: &ImageSource) -> Option<&str> {
    (source.source_type == "base64" && !source.data.is_empty()).then_some(source.data.as_str())
}

/// A per-request key for one embedded image. Hashing the encoded text avoids
/// decoding and hashing the image bytes a second time during replacement.
fn encoded_key(encoded: &str) -> String {
    sha256_hex(encoded.as_bytes())
}

/// A replacement block for an image that cannot be converted. A text-only
/// model must never receive the original block, even when it is a remote URL
/// or invalid base64.
fn unsupported_view(message: &str) -> View {
    let block = failure_block(
        &OcrError {
            code: ErrorCode::UnsupportedInput,
            message: message.into(),
        },
        None,
    );
    let text = block["text"].as_str().unwrap_or_default().to_owned();
    View { block, text }
}

async fn view_for_encoded(
    encoded: &str,
    service: Option<&OcrService>,
    views: &mut HashMap<String, View>,
    progress: &mut Progress<'_>,
) {
    let key = encoded_key(encoded);
    if views.contains_key(&key) {
        return;
    }
    use base64::Engine;
    let view = match base64::engine::general_purpose::STANDARD.decode(encoded) {
        Ok(bytes) => view_for_bytes(&bytes, service, progress).await,
        Err(_) => unsupported_view("the image is not valid base64"),
    };
    views.insert(key, view);
}

async fn view_for_bytes(
    bytes: &[u8],
    service: Option<&OcrService>,
    progress: &mut Progress<'_>,
) -> View {
    // Keep the original so the model can crop and retry with OcrImage.
    let source_path = service.and_then(|service| service.cache_source(bytes));
    let block = match service {
        Some(service) => {
            progress.begin_image();
            let index = progress.image_ordinal();
            let result = {
                let mut on_worker = |frame: WorkerProgress| progress.worker(frame, index);
                service
                    .recognize_with_progress(bytes, super::OcrOptions::default(), &mut on_worker)
                    .await
            };
            match result {
                Ok(result) => {
                    progress.image_finished();
                    let note = result.truncated.then_some(
                        "The recognized text was truncated; re-capture a smaller region if needed.",
                    );
                    transcript_block(&result.text, note, source_path.as_deref())
                }
                Err(error) => {
                    progress.failed(index, &error);
                    progress.image_finished();
                    tracing::warn!(module = "Ocr", "OCR failed: {}", error.message);
                    failure_block(&error, source_path.as_deref())
                }
            }
        }
        None => failure_block(
            &OcrError {
                code: ErrorCode::Unavailable,
                message: "the optional OCR package is not installed".into(),
            },
            None,
        ),
    };
    let text = block["text"].as_str().unwrap_or_default().to_owned();
    View { block, text }
}

/// Base64-free recursion into an Anthropic tool result content array.
fn collect_tool_result_images<'value, 'progress>(
    value: &'value serde_json::Value,
    service: Option<&'value OcrService>,
    views: &'value mut HashMap<String, View>,
    progress: &'value mut Progress<'progress>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'value>> {
    Box::pin(async move {
        match value {
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_tool_result_images(item, service, views, progress).await;
                }
            }
            serde_json::Value::Object(map) => {
                if let Some(encoded) = json_image_payload(map) {
                    view_for_encoded(encoded, service, views, progress).await;
                    return;
                }
                for nested in map.values() {
                    collect_tool_result_images(nested, service, views, progress).await;
                }
            }
            _ => {}
        }
    })
}

fn is_image_object(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    matches!(
        map.get("type").and_then(|value| value.as_str()),
        Some("image" | "image_url")
    )
}

/// The embedded base64 payload of a JSON image block, without decoding it.
fn json_image_payload(map: &serde_json::Map<String, serde_json::Value>) -> Option<&str> {
    match map.get("type").and_then(|value| value.as_str())? {
        "image" => {
            let source = map.get("source")?.as_object()?;
            (source.get("type")?.as_str()? == "base64")
                .then(|| source.get("data")?.as_str())
                .flatten()
        }
        "image_url" => data_url_payload(map.get("image_url")?.get("url")?.as_str()?),
        _ => None,
    }
}

fn replace_tool_result_images(
    value: &mut serde_json::Value,
    views: &HashMap<String, View>,
) -> bool {
    match value {
        serde_json::Value::Array(items) => {
            let mut converted = false;
            for item in items.iter_mut() {
                converted |= replace_tool_result_images(item, views);
            }
            converted
        }
        serde_json::Value::Object(map) => {
            if is_image_object(map) {
                let replacement = {
                    json_image_payload(map)
                        .and_then(|encoded| {
                            views
                                .get(&encoded_key(encoded))
                                .map(|view| view.block.clone())
                        })
                        .unwrap_or_else(|| {
                            unsupported_view("the tool result image is not inline base64").block
                        })
                };
                *value = replacement;
                return true;
            }
            let serde_json::Value::Object(map) = value else {
                return false;
            };
            let mut converted = false;
            for nested in map.values_mut() {
                converted |= replace_tool_result_images(nested, views);
            }
            converted
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_engine::provider_manager::ModelConfig;

    fn model(id: &str, supports_vision: bool, image_mode: Option<&str>) -> ModelConfig {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": id,
            "enabled": true,
            "supports_vision": supports_vision,
            "supports_web_search": false,
            "image_mode": image_mode,
        }))
        .unwrap()
    }

    #[test]
    fn unknown_models_keep_images_even_when_old_metadata_says_false() {
        assert_eq!(
            image_mode(&model("images-test", false, None)),
            ImageMode::Preserve
        );
        assert_eq!(
            image_mode(&model("some-new-model", true, None)),
            ImageMode::Preserve
        );
    }

    #[test]
    fn known_text_only_models_use_ocr_text() {
        assert_eq!(
            image_mode(&model("deepseek-v4-pro", false, None)),
            ImageMode::OcrText
        );
        assert_eq!(
            image_mode(&model("qwen3-coder", false, None)),
            ImageMode::OcrText
        );
    }

    #[test]
    fn explicit_mode_wins() {
        assert_eq!(
            image_mode(&model("deepseek-v4-pro", false, Some("preserve"))),
            ImageMode::Preserve
        );
        assert_eq!(
            image_mode(&model("claude-opus", true, Some("ocr_text"))),
            ImageMode::OcrText
        );
    }

    fn openai_message(content: OpenAIContent) -> OpenAIMessage {
        OpenAIMessage {
            role: "user".into(),
            content,
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            provider_content: None,
        }
    }

    #[tokio::test]
    async fn ocr_text_mode_replaces_images_it_cannot_decode() {
        use crate::native_engine::openai_client::ImageUrl;
        for url in [
            "https://example.invalid/screenshot.png",
            "data:image/png;base64,not-base64!",
        ] {
            let mut messages = vec![openai_message(OpenAIContent::Multi(vec![
                OpenAIContentPart::Image {
                    image_url: ImageUrl { url: url.into() },
                },
            ]))];
            let mut events = Vec::new();
            assert!(
                convert_openai_messages_with_progress(
                    &mut messages,
                    None,
                    Some(&mut |event| events.push(event))
                )
                .await
            );
            // Without a service no OCR runs, so there is nothing to report.
            assert!(events.is_empty(), "{events:?}");
            let OpenAIContent::Multi(parts) = &messages[0].content else {
                panic!("expected content parts");
            };
            let OpenAIContentPart::Text { text } = &parts[0] else {
                panic!("a text-only model must not receive the original image block");
            };
            assert!(text.contains("Image not sent"), "{text}");
        }
    }

    #[tokio::test]
    async fn ocr_text_mode_reports_no_conversion_without_images() {
        let mut messages = vec![openai_message(OpenAIContent::Text("hello".into()))];
        let mut events = Vec::new();
        assert!(
            !convert_openai_messages_with_progress(
                &mut messages,
                None,
                Some(&mut |event| events.push(event))
            )
            .await
        );
        assert!(events.is_empty());
        let mut with_text_part = vec![openai_message(OpenAIContent::Multi(vec![
            OpenAIContentPart::Text { text: "hi".into() },
        ]))];
        assert!(!convert_openai_messages_with(&mut with_text_part, None).await);
    }

    #[tokio::test]
    async fn anthropic_tool_result_images_are_replaced() {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nx");
        let content = serde_json::json!([{
            "type": "image",
            "source": {"type": "base64", "media_type": "image/png", "data": encoded}
        }]);
        let mut messages = vec![AnthropicMessage {
            role: "user".into(),
            content: AnthropicContent::Blocks(vec![ContentBlock::ToolResult {
                tool_use_id: "tool".into(),
                content,
                is_error: None,
            }]),
        }];
        assert!(convert_anthropic_messages_with(&mut messages, None).await);
        let AnthropicContent::Blocks(blocks) = &messages[0].content else {
            panic!("expected blocks");
        };
        let ContentBlock::ToolResult { content, .. } = &blocks[0] else {
            panic!("expected a tool result");
        };
        assert_eq!(content[0]["type"], "text", "{content}");
        assert!(content[0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Image not sent"));
    }

    #[test]
    fn image_counts_deduplicate_the_same_payload() {
        use crate::native_engine::openai_client::ImageUrl;
        let image = |url: &str| {
            openai_message(OpenAIContent::Multi(vec![OpenAIContentPart::Image {
                image_url: ImageUrl { url: url.into() },
            }]))
        };
        let messages = vec![
            image("data:image/png;base64,AAAA"),
            image("data:image/png;base64,AAAA"),
            image("data:image/png;base64,BBBB"),
        ];
        assert_eq!(count_openai_images(&messages, true), 2);
        // Without OCR nothing starts, so zero progress frames are counted.
        assert_eq!(count_openai_images(&messages, false), 0);
    }

    #[tokio::test]
    async fn a_missing_service_that_needs_ocr_emits_no_progress() {
        use crate::native_engine::openai_client::ImageUrl;
        let mut messages = vec![openai_message(OpenAIContent::Multi(vec![
            OpenAIContentPart::Image {
                image_url: ImageUrl {
                    url: "data:image/png;base64,AAAA".into(),
                },
            },
        ]))];
        let mut events: Vec<OcrProgressEvent> = Vec::new();
        assert!(
            convert_openai_messages_with_progress(
                &mut messages,
                None,
                Some(&mut |event| events.push(event))
            )
            .await
        );
        // The failure note replaces the image, but no OCR started, so a
        // host never sees a progress frame that would need clearing.
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn progress_emits_one_starting_frame_and_one_terminal_done_frame() {
        let mut events: Vec<OcrProgressEvent> = Vec::new();
        {
            let mut record = |event: OcrProgressEvent| events.push(event);
            let mut progress = Progress::new("auto_image", 2, Some(&mut record));
            progress.begin_image();
            progress.begin_image(); // only the first image starts the phase
            progress.worker(
                WorkerProgress::new(1, "detecting", 0, 0).with_backend(Some("cpu".into())),
                1,
            );
            progress.image_finished();
            progress.worker(WorkerProgress::new(2, "recognizing", 2, 4), 2);
            progress.image_finished();
            progress.finish();
        }

        let stages: Vec<_> = events.iter().map(|event| event.stage.as_str()).collect();
        assert_eq!(stages, ["starting", "detecting", "recognizing", "done"]);
        assert_eq!(events[0].message, "Running local OCR on 2 images...");
        assert!(
            events[1].message.contains("image 1/2"),
            "{}",
            events[1].message
        );
        assert_eq!(events[1].backend.as_deref(), Some("cpu"));
        assert!(events[2].message.contains("2/4"), "{}", events[2].message);
        assert_eq!((events[2].current, events[2].total), (2, 4));
        assert!(events[3].done);
        assert!(events[3].stage == "done");
    }

    #[test]
    fn a_request_without_images_emits_no_progress() {
        let mut events: Vec<OcrProgressEvent> = Vec::new();
        {
            let mut record = |event: OcrProgressEvent| events.push(event);
            let mut progress = Progress::new("auto_image", 0, Some(&mut record));
            progress.begin_image();
            progress.finish();
        }
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn dropping_a_started_phase_still_emits_a_terminal_frame() {
        let mut events: Vec<OcrProgressEvent> = Vec::new();
        {
            let mut record = |event: OcrProgressEvent| events.push(event);
            let mut progress = Progress::new("auto_image", 2, Some(&mut record));
            progress.begin_image();
            // The future is cancelled here: no explicit `finish` runs.
        }
        let stages: Vec<&str> = events.iter().map(|event| event.stage.as_str()).collect();
        assert_eq!(stages, ["starting", "done"]);
        assert!(events[1].done);
        assert_eq!(events[1].phase, "auto_image");
    }

    #[test]
    fn an_explicit_finish_makes_the_drop_a_no_op() {
        let mut events: Vec<OcrProgressEvent> = Vec::new();
        {
            let mut record = |event: OcrProgressEvent| events.push(event);
            let mut progress = Progress::new("ocr_tool", 1, Some(&mut record));
            progress.begin_image();
            progress.finish();
        }
        assert_eq!(
            events.iter().filter(|event| event.done).count(),
            1,
            "{events:?}"
        );
    }
}
