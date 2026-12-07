//! `OcrImage`: local PP-OCRv6 recognition of an image file or a crop.
//!
//! The tool is on demand (it is not in `CORE_TOOLS`), so a model loads it with
//! `ToolLoad` before using it. Inference runs in the optional `dc-ocr-worker`
//! process; no image bytes leave the machine because of this tool.

use super::ToolDefinition;
use crate::native_engine::tool_loop::{ocr_stage_label, EngineEvent, OcrProgressEvent};
use crate::ocr::{OcrError, OcrOptions, OcrService, OcrText};
use anyhow::{bail, Context, Result};
use deepseek_code_ocr_protocol::{ErrorCode, Region, WorkerProgress, MAX_IMAGE_BYTES, MAX_SCALE};
use serde_json::{json, Value};
use std::path::Path;
use tokio::sync::mpsc;

tokio::task_local! {
    /// Set by the tool loop for one `OcrImage` call, so the tool can stream
    /// stage updates without changing the `Tool` trait or every other tool.
    static EVENT_TX: mpsc::Sender<EngineEvent>;
}

/// Runs `future` with the turn's event channel available to this tool.
pub(crate) async fn with_event_sender<F: std::future::Future>(
    sender: mpsc::Sender<EngineEvent>,
    future: F,
) -> F::Output {
    EVENT_TX.scope(sender, future).await
}

pub fn definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some(
            "Read text from a local image or a crop region with local PP-OCRv6 OCR".into(),
        ),
        name: "OcrImage".into(),
        description: "Run local OCR (PP-OCRv6, CPU) on an image file and return recognized \
text lines with confidence and quadrilaterals. Use this when a screenshot or image contains \
text you need to read, especially when an earlier OCR transcript says text is small or \
incomplete: pass the saved image path and an optional region, and scale 2-4 to enlarge a small \
crop. The image is read locally and is not uploaded by this tool; only the returned text \
becomes a normal tool result. Recognition can misread look-alike characters, so verify exact \
paths, identifiers, error codes and numbers before relying on them. Paths may be absolute or \
relative to the workspace. Supports PNG, JPEG, GIF and WebP up to 5 MiB. Do not use this for \
PDFs; use Read with pages for text PDFs."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Image file path, absolute or relative to the workspace. OCR transcripts name the saved original image path."
                },
                "region": {
                    "type": "object",
                    "description": "Optional crop in source-image pixels, as {x,y,width,height}. Omit to OCR the whole image.",
                    "properties": {
                        "x": {"type": "integer", "minimum": 0},
                        "y": {"type": "integer", "minimum": 0},
                        "width": {"type": "integer", "minimum": 1},
                        "height": {"type": "integer", "minimum": 1}
                    },
                    "required": ["x", "y", "width", "height"],
                    "additionalProperties": false
                },
                "scale": {
                    "type": "number",
                    "minimum": 1,
                    "maximum": 4,
                    "default": 1,
                    "description": "Upscale the cropped image before recognition. Use 2-4 for very small text."
                },
                "min_confidence": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1,
                    "description": "Drop recognized lines below this mean confidence (default 0.5)."
                },
                "rotate": {
                    "type": "integer",
                    "enum": [0, 90, 180, 270],
                    "description": "Rotate the image clockwise by this many degrees before recognition. Use 90/180/270 for a sideways or upside-down screenshot when no orientation model is installed."
                },
                "auto_rotate": {
                    "type": "boolean",
                    "default": false,
                    "description": "Detect and correct whole-page orientation with the optional doc-orientation model. Ignored when `rotate` is set. Requires the optional model; without it the image is processed as-is."
                },
                "use_layout": {
                    "type": "boolean",
                    "default": false,
                    "description": "Run optional document layout analysis (PP-DocLayoutV4) to return region categories, 4-point polygons, and reading order, and reorder OCR lines by layout reading order. Silently skipped if the model is not installed."
                },
                "use_seal": {
                    "type": "boolean",
                    "default": false,
                    "description": "Run optional seal text detection and curved-text unwrapping (PP-OCRv4 seal det) to recognize circular/curved stamps, returned in `seal_lines`. Combine with `use_layout: true` to focus on detected seal regions. Silently skipped if the model is not installed."
                },
                "use_table": {
                    "type": "boolean",
                    "default": false,
                    "description": "Run optional table structure recognition (SLANet_plus) to return HTML tables (`<table>...</table>`) in `tables`. Combine with `use_layout: true` for multi-region pages. Silently skipped if the model is not installed."
                },
                "use_formula": {
                    "type": "boolean",
                    "default": false,
                    "description": "Run optional mathematical formula recognition (PP-FormulaNet_plus-S) to return LaTeX strings in `formulas`. Combine with `use_layout: true` for multi-region pages. Silently skipped if the model is not installed."
                }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
    }
}

pub async fn execute(input: Value, cwd: &str) -> Result<Value> {
    let raw_path = input["path"]
        .as_str()
        .filter(|path| !path.trim().is_empty())
        .context("path must be a non-empty string")?;
    let service = crate::ocr::service().ok_or_else(|| {
        anyhow::anyhow!(
            "Local OCR is unavailable: install the optional OCR package \
(dc-ocr-worker.exe and ocr/models) next to the executable, or set \
DC_OCR_WORKER and DC_OCR_MODEL_DIR."
        )
    })?;
    // Images saved by the OCR fallback live outside the workspace; the
    // transcript names them, so read exactly those even in the default mode.
    let candidate = if Path::new(raw_path).is_absolute() {
        std::path::PathBuf::from(raw_path)
    } else {
        Path::new(cwd).join(raw_path)
    };
    let resolved = if service.is_source_cache_path(&candidate) {
        candidate
            .canonicalize()
            .with_context(|| format!("cannot resolve image {}", candidate.display()))?
            .to_string_lossy()
            .into_owned()
    } else {
        super::resolve_read_path(raw_path, cwd)?
    };
    let path = Path::new(&resolved);
    let metadata =
        std::fs::metadata(path).with_context(|| format!("cannot read image {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{} is not a file", path.display());
    }
    if metadata.len() as u64 > MAX_IMAGE_BYTES as u64 {
        bail!(
            "{} is {} bytes; OcrImage accepts images up to {} bytes",
            path.display(),
            metadata.len(),
            MAX_IMAGE_BYTES
        );
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("cannot read image {}", path.display()))?;
    let region = parse_region(&input)?;
    let scale = optional_number(&input, "scale")?.unwrap_or(1.0);
    if !(1.0..=MAX_SCALE).contains(&scale) {
        bail!("scale must be between 1 and {MAX_SCALE}");
    }
    let min_confidence = optional_number(&input, "min_confidence")?;
    if let Some(value) = min_confidence {
        if !(0.0..=1.0).contains(&value) {
            bail!("min_confidence must be between 0 and 1");
        }
    }
    let rotate = parse_rotation(&input)?;
    let auto_rotate = match input.get("auto_rotate") {
        None | Some(Value::Null) => false,
        Some(value) => value.as_bool().context("auto_rotate must be a boolean")?,
    };
    let use_layout = match input.get("use_layout") {
        None | Some(Value::Null) => false,
        Some(value) => value.as_bool().context("use_layout must be a boolean")?,
    };
    let use_seal = match input.get("use_seal") {
        None | Some(Value::Null) => false,
        Some(value) => value.as_bool().context("use_seal must be a boolean")?,
    };
    let use_table = match input.get("use_table") {
        None | Some(Value::Null) => false,
        Some(value) => value.as_bool().context("use_table must be a boolean")?,
    };
    let use_formula = match input.get("use_formula") {
        None | Some(Value::Null) => false,
        Some(value) => value.as_bool().context("use_formula must be a boolean")?,
    };
    let options = OcrOptions {
        region,
        scale: Some(scale),
        min_confidence,
        rotate,
        use_doc_ori: auto_rotate.then_some(true),
        use_layout: use_layout.then_some(true),
        use_seal: use_seal.then_some(true),
        use_table: use_table.then_some(true),
        use_formula: use_formula.then_some(true),
        ..OcrOptions::default()
    };
    let mut progress = ToolProgress::from_task_local();
    progress.start();
    let result = progress.recognize(service.as_ref(), &bytes, options).await;
    progress.finish();
    let result = match result {
        Ok(result) => result,
        Err(error) if error.code == ErrorCode::NoText => {
            return Ok(json!({
                "success": true,
                "source": resolved,
                "region": region,
                "scale": scale,
                "text": "",
                "lines": [],
                "note": "No text was detected in this image or region. OCR can miss very small or low-contrast text; try a tighter region with scale 2-4."
            }));
        }
        Err(error) => return Err(anyhow::anyhow!("OCR failed: {}", error.message)),
    };
    let mut note = String::from(
        "Local OCR can misread look-alike characters; verify exact identifiers, paths, numbers and code before relying on them.",
    );
    if let Some(applied) = result.scale.filter(|applied| *applied + 0.01 < scale) {
        note.push_str(&format!(
            " The requested scale {scale} was reduced to {applied} to keep the \
detection input within its pixel budget."
        ));
    }
    let mut payload = json!({
        "success": true,
        "source": resolved,
        "region": result.region,
        "scale": reported_scale(result.scale, scale),
        "width": result.width,
        "height": result.height,
        "text": result.text,
        "lines": result.lines,
        "truncated": result.truncated,
        "pipeline_stages": result.pipeline_stages,
        "note": note
    });
    if let Some(backend) = &result.backend {
        payload["backend"] = json!(backend);
    }
    if let Some(rotation) = result.applied_rotation {
        payload["applied_rotation"] = json!(rotation);
    }
    if !result.layout_regions.is_empty() {
        payload["layout_regions"] = json!(result.layout_regions);
    }
    if !result.seal_lines.is_empty() {
        payload["seal_lines"] = json!(result.seal_lines);
    }
    if !result.tables.is_empty() {
        payload["tables"] = json!(result.tables);
    }
    if !result.formulas.is_empty() {
        payload["formulas"] = json!(result.formulas);
    }
    Ok(payload)
}

/// Sends `ocr_tool` progress through the task-local channel, if the tool loop
/// installed one. Outside a turn (tests, direct calls) it is inert.
struct ToolProgress {
    sender: Option<mpsc::Sender<EngineEvent>>,
    started: bool,
    finished: bool,
}

impl ToolProgress {
    fn from_task_local() -> Self {
        Self {
            sender: EVENT_TX.try_with(|sender| sender.clone()).ok(),
            started: false,
            finished: false,
        }
    }

    fn send(&self, event: OcrProgressEvent) {
        if let Some(sender) = &self.sender {
            let _ = sender.try_send(EngineEvent::OcrProgress(event));
        }
    }

    fn start(&mut self) {
        if self.sender.is_none() || self.started {
            return;
        }
        self.started = true;
        self.send(OcrProgressEvent::new(
            "ocr_tool",
            "starting",
            "Running local OCR on the image...",
        ));
    }

    async fn recognize(
        &mut self,
        service: &OcrService,
        bytes: &[u8],
        options: OcrOptions,
    ) -> std::result::Result<OcrText, OcrError> {
        let Some(sender) = self.sender.clone() else {
            return service.recognize_with(bytes, options).await;
        };
        let mut on_worker = |frame: WorkerProgress| {
            let label = ocr_stage_label(&frame.stage);
            let message = if frame.total > 0 {
                format!("Local OCR: {label} {}/{}", frame.current, frame.total)
            } else {
                format!("Local OCR: {label}")
            };
            let event = OcrProgressEvent::new("ocr_tool", frame.stage, message)
                .with_counts(frame.current, frame.total)
                .with_backend(frame.backend);
            let _ = sender.try_send(EngineEvent::OcrProgress(event));
        };
        let result = service
            .recognize_with_progress(bytes, options, &mut on_worker)
            .await;
        if let Err(error) = &result {
            let _ = sender.try_send(EngineEvent::OcrProgress(OcrProgressEvent::new(
                "ocr_tool",
                "failed",
                format!("Local OCR failed: {}", error.message),
            )));
        }
        result
    }

    fn finish(&mut self) {
        if !self.started || self.finished {
            return;
        }
        self.finished = true;
        self.send(OcrProgressEvent::finished("ocr_tool", "Local OCR finished"));
    }
}

impl Drop for ToolProgress {
    fn drop(&mut self) {
        // A panic or an early return must not leave a progress banner behind.
        self.finish();
    }
}

/// Validates the explicit clockwise rotation, if the caller supplied one.
fn parse_rotation(input: &Value) -> Result<Option<u16>> {
    let Some(value) = input.get("rotate").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let degrees = value
        .as_u64()
        .context("rotate must be an integer number of degrees")?;
    let degrees = u16::try_from(degrees).context("rotate is out of range")?;
    if !matches!(degrees, 0 | 90 | 180 | 270) {
        bail!("rotate must be 0, 90, 180 or 270 degrees");
    }
    Ok(Some(degrees))
}

/// The scale reported to the model: the worker's effective value, or the
/// requested value when a cached full-image result carries none.
fn reported_scale(effective: Option<f32>, requested: f32) -> f32 {
    effective.unwrap_or(requested)
}

fn parse_region(input: &Value) -> Result<Option<Region>> {
    let Some(value) = input.get("region").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let x = region_component(value, "x")?;
    let y = region_component(value, "y")?;
    let width = region_component(value, "width")?;
    let height = region_component(value, "height")?;
    if width == 0 || height == 0 {
        bail!("region.width and region.height must be positive");
    }
    Ok(Some(Region {
        x,
        y,
        width,
        height,
    }))
}

fn region_component(value: &Value, key: &str) -> Result<u32> {
    let number = value
        .get(key)
        .and_then(Value::as_u64)
        .with_context(|| format!("region.{key} must be a non-negative integer"))?;
    u32::try_from(number).with_context(|| format!("region.{key} is too large"))
}

fn optional_number(input: &Value, key: &str) -> Result<Option<f32>> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .map(|number| Some(number as f32))
            .with_context(|| format!("{key} must be a number")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_is_deferred_and_names_the_tool() {
        let definition = definition();
        assert_eq!(definition.name, "OcrImage");
        assert!(!crate::services::customization::is_core_tool("OcrImage"));
        assert!(definition.summary.is_some());
        assert_eq!(definition.input_schema["required"], json!(["path"]));
    }

    #[test]
    fn the_tool_is_listed_for_tool_load_instead_of_every_request() {
        use crate::services::customization::Customization;
        let customization = Customization::default();
        let loading = customization.loading("OcrImage");
        assert!(!loading.enabled, "OcrImage must not load by default");
        assert!(loading.on_demand, "OcrImage must be loadable with ToolLoad");
        let (builtin, _) = crate::native_engine::tool_loop::loadable_tool_lists(
            &customization,
            &crate::tools::get_tool_definitions(),
            &[],
            &std::collections::BTreeMap::new(),
            None,
        );
        let listed = builtin
            .iter()
            .find(|(name, _)| name == "OcrImage")
            .expect("OcrImage should be in the loadable catalog");
        assert!(listed.1.contains("OCR"), "{}", listed.1);
        // The runnable definition is present too, so ToolLoad can find it by
        // exact name and the async dispatcher can execute it.
        assert!(crate::tools::get_tool_definitions()
            .iter()
            .any(|definition| definition.name == "OcrImage"));
    }

    #[test]
    fn region_parsing_requires_positive_integer_sizes() {
        let region = parse_region(&json!({
            "region": {"x": 10, "y": 20, "width": 300, "height": 40}
        }))
        .unwrap()
        .unwrap();
        assert_eq!(
            region,
            Region {
                x: 10,
                y: 20,
                width: 300,
                height: 40
            }
        );
        assert!(parse_region(&json!({})).unwrap().is_none());
        assert!(parse_region(&json!({"region": null})).unwrap().is_none());
        assert!(parse_region(&json!({
            "region": {"x": 0, "y": 0, "width": 0, "height": 10}
        }))
        .is_err());
        assert!(parse_region(&json!({
            "region": {"x": -1, "y": 0, "width": 10, "height": 10}
        }))
        .is_err());
    }

    #[test]
    fn cached_full_image_results_report_the_requested_scale() {
        assert_eq!(reported_scale(None, 1.0), 1.0);
        assert_eq!(reported_scale(None, 2.0), 2.0);
        assert_eq!(reported_scale(Some(1.87), 2.0), 1.87);
    }

    #[test]
    fn rotation_accepts_only_right_angles() {
        assert_eq!(parse_rotation(&json!({})).unwrap(), None);
        assert_eq!(parse_rotation(&json!({ "rotate": null })).unwrap(), None);
        for degrees in [0u16, 90, 180, 270] {
            assert_eq!(
                parse_rotation(&json!({ "rotate": degrees })).unwrap(),
                Some(degrees)
            );
        }
        for invalid in [json!(45), json!(360), json!(-90), json!("90")] {
            assert!(parse_rotation(&json!({ "rotate": invalid })).is_err());
        }
    }

    #[test]
    fn optional_numbers_are_validated() {
        assert_eq!(
            optional_number(&json!({"scale": 2}), "scale").unwrap(),
            Some(2.0)
        );
        assert_eq!(optional_number(&json!({}), "scale").unwrap(), None);
        assert!(optional_number(&json!({"scale": "two"}), "scale").is_err());
    }

    #[test]
    fn tool_progress_is_inert_without_a_turn_channel() {
        assert!(ToolProgress::from_task_local().sender.is_none());
    }

    #[tokio::test]
    async fn tool_progress_reports_start_and_done_through_the_task_local_channel() {
        let (sender, mut receiver) = mpsc::channel(8);
        with_event_sender(sender, async {
            let mut progress = ToolProgress::from_task_local();
            assert!(progress.sender.is_some());
            progress.start();
            progress.finish();
        })
        .await;
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if let EngineEvent::OcrProgress(progress) = event {
                events.push(progress);
            }
        }
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].phase, "ocr_tool");
        assert_eq!(events[0].stage, "starting");
        assert!(!events[0].done);
        assert_eq!(events[1].stage, "done");
        assert!(events[1].done);
    }
}
