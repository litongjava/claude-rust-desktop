//! Keeps images from crowding the context. Each request carries only the
//! newest tool images, and a model that sees images gets them at the size its
//! provider would scale them to anyway. Only the request copy changes: saved
//! messages keep the original bytes, and local OCR reads them at full size.
use super::anthropic_client::{AnthropicContent, AnthropicMessage, ContentBlock};
use super::openai_client::{OpenAIContent, OpenAIContentPart, OpenAIMessage};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Providers scale larger images down to about this size before the model
/// sees them, so sending more pixels only costs tokens and upload time.
const MAX_EDGE: u32 = 1568;
const MAX_PIXELS: u64 = 1_150_000;
/// Tool images kept in each request, counted from the newest.
pub(crate) const KEPT_TOOL_IMAGES: usize = 3;
pub(crate) const OMITTED_TOOL_IMAGE: &str = "[An earlier tool image was left out of this request to save context. Read the file or run the tool again to see it.]";
/// The text that opens the user message carrying a tool's images on the
/// OpenAI protocols (see `McpOutput::openai_images`).
const OPENAI_TOOL_IMAGES: &str = "Image content from tool result ";

/// A smaller copy of an image.
pub(crate) struct Scaled {
    pub bytes: Vec<u8>,
    pub media_type: &'static str,
    pub from: (u32, u32),
    pub to: (u32, u32),
}

/// The size an image is scaled to, or `None` when it already fits.
fn target_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let pixels = u64::from(width) * u64::from(height);
    let by_edge = f64::from(MAX_EDGE) / f64::from(width.max(height));
    let by_area = (MAX_PIXELS as f64 / pixels as f64).sqrt();
    let scale = by_edge.min(by_area);
    (scale < 1.0).then(|| {
        let side = |value: u32| ((f64::from(value) * scale).floor() as u32).max(1);
        (side(width), side(height))
    })
}

/// Scales a PNG, JPEG or WebP image down to the size providers use. A GIF is
/// left alone because scaling would drop its animation; an image that cannot
/// be decoded is left for the caller to send unchanged.
pub(crate) fn downscale(bytes: &[u8], media_type: &str) -> Option<Scaled> {
    use image::ImageFormat;
    let format = match media_type {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::WebP,
        _ => return None,
    };
    let decoded = image::load_from_memory_with_format(bytes, format).ok()?;
    let from = (decoded.width(), decoded.height());
    let to = target_size(from.0, from.1)?;
    let resized = decoded.resize_exact(to.0, to.1, image::imageops::FilterType::Triangle);
    let mut out = std::io::Cursor::new(Vec::new());
    // A photo stays a JPEG; screenshots and anything with transparency stay lossless.
    let media_type = if format == ImageFormat::Jpeg {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
        resized.to_rgb8().write_with_encoder(encoder).ok()?;
        "image/jpeg"
    } else {
        resized.write_to(&mut out, ImageFormat::Png).ok()?;
        "image/png"
    };
    Some(Scaled {
        bytes: out.into_inner(),
        media_type,
        from,
        to,
    })
}

/// A scaled copy as `(media type, base64)`, or `None` when the image is sent
/// as it is. Every request in a session carries the same images, so the result
/// is remembered by content instead of decoding them again each time.
fn scaled_base64(media_type: &str, data: &str) -> Option<Arc<(String, String)>> {
    static CACHE: Mutex<Option<HashMap<String, Option<Arc<(String, String)>>>>> = Mutex::new(None);
    let key = format!("{media_type}:{}", crate::ocr::sha256_hex(data.as_bytes()));
    if let Some(found) = CACHE
        .lock()
        .ok()?
        .get_or_insert_with(HashMap::new)
        .get(&key)
    {
        return found.clone();
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let result = engine
        .decode(data)
        .ok()
        .and_then(|bytes| downscale(&bytes, media_type))
        .map(|scaled| Arc::new((scaled.media_type.to_owned(), engine.encode(&scaled.bytes))));
    let mut cache = CACHE.lock().ok()?;
    let cache = cache.get_or_insert_with(HashMap::new);
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(key, result.clone());
    result
}

fn scale_source(media_type: &mut String, data: &mut String) {
    if let Some(scaled) = scaled_base64(media_type, data) {
        media_type.clone_from(&scaled.0);
        data.clone_from(&scaled.1);
    }
}

fn scale_block(block: &mut Value) {
    if block["type"] != "image" || block["source"]["type"] != "base64" {
        return;
    }
    let source = &mut block["source"];
    let (Some(media_type), Some(data)) = (source["media_type"].as_str(), source["data"].as_str())
    else {
        return;
    };
    if let Some(scaled) = scaled_base64(media_type, data) {
        source["media_type"] = json!(scaled.0);
        source["data"] = json!(scaled.1);
    }
}

/// Trims older tool images and, for a model that receives images, scales
/// the rest down. Applied to each request just before local OCR.
pub(crate) fn prepare_anthropic(
    messages: &mut [AnthropicMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
) {
    trim_anthropic_tool_images(messages, KEPT_TOOL_IMAGES);
    if crate::ocr::policy::image_mode(model).is_ocr() {
        return;
    }
    for message in messages.iter_mut() {
        let AnthropicContent::Blocks(blocks) = &mut message.content else {
            continue;
        };
        for block in blocks.iter_mut() {
            match block {
                ContentBlock::Image { source } if source.source_type == "base64" => {
                    scale_source(&mut source.media_type, &mut source.data);
                }
                ContentBlock::ToolResult {
                    content: Value::Array(parts),
                    ..
                } => {
                    parts.iter_mut().for_each(scale_block);
                }
                _ => {}
            }
        }
    }
}

/// [`prepare_anthropic`] for the OpenAI protocols.
pub(crate) fn prepare_openai(
    messages: &mut [OpenAIMessage],
    model: &crate::native_engine::provider_manager::ModelConfig,
) {
    trim_openai_tool_images(messages, KEPT_TOOL_IMAGES);
    if crate::ocr::policy::image_mode(model).is_ocr() {
        return;
    }
    for message in messages.iter_mut() {
        let OpenAIContent::Multi(parts) = &mut message.content else {
            continue;
        };
        for part in parts.iter_mut() {
            let OpenAIContentPart::Image { image_url } = part else {
                continue;
            };
            let Some((media_type, data)) = image_url
                .url
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(";base64,"))
            else {
                continue;
            };
            if let Some(scaled) = scaled_base64(media_type, data) {
                image_url.url = format!("data:{};base64,{}", scaled.0, scaled.1);
            }
        }
    }
}

fn omitted(label: Option<&str>, tool_id: Option<&str>) -> Value {
    json!({"type": "text", "text": omitted_text(label, tool_id)})
}

fn omitted_text(label: Option<&str>, tool_id: Option<&str>) -> String {
    match (tool_id, label) {
        (Some(id), Some(path)) => {
            format!("{OPENAI_TOOL_IMAGES}{id} ({path}): {OMITTED_TOOL_IMAGE}")
        }
        (Some(id), None) => format!("{OPENAI_TOOL_IMAGES}{id}: {OMITTED_TOOL_IMAGE}"),
        (None, Some(path)) => format!("{path}: {OMITTED_TOOL_IMAGE}"),
        (None, None) => OMITTED_TOOL_IMAGE.to_owned(),
    }
}

fn parse_tool_image_header(text: &str) -> Option<(&str, Option<&str>)> {
    let body = text.strip_prefix(OPENAI_TOOL_IMAGES)?.strip_suffix(':')?;
    if let Some((id, rest)) = body.split_once(" (") {
        let label = rest.strip_suffix(')').map(str::trim).filter(|s| !s.is_empty());
        let id = id.trim();
        return (!id.is_empty()).then_some((id, label));
    }
    (!body.is_empty()).then_some((body, None))
}

pub(super) fn extract_image_file_label(text: &str) -> Option<String> {
    let rest = text.strip_prefix("Image file ")?;
    let line = rest.lines().next().unwrap_or(rest).trim();
    let path = line
        .rsplit_once(" (")
        .map(|(head, _)| head)
        .unwrap_or(line)
        .trim();
    (!path.is_empty()).then(|| path.to_owned())
}

fn openai_tool_image_labels(messages: &[OpenAIMessage]) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    for message in messages {
        if message.role == "tool" {
            if let (Some(id), OpenAIContent::Text(text)) = (&message.tool_call_id, &message.content)
            {
                if let Some(label) = extract_image_file_label(text) {
                    labels.insert(id.clone(), label);
                }
            }
        }
        if message.role == "assistant" {
            if let Some(calls) = &message.tool_calls {
                for call in calls {
                    if labels.contains_key(&call.id) {
                        continue;
                    }
                    if let Ok(args) = serde_json::from_str::<Value>(&call.function.arguments) {
                        if let Some(path) = args
                            .get("file_path")
                            .or_else(|| args.get("path"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            labels.insert(call.id.clone(), path.to_owned());
                        }
                    }
                }
            }
        }
    }
    labels
}

/// Replaces all but the newest `keep` images inside Anthropic tool results.
/// Images the user attached are not tool results and are always kept.
pub(crate) fn trim_anthropic_tool_images(messages: &mut [AnthropicMessage], keep: usize) -> usize {
    let mut positions: Vec<(usize, usize, usize, Option<String>)> = Vec::new();
    for (msg_idx, message) in messages.iter().enumerate() {
        let AnthropicContent::Blocks(blocks) = &message.content else {
            continue;
        };
        for (block_idx, block) in blocks.iter().enumerate() {
            if let ContentBlock::ToolResult {
                content: Value::Array(parts),
                ..
            } = block
            {
                let label = parts
                    .iter()
                    .find_map(|part| part["text"].as_str().and_then(extract_image_file_label));
                for (part_idx, part) in parts.iter().enumerate() {
                    if part["type"] == "image" {
                        positions.push((msg_idx, block_idx, part_idx, label.clone()));
                    }
                }
            }
        }
    }
    let excess = positions.len().saturating_sub(keep);
    for (msg_idx, block_idx, part_idx, label) in positions.into_iter().take(excess) {
        if let AnthropicContent::Blocks(blocks) = &mut messages[msg_idx].content {
            if let ContentBlock::ToolResult {
                content: Value::Array(parts),
                ..
            } = &mut blocks[block_idx]
            {
                parts[part_idx] = omitted(label.as_deref(), None);
            }
        }
    }
    excess
}

/// The same for the OpenAI protocols, where a tool's images follow its result
/// in a user message of their own. When every image under a tool-result header
/// is omitted, the standalone header block is collapsed into the omitted text
/// so each omitted image occupies one block instead of two.
pub(crate) fn trim_openai_tool_images(messages: &mut [OpenAIMessage], keep: usize) -> usize {
    let labels = openai_tool_image_labels(messages);
    let mut positions: Vec<(usize, usize, Option<String>, Option<String>)> = Vec::new();
    for (msg_idx, message) in messages.iter().enumerate() {
        let OpenAIContent::Multi(parts) = &message.content else {
            continue;
        };
        let from_tool = matches!(
            parts.first(),
            Some(OpenAIContentPart::Text { text }) if text.starts_with(OPENAI_TOOL_IMAGES)
        );
        if message.role != "user" || !from_tool {
            continue;
        }
        let mut current_id: Option<String> = None;
        let mut current_label: Option<String> = None;
        for (part_idx, part) in parts.iter().enumerate() {
            match part {
                OpenAIContentPart::Text { text } => {
                    if let Some((id, label)) = parse_tool_image_header(text) {
                        current_id = Some(id.to_owned());
                        current_label = label.map(str::to_owned);
                    }
                }
                OpenAIContentPart::Image { .. } => {
                    positions.push((msg_idx, part_idx, current_id.clone(), current_label.clone()));
                }
            }
        }
    }
    let excess = positions.len().saturating_sub(keep);
    if excess == 0 {
        return 0;
    }
    let mut touched_messages = Vec::new();
    for (msg_idx, part_idx, tool_id, header_label) in positions.into_iter().take(excess) {
        let label = header_label
            .as_deref()
            .or_else(|| tool_id.as_deref().and_then(|id| labels.get(id)).map(String::as_str));
        if let OpenAIContent::Multi(parts) = &mut messages[msg_idx].content {
            parts[part_idx] = OpenAIContentPart::Text {
                text: omitted_text(label, tool_id.as_deref()),
            };
            if touched_messages.last() != Some(&msg_idx) {
                touched_messages.push(msg_idx);
            }
        }
    }
    // Drop any `Image content from tool result <id>:` header that no longer
    // precedes any live image block.
    for msg_idx in touched_messages {
        let OpenAIContent::Multi(parts) = &mut messages[msg_idx].content else {
            continue;
        };
        let mut keep_flags = vec![true; parts.len()];
        let mut idx = 0;
        while idx < parts.len() {
            let is_header = matches!(
                &parts[idx],
                OpenAIContentPart::Text { text } if parse_tool_image_header(text).is_some()
            );
            if !is_header {
                idx += 1;
                continue;
            }
            let mut end = idx + 1;
            let mut has_live_image = false;
            while end < parts.len() {
                match &parts[end] {
                    OpenAIContentPart::Text { text } if parse_tool_image_header(text).is_some() => {
                        break;
                    }
                    OpenAIContentPart::Image { .. } => {
                        has_live_image = true;
                    }
                    OpenAIContentPart::Text { .. } => {}
                }
                end += 1;
            }
            if !has_live_image {
                keep_flags[idx] = false;
            }
            idx = end;
        }
        let mut keep_iter = keep_flags.into_iter();
        parts.retain(|_| keep_iter.next().unwrap_or(true));
    }
    excess
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_engine::openai_client::ImageUrl;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(width, height)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn large_images_shrink_to_the_provider_size_and_small_ones_stay() {
        assert_eq!(target_size(1568, 700), None);
        assert_eq!(target_size(3136, 1000), Some((1568, 500)));
        // A square within the edge limit can still exceed the pixel budget.
        let (width, height) = target_size(1500, 1500).unwrap();
        assert!(width == height && u64::from(width) * u64::from(height) <= MAX_PIXELS);

        assert!(downscale(&png(800, 600), "image/png").is_none());
        let scaled = downscale(&png(3200, 1800), "image/png").unwrap();
        assert_eq!(
            (scaled.from, scaled.to, scaled.media_type),
            ((3200, 1800), (1429, 804), "image/png")
        );
        let decoded = image::load_from_memory(&scaled.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), scaled.to);
        assert!(downscale(&png(3200, 1800), "image/gif").is_none());
        assert!(downscale(b"not an image", "image/png").is_none());
    }

    #[test]
    fn only_the_newest_tool_images_are_sent() {
        let image = |n: usize| json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":format!("img{n}")}});
        let result = |n: usize| ContentBlock::ToolResult {
            tool_use_id: format!("t{n}"),
            content: json!([{"type":"text","text":"Image file"}, image(n)]),
            is_error: None,
        };
        let user_image = ContentBlock::Image {
            source: crate::native_engine::anthropic_client::ImageSource {
                source_type: "base64".into(),
                media_type: "image/png".into(),
                data: "pasted".into(),
            },
        };
        let mut messages = vec![AnthropicMessage {
            role: "user".into(),
            content: AnthropicContent::Blocks(
                vec![user_image]
                    .into_iter()
                    .chain((0..5).map(result))
                    .collect(),
            ),
        }];
        assert_eq!(trim_anthropic_tool_images(&mut messages, 3), 2);
        let AnthropicContent::Blocks(blocks) = &messages[0].content else {
            panic!()
        };
        assert!(
            matches!(blocks[0], ContentBlock::Image { .. }),
            "a pasted image stays"
        );
        let kept: Vec<_> = blocks[1..]
            .iter()
            .map(|block| match block {
                ContentBlock::ToolResult { content, .. } => {
                    content[1]["type"].as_str().unwrap().to_owned()
                }
                _ => panic!(),
            })
            .collect();
        assert_eq!(kept, ["text", "text", "image", "image", "image"]);
        // Trimming again changes nothing, so the request prefix stays stable.
        assert_eq!(trim_anthropic_tool_images(&mut messages, 3), 0);

        let part = |url: &str| OpenAIContentPart::Image {
            image_url: ImageUrl { url: url.into() },
        };
        let message = |parts: Vec<OpenAIContentPart>| OpenAIMessage {
            role: "user".into(),
            content: OpenAIContent::Multi(parts),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            provider_content: None,
        };
        let header = |id: &str| OpenAIContentPart::Text {
            text: format!("{OPENAI_TOOL_IMAGES}{id}:"),
        };
        let mut messages = vec![
            message(vec![
                OpenAIContentPart::Text {
                    text: "look".into(),
                },
                part("pasted"),
            ]),
            message(vec![header("a"), part("a1"), part("a2")]),
            message(vec![header("b"), part("b1")]),
        ];
        assert_eq!(trim_openai_tool_images(&mut messages, 2), 1);
        let urls: Vec<_> = messages
            .iter()
            .flat_map(|message| match &message.content {
                OpenAIContent::Multi(parts) => parts.clone(),
                OpenAIContent::Text(_) => Vec::new(),
            })
            .filter_map(|part| match part {
                OpenAIContentPart::Image { image_url } => Some(image_url.url),
                OpenAIContentPart::Text { .. } => None,
            })
            .collect();
        assert_eq!(urls, ["pasted", "a2", "b1"]);
    }

    #[test]
    fn a_model_that_sees_images_gets_scaled_copies_and_ocr_gets_the_original() {
        let engine = base64::engine::general_purpose::STANDARD;
        let large = engine.encode(png(3200, 1800));
        let small = engine.encode(png(40, 30));
        let request = || {
            vec![AnthropicMessage {
                role: "user".into(),
                content: AnthropicContent::Blocks(vec![
                    ContentBlock::Image {
                        source: crate::native_engine::anthropic_client::ImageSource {
                            source_type: "base64".into(),
                            media_type: "image/png".into(),
                            data: large.clone(),
                        },
                    },
                    ContentBlock::ToolResult {
                        tool_use_id: "t".into(),
                        content: json!([{"type":"image","source":{"type":"base64","media_type":"image/png","data":small.clone()}}]),
                        is_error: None,
                    },
                ]),
            }]
        };
        let size = |data: &str| {
            let image = image::load_from_memory(&engine.decode(data).unwrap()).unwrap();
            (image.width(), image.height())
        };
        let mut model: crate::native_engine::provider_manager::ModelConfig =
            serde_json::from_value(json!({"id":"claude-sonnet-5-5","name":"Sonnet","enabled":true,"supports_web_search":false})).unwrap();
        let mut messages = request();
        prepare_anthropic(&mut messages, &model);
        let AnthropicContent::Blocks(blocks) = &messages[0].content else {
            panic!()
        };
        let ContentBlock::Image { source } = &blocks[0] else {
            panic!()
        };
        assert_eq!(size(&source.data), (1429, 804));
        let ContentBlock::ToolResult { content, .. } = &blocks[1] else {
            panic!()
        };
        assert_eq!(
            content[0]["source"]["data"], small,
            "a small image is sent unchanged"
        );

        model.image_mode = Some("ocr_text".into());
        let mut messages = request();
        prepare_anthropic(&mut messages, &model);
        let AnthropicContent::Blocks(blocks) = &messages[0].content else {
            panic!()
        };
        let ContentBlock::Image { source } = &blocks[0] else {
            panic!()
        };
        assert_eq!(source.data, large, "OCR reads the full-size image");

        let mut messages = vec![OpenAIMessage {
            role: "user".into(),
            content: OpenAIContent::Multi(vec![OpenAIContentPart::Image {
                image_url: ImageUrl {
                    url: format!("data:image/png;base64,{large}"),
                },
            }]),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            provider_content: None,
        }];
        model.image_mode = None;
        prepare_openai(&mut messages, &model);
        let OpenAIContent::Multi(parts) = &messages[0].content else {
            panic!()
        };
        let OpenAIContentPart::Image { image_url } = &parts[0] else {
            panic!()
        };
            assert_eq!(
                size(
                    image_url
                        .url
                        .strip_prefix("data:image/png;base64,")
                        .unwrap()
                ),
                (1429, 804)
            );
    }

    #[test]
    fn omitted_openai_tool_images_collapse_headers_and_include_file_path() {
        let img = |url: &str| OpenAIContentPart::Image {
            image_url: ImageUrl { url: url.into() },
        };
        let mut messages = vec![
            OpenAIMessage {
                role: "tool".into(),
                content: OpenAIContent::Text(
                    "Image file D:/docs/a.png (image/png, 1234 bytes)".into(),
                ),
                tool_calls: None,
                tool_call_id: Some("call-a".into()),
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "tool".into(),
                content: OpenAIContent::Text(
                    "Image file D:/docs/b.png (image/png, 5678 bytes)".into(),
                ),
                tool_calls: None,
                tool_call_id: Some("call-b".into()),
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "user".into(),
                content: OpenAIContent::Multi(vec![
                    OpenAIContentPart::Text {
                        text: "Image content from tool result call-a:".into(),
                    },
                    img("img-a"),
                    OpenAIContentPart::Text {
                        text: "Image content from tool result call-b (D:/docs/b.png):".into(),
                    },
                    img("img-b"),
                ]),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "user".into(),
                content: OpenAIContent::Multi(vec![
                    OpenAIContentPart::Text {
                        text: "Image content from tool result call-c (D:/docs/c.png):".into(),
                    },
                    img("img-c"),
                ]),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
        ];

        assert_eq!(trim_openai_tool_images(&mut messages, 1), 2);
        let OpenAIContent::Multi(parts) = &messages[2].content else {
            panic!("expected Multi parts");
        };
        // Two omitted images collapse from 4 blocks to 2 blocks, each with file path + standard notice.
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert!(matches!(
            &parts[0],
            OpenAIContentPart::Text { text }
                if text == &format!("Image content from tool result call-a (D:/docs/a.png): {OMITTED_TOOL_IMAGE}")
        ));
        assert!(matches!(
            &parts[1],
            OpenAIContentPart::Text { text }
                if text == &format!("Image content from tool result call-b (D:/docs/b.png): {OMITTED_TOOL_IMAGE}")
        ));
        // Idempotent on subsequent requests.
        assert_eq!(trim_openai_tool_images(&mut messages, 1), 0);
    }
}
