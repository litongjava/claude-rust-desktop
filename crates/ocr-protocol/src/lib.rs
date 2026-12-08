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
    /// Whole-page 4-class orientation correction (0/90/180/270) before
    /// detection. Requires the optional `PP-LCNet_x1_0_doc_ori.onnx` model; a
    /// missing model is skipped, not an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_doc_ori: Option<bool>,
    /// Per-line 2-class orientation correction (0/180) before recognition.
    /// Requires the optional text-line classifier model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_cls: Option<bool>,
    /// Optional UVDoc unwarp stage. Skipped while no unwarp model is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_unwarp: Option<bool>,
    /// Optional whole-page layout analysis (`PP-DocLayoutV4.onnx`), returning
    /// region categories, reading order, and 4-point polygons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_layout: Option<bool>,
    /// Optional seal text detection and curved-text unwrapping
    /// (`PP-OCRv4_server_seal_det.onnx`), recognizing curved official stamps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_seal: Option<bool>,
    /// Optional table structure recognition (`SLANet_plus.onnx`), returning
    /// `<table>...</table>` HTML for detected table regions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_table: Option<bool>,
    /// Optional mathematical formula recognition (`PP-FormulaNet_plus-S.onnx`),
    /// returning LaTeX strings for detected formula regions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_formula: Option<bool>,
    /// Explicit clockwise rotation (0, 90, 180 or 270 degrees) applied before
    /// detection. Takes priority over `use_doc_ori`. Any other value is
    /// rejected with `unsupported_input`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<u16>,
    /// PDF to render when `op == "ocr_pdf_page"`. The binary payload is empty,
    /// so a large PDF is never copied through the stdin pipe. The worker opens
    /// the path itself with a Unicode-aware, seek-based file access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_path: Option<String>,
    /// 1-based PDF page number for `op == "ocr_pdf_page"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// Rendering resolution for `op == "ocr_pdf_page"`, in dots per inch. The
    /// worker clamps it to `72..=300` and may downscale oversized pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<u16>,
    /// Optional PNG path where the worker saves the upright rendered page image
    /// (best-effort) so callers can reference or inspect it later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_image_path: Option<String>,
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
    /// Clockwise rotation actually applied before detection. `None` when the
    /// image was processed upright.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_rotation: Option<u16>,
    /// Stages executed for this request, in order: `rotate` and/or `doc_ori`,
    /// then `det`, then optional `cls`, then `rec`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipeline_stages: Vec<String>,
    /// Optional document layout regions from `PP-DocLayoutV4.onnx`, sorted in
    /// reading order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout_regions: Vec<LayoutRegion>,
    /// Optional seal text lines recognized after curved-text unwrapping
    /// (`PP-OCRv4_server_seal_det.onnx`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seal_lines: Vec<SealLine>,
    /// Optional recognized tables (`SLANet_plus.onnx`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<TableResult>,
    /// Optional recognized mathematical formulas (`PP-FormulaNet_plus-S.onnx`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formulas: Vec<FormulaResult>,
    /// Path where the upright rendered page image was saved, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_image_path: Option<String>,
}

/// One recognized table region with its HTML representation and 4-point
/// polygon in source image pixel coordinates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TableResult {
    pub html: String,
    pub score: f32,
    pub polygon: [[f32; 2]; 4],
}

/// One recognized mathematical formula region with its LaTeX string and
/// 4-point polygon in source image pixel coordinates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FormulaResult {
    pub latex: String,
    pub kind: String,
    pub polygon: [[f32; 2]; 4],
}

/// One recognized text line from a seal/stamp region with its multi-point
/// contour polygon in source image pixel coordinates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SealLine {
    pub text: String,
    pub confidence: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub det_score: Option<f32>,
    pub polygon: Vec<[f32; 2]>,
}

/// One detected document layout region with its category, reading order, and
/// 4-point polygon in source image pixel coordinates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayoutRegion {
    pub label: String,
    pub score: f32,
    pub order: usize,
    pub polygon: [[f32; 2]; 4],
}

/// A streamed progress frame written before the final response line.
///
/// The `type` field distinguishes it from a [`Response`], which has no `type`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerProgress {
    /// Always `"progress"`.
    #[serde(rename = "type")]
    pub kind: String,
    pub id: u64,
    /// `orienting`, `detecting`, `classifying`, `recognizing`, or `rendering`
    /// for a PDF page before recognition.
    pub stage: String,
    pub current: usize,
    pub total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

impl WorkerProgress {
    pub fn new(id: u64, stage: impl Into<String>, current: usize, total: usize) -> Self {
        Self {
            kind: "progress".into(),
            id,
            stage: stage.into(),
            current,
            total,
            backend: None,
        }
    }

    pub fn with_backend(mut self, backend: Option<String>) -> Self {
        self.backend = backend;
        self
    }
}

/// Capability tag attached to `ErrorCode::Unavailable` when optional PDFium
/// library acquisition fails while the worker and ONNX models remain healthy.
pub const CAPABILITY_PDFIUM: &str = "pdfium";

impl Response {
    pub fn failure(id: u64, code: ErrorCode, message: impl Into<String>) -> Self {
        Self::failure_with_capability(id, code, message, None)
    }

    pub fn failure_with_capability(
        id: u64,
        code: ErrorCode,
        message: impl Into<String>,
        capability: Option<String>,
    ) -> Self {
        Self {
            id,
            ok: false,
            error: Some(ErrorBody {
                code,
                message: message.into(),
                capability,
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
            applied_rotation: None,
            pipeline_stages: Vec::new(),
            layout_regions: Vec::new(),
            seal_lines: Vec::new(),
            tables: Vec::new(),
            formulas: Vec::new(),
            saved_image_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<String>,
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
    fn old_request_headers_still_parse_without_pipeline_fields() {
        let request: Request = serde_json::from_str(r#"{"id":7,"version":1,"op":"ocr"}"#).unwrap();
        assert!(request.rotate.is_none());
        assert!(request.use_doc_ori.is_none());
        assert!(request.use_cls.is_none());
        assert!(request.use_unwarp.is_none());
        assert!(request.pdf_path.is_none());
        assert!(request.page.is_none());
        assert!(request.dpi.is_none());
    }

    #[test]
    fn pdf_page_fields_round_trip_and_the_payload_stays_empty() {
        let request = Request {
            id: 9,
            version: PROTOCOL_VERSION,
            op: "ocr_pdf_page".into(),
            image_sha256: None,
            min_confidence: None,
            region: None,
            scale: None,
            use_doc_ori: None,
            use_cls: None,
            use_unwarp: None,
            use_layout: None,
            use_seal: None,
            use_table: None,
            use_formula: None,
            rotate: None,
            pdf_path: Some(r"C:\文档\河南省自然资源厅\报告.pdf".into()),
            page: Some(27),
            dpi: Some(150),
            save_image_path: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"op\":\"ocr_pdf_page\""), "{json}");
        assert!(json.contains("\"page\":27"), "{json}");
        assert!(json.contains("\"dpi\":150"), "{json}");
        let parsed: Request = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.pdf_path.as_deref(), request.pdf_path.as_deref());
        assert_eq!(parsed.page, Some(27));
        assert_eq!(parsed.dpi, Some(150));
        // An image request serializes exactly as before: the PDF fields are
        // absent, not null.
        let image_request = Request {
            pdf_path: None,
            page: None,
            dpi: None,
            ..parsed.clone()
        };
        let json = serde_json::to_string(&image_request).unwrap();
        assert!(!json.contains("pdf_path"), "{json}");
        assert!(!json.contains("\"page\""), "{json}");
        assert!(!json.contains("\"dpi\""), "{json}");
    }

    #[test]
    fn pipeline_fields_round_trip_and_stay_optional() {
        let request = Request {
            id: 1,
            version: PROTOCOL_VERSION,
            op: "ocr".into(),
            image_sha256: None,
            min_confidence: None,
            region: None,
            scale: None,
            use_doc_ori: Some(true),
            use_cls: Some(true),
            use_unwarp: None,
            use_layout: None,
            use_seal: None,
            use_table: None,
            use_formula: None,
            rotate: Some(90),
            pdf_path: None,
            page: None,
            dpi: None,
            save_image_path: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"rotate\":90"));
        assert!(json.contains("\"use_doc_ori\":true"));
        assert!(!json.contains("use_unwarp"), "{json}");
        let parsed: Request = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.rotate, Some(90));
        assert_eq!(parsed.use_doc_ori, Some(true));
    }

    #[test]
    fn progress_frames_are_distinguishable_from_responses() {
        let progress = WorkerProgress::new(5, "recognizing", 2, 4).with_backend(Some("cpu".into()));
        let json = serde_json::to_string(&progress).unwrap();
        assert!(json.contains("\"type\":\"progress\""), "{json}");
        assert!(json.contains("\"stage\":\"recognizing\""), "{json}");
        let parsed: WorkerProgress = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, 5);
        assert_eq!((parsed.current, parsed.total), (2, 4));
        // A final response carries no `type`, so the two never collide.
        let response = Response::failure(5, ErrorCode::NoText, "none");
        let json = serde_json::to_string(&response).unwrap();
        assert!(!json.contains("\"type\""), "{json}");
        assert!(!json.contains("\"capability\""), "{json}");
    }

    #[test]
    fn error_capability_is_optional_on_the_wire() {
        let legacy = r#"{"id":9,"ok":false,"error":{"code":"unavailable","message":"old worker"}}"#;
        let parsed: Response = serde_json::from_str(legacy).unwrap();
        let error = parsed.error.unwrap();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.capability, None);

        let tagged = Response::failure_with_capability(
            10,
            ErrorCode::Unavailable,
            "missing pdfium",
            Some(CAPABILITY_PDFIUM.to_owned()),
        );
        let wire = serde_json::to_string(&tagged).unwrap();
        assert!(wire.contains("\"capability\":\"pdfium\""), "{wire}");
        let roundtrip: Response = serde_json::from_str(&wire).unwrap();
        assert_eq!(
            roundtrip.error.unwrap().capability.as_deref(),
            Some(CAPABILITY_PDFIUM)
        );
    }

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
