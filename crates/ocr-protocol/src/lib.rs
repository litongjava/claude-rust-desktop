//! Wire format between the host and `dc-ocr-worker`.
//!
//! A request is a fixed 8-byte prefix (header length, payload length; both
//! little-endian `u32`) followed by a JSON header and the raw image bytes.
//! Image bytes are never embedded in JSON, so a base64 copy of the image is
//! not created again on the host side. The response is a single JSON line.

use serde::{Deserialize, Serialize};

/// Upper bound for an OCR image accepted by the worker (5 MiB, matching the
/// existing single-image limit).
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// Maximum decoded pixel count before det preprocessing.
pub const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
/// Maximum area of the aligned detection input.
///
/// The outer resize can produce a square 2016x2016 image (4,064,256 pixels), so
/// a 3 MiB cap would reject valid near-square screenshots before detection.
pub const MAX_DET_PIXELS: u64 = 4 * 1024 * 1024;
/// Largest upscale factor accepted for a cropped OCR region. The worker may
/// apply a smaller factor so the aligned detection input stays within
/// [`MAX_DET_PIXELS`]; the response reports the factor actually applied.
pub const MAX_SCALE: f32 = 4.0;
/// Maximum number of recognized lines returned for one image.
pub const MAX_LINES: usize = 200;
/// Maximum UTF-8 bytes of recognized text returned for one image.
pub const MAX_TEXT_BYTES: usize = 32 * 1024;
/// Bumped whenever preprocessing or postprocessing changes.
pub const PIPELINE_VERSION: u32 = 1;
/// Round-trip protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_op")]
    pub op: String,
    #[serde(default)]
    pub image_sha256: Option<String>,
    /// Optional per-request override for low-confidence line filtering.
    #[serde(default)]
    pub min_confidence: Option<f32>,
    /// Optional crop in source-image pixels before recognition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<Region>,
    /// Optional upscale of the cropped image before recognition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
}

/// An axis-aligned crop in source-image pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

fn default_version() -> u32 {
    PROTOCOL_VERSION
}

fn default_op() -> String {
    "ocr".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Source image width in pixels. A requested crop does not change it;
    /// `region` names the crop and `lines[].quad` stays in these coordinates.
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Source image height in pixels, see [`Response::width`].
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Line>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub dropped_low_confidence: usize,
    /// Effective crop after clamping to the source image, when one was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<Region>,
    /// Upscale actually applied, when one was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    /// Execution provider that produced the result: `cpu`, `directml`, `cuda`,
    /// `openvino-npu`, `openvino-gpu` or `qnn`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

impl Response {
    pub fn failure(id: u64, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            error: Some(ErrorBody {
                code,
                message: message.into(),
            }),
            width: None,
            height: None,
            lines: Vec::new(),
            text: None,
            truncated: false,
            dropped_low_confidence: 0,
            region: None,
            scale: None,
            elapsed_ms: None,
            backend: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unavailable,
    ModelMismatch,
    UnsupportedInput,
    LimitExceeded,
    NoText,
    Cancelled,
    Timeout,
    WorkerCrashed,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Line {
    pub text: String,
    pub confidence: f32,
    /// Four points in source-image pixels, ordered top-left, top-right,
    /// bottom-right, bottom-left.
    pub quad: [[f32; 2]; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub det_score: Option<f32>,
}

impl Response {
    pub fn is_error(&self) -> bool {
        !self.ok
    }
}

/// Applies the per-image text budget on whole lines. Returns the joined text,
/// the number of lines that fit, and whether any line was dropped, so the
/// caller can keep its `lines` array consistent with `text`.
pub fn bounded_text(lines: &[Line], max_bytes: usize) -> (String, usize, bool) {
    let mut text = String::new();
    for (index, line) in lines.iter().enumerate() {
        let line_len = line.text.len() + 1;
        if text.len() + line_len > max_bytes {
            return (text.trim_end_matches('\n').to_owned(), index, true);
        }
        text.push_str(&line.text);
        text.push('\n');
    }
    (text.trim_end_matches('\n').to_owned(), lines.len(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_text_cuts_whole_lines_only() {
        let lines = vec![
            Line {
                text: "abc".into(),
                confidence: 0.9,
                quad: [[0.0, 0.0]; 4],
                det_score: None,
            },
            Line {
                text: "def".into(),
                confidence: 0.9,
                quad: [[0.0, 0.0]; 4],
                det_score: None,
            },
        ];
        assert_eq!(bounded_text(&lines, 4), ("abc".into(), 1, true));
        assert_eq!(bounded_text(&lines, 8), ("abc\ndef".into(), 2, false));
    }
}
