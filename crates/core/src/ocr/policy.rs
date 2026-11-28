//! Which view of an image is sent to the selected model.
//!
//! The default is `preserve`: nothing about existing image delivery changes.
//! `ocr_text` is opt-in per model, and is also selected for a model known to
//! be text-only. An unknown capability never triggers OCR, so old metadata
//! that says `false` cannot silently change behavior.

use super::{
    failure_block, image_bytes, service, sha256_hex, transcript_block, OcrError, OcrService,
};
use crate::native_engine::anthropic_client::{AnthropicContent, AnthropicMessage, ContentBlock};
use crate::native_engine::openai_client::{OpenAIContent, OpenAIContentPart, OpenAIMessage};
use std::collections::HashMap;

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
            let known_text_only = !model.supports_vision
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
    if !image_mode(model).is_ocr() {
        return false;
    }
    convert_openai_messages_with(messages, service().map(|service| service.as_ref())).await;
    true
}

/// Same as [`convert_openai_messages`] with an explicit service. `None`
/// produces an explicit failure note instead of sending the original image.
pub async fn convert_openai_messages_with(
    messages: &mut [OpenAIMessage],
    service: Option<&OcrService>,
) {
    let mut views = HashMap::new();
    for message in messages.iter() {
        if let OpenAIContent::Multi(parts) = &message.content {
            for part in parts {
                if let OpenAIContentPart::Image { image_url } = part {
                    if let Some(encoded) = data_url_payload(&image_url.url) {
                        view_for_encoded(encoded, service, &mut views).await;
                    }
                }
            }
        }
    }
    for message in messages.iter_mut() {
        let OpenAIContent::Multi(parts) = &mut message.content else {
            continue;
        };
        for part in parts.iter_mut() {
            let OpenAIContentPart::Image { image_url } = part else {
                continue;
            };
            let Some(encoded) = data_url_payload(&image_url.url) else {
                continue;
            };
            if let Some(view) = take_view(encoded, &views) {
                *part = OpenAIContentPart::Text { text: view.text };
            }
        }
    }
}

/// Applies the stored image policy for `model` to a built Anthropic request,
/// including images nested in a `tool_result` content array.
pub async fn apply_anthropic_messages(
    messages: &mut [AnthropicMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
) -> bool {
    if !image_mode(model).is_ocr() {
        return false;
    }
    convert_anthropic_messages_with(messages, service().map(|service| service.as_ref())).await;
    true
}

/// Same as [`convert_anthropic_messages`] with an explicit service.
pub async fn convert_anthropic_messages_with(
    messages: &mut [AnthropicMessage],
    service: Option<&OcrService>,
) {
    let mut views = HashMap::new();
    for message in messages.iter() {
        let AnthropicContent::Blocks(blocks) = &message.content else {
            continue;
        };
        for block in blocks {
            match block {
                ContentBlock::Image { source } => {
                    view_for_encoded(&source.data, service, &mut views).await;
                }
                ContentBlock::ToolResult { content, .. } => {
                    collect_tool_result_images(content, service, &mut views).await;
                }
                _ => {}
            }
        }
    }
    for message in messages.iter_mut() {
        let AnthropicContent::Blocks(blocks) = &mut message.content else {
            continue;
        };
        for block in blocks.iter_mut() {
            match block {
                ContentBlock::Image { source } => {
                    if let Some(view) = take_view(&source.data, &views) {
                        *block = ContentBlock::Text { text: view.text };
                    }
                }
                ContentBlock::ToolResult { content, .. } => {
                    replace_tool_result_images(content, &views);
                }
                _ => {}
            }
        }
    }
}

#[derive(Debug, Clone)]
struct View {
    /// The structured block, used when the caller works on JSON values.
    block: serde_json::Value,
    /// The same content as plain text, used by typed message builders.
    text: String,
}

fn data_url_payload(url: &str) -> Option<&str> {
    url.strip_prefix("data:")?
        .split_once(";base64,")
        .map(|(_, data)| data)
}

async fn view_for_encoded(
    encoded: &str,
    service: Option<&OcrService>,
    views: &mut HashMap<String, View>,
) {
    use base64::Engine;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
        return;
    };
    view_for_bytes(&bytes, service, views).await;
}

async fn view_for_bytes(
    bytes: &[u8],
    service: Option<&OcrService>,
    views: &mut HashMap<String, View>,
) {
    let digest = sha256_hex(bytes);
    if views.contains_key(&digest) {
        return;
    }
    // Keep the original so the model can crop and retry with OcrImage.
    let source_path = service.and_then(|service| service.cache_source(bytes));
    let block = match service {
        Some(service) => match service.recognize(bytes).await {
            Ok(result) => {
                let note = result.truncated.then_some(
                    "The recognized text was truncated; re-capture a smaller region if needed.",
                );
                transcript_block(&result.text, note, source_path.as_deref())
            }
            Err(error) => {
                tracing::warn!(module = "Ocr", "OCR failed: {}", error.message);
                failure_block(&error, source_path.as_deref())
            }
        },
        None => failure_block(
            &OcrError {
                code: deepseek_code_ocr_protocol::ErrorCode::Unavailable,
                message: "the optional OCR package is not installed".into(),
            },
            None,
        ),
    };
    let text = block["text"].as_str().unwrap_or_default().to_owned();
    views.insert(digest, View { block, text });
}

/// Base64-free recursion into an Anthropic tool result content array.
fn collect_tool_result_images<'a>(
    value: &'a serde_json::Value,
    service: Option<&'a OcrService>,
    views: &'a mut HashMap<String, View>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        match value {
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_tool_result_images(item, service, views).await;
                }
            }
            serde_json::Value::Object(map) => {
                if map.get("type").and_then(|value| value.as_str()) == Some("image") {
                    if let Some(bytes) = image_bytes(value) {
                        view_for_bytes(&bytes, service, views).await;
                        return;
                    }
                }
                for nested in map.values() {
                    collect_tool_result_images(nested, service, views).await;
                }
            }
            _ => {}
        }
    })
}

fn replace_tool_result_images(value: &mut serde_json::Value, views: &HashMap<String, View>) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                replace_tool_result_images(item, views);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(bytes) = image_bytes(&serde_json::Value::Object(map.clone())) {
                if let Some(view) = views.get(&sha256_hex(&bytes)) {
                    *value = view.block.clone();
                    return;
                }
            }
            let serde_json::Value::Object(map) = value else {
                return;
            };
            for nested in map.values_mut() {
                replace_tool_result_images(nested, views);
            }
        }
        _ => {}
    }
}

fn take_view(encoded: &str, views: &HashMap<String, View>) -> Option<View> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    views.get(&sha256_hex(&bytes)).cloned()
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
}
