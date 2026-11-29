//! Model loading, pinned artifact validation, and the det → crop → rec flow.

use crate::det::{self, DetBox};
use crate::geometry::{
    apply_vertical_padding, crop_quad, det_input, det_input_size, map_boxes_to_original,
    resize_bicubic, resize_within_bounds, Quad, Transform,
};
use crate::ep;
use crate::image_input::BgrImage;
use crate::rec::Recognizer;
use anyhow::{bail, Context, Result};
use deepseek_code_ocr_protocol::MAX_DET_PIXELS;
use ort::session::Session;
use ort::value::Tensor;
use sha2::{Digest, Sha256};
use std::path::Path;

pub const DET_FILE: &str = "PP-OCRv6_det_small.onnx";
pub const REC_FILE: &str = "PP-OCRv6_rec_small.onnx";
pub const DET_BYTES: usize = 9_929_594;
pub const REC_BYTES: usize = 21_234_383;
pub const DET_SHA256: &str = "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f";
pub const REC_SHA256: &str = "6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884";

const DET_LIMIT_SIDE: usize = 736;
const OUTER_MAX_SIDE: usize = 2000;
const OUTER_MIN_SIDE: usize = 30;
const VERTICAL_MIN_HEIGHT: usize = 30;
const WIDTH_HEIGHT_RATIO: f64 = 8.0;
pub const DEFAULT_MIN_CONFIDENCE: f32 = 0.5;

#[derive(Debug, Clone)]
pub struct OcrLine {
    pub text: String,
    pub confidence: f32,
    pub quad: Quad,
    pub det_score: f32,
}

#[derive(Debug, Clone)]
pub struct OcrOutput {
    pub lines: Vec<OcrLine>,
    pub dropped_low_confidence: usize,
    /// Upscale actually applied after the detection budget was accounted for.
    pub scale: f64,
}

#[derive(Debug)]
pub enum PipelineError {
    NoText,
    Limit(String),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for PipelineError {
    fn from(error: anyhow::Error) -> Self {
        PipelineError::Other(error)
    }
}

pub struct Pipeline {
    det: Session,
    rec: Recognizer,
    backend: ep::Backend,
    /// Aligned detection-input pixel cap from the host budget.
    max_det_pixels: u64,
}

impl Pipeline {
    pub fn load(
        model_dir: &Path,
        intra_threads: usize,
        backend: ep::BackendPreference,
        rec_batch_size: usize,
        max_det_pixels: u64,
        runtime_dir: Option<&Path>,
    ) -> Result<Self> {
        let det_bytes = verified_artifact(&model_dir.join(DET_FILE), DET_BYTES, DET_SHA256)
            .context("detection model failed verification")?;
        let rec_bytes = verified_artifact(&model_dir.join(REC_FILE), REC_BYTES, REC_SHA256)
            .context("recognition model failed verification")?;
        let (det, rec_session, backend) = ep::build_sessions(
            &det_bytes,
            &rec_bytes,
            intra_threads,
            backend,
            runtime_dir,
        )?;
        let rec = Recognizer::from_session(rec_session, rec_batch_size)?;
        Ok(Self {
            det,
            rec,
            backend,
            max_det_pixels: max_det_pixels.clamp(1_048_576, MAX_DET_PIXELS),
        })
    }

    /// The provider that actually created the sessions.
    pub fn backend(&self) -> &'static str {
        self.backend.as_str()
    }

    pub fn recognize(
        &mut self,
        image: BgrImage,
        min_confidence: Option<f32>,
        scale: f32,
    ) -> std::result::Result<OcrOutput, PipelineError> {
        let (width, height) = (image.width, image.height);
        let (working, transform) = resize_within_bounds(image, OUTER_MIN_SIDE, OUTER_MAX_SIDE);
        let (working, transform) =
            apply_vertical_padding(working, transform, WIDTH_HEIGHT_RATIO, VERTICAL_MIN_HEIGHT);
        // Upscale after the reference bounds pass. Doing it before would let
        // the 2000-pixel long-side shrink cancel the requested extra detail.
        // The requested factor is capped here so the aligned detection input
        // stays inside `MAX_DET_PIXELS`; the effective value goes back to the
        // host instead of failing after allocating the tensor.
        let scale = fit_scale(
            working.width,
            working.height,
            f64::from(scale.max(1.0)),
            self.max_det_pixels,
        )?;
        let (working, transform) = if scale > 1.0 {
            let scaled_width = (working.width as f64 * scale).round().max(1.0) as usize;
            let scaled_height = (working.height as f64 * scale).round().max(1.0) as usize;
            (
                resize_bicubic(&working, scaled_width, scaled_height),
                Transform { scale, ..transform },
            )
        } else {
            (working, transform)
        };
        let Some((expected_width, expected_height)) =
            det_input_size(working.width, working.height, DET_LIMIT_SIDE)
        else {
            return Err(PipelineError::NoText);
        };
        if (expected_width as u64).saturating_mul(expected_height as u64) > self.max_det_pixels {
            return Err(PipelineError::Limit(format!(
                "detection input {expected_width}x{expected_height} exceeds {} pixels",
                self.max_det_pixels
            )));
        }
        let Some((tensor_data, input_width, input_height)) = det_input(&working, DET_LIMIT_SIDE)
        else {
            return Err(PipelineError::NoText);
        };
        debug_assert_eq!(
            (input_width, input_height),
            (expected_width, expected_height)
        );
        let input = Tensor::from_array(([1usize, 3, input_height, input_width], tensor_data))
            .map_err(|error| PipelineError::Other(anyhow::anyhow!(error)))?;
        let outputs = self
            .det
            .run(ort::inputs!["x" => input])
            .context("detection inference failed")?;
        let output = outputs
            .get("fetch_name_0")
            .or_else(|| outputs.get("output"))
            .context("detection model returned no output")
            .map_err(PipelineError::Other)?;
        let (shape, probabilities) = output
            .try_extract_tensor::<f32>()
            .context("detection output is not float32")
            .map_err(PipelineError::Other)?;
        let dims = shape.as_ref();
        if dims.len() != 4 || dims[0] as usize != 1 || dims[1] as usize != 1 {
            return Err(PipelineError::Other(anyhow::anyhow!(
                "unexpected detection output shape {dims:?}"
            )));
        }
        let (map_height, map_width) = (dims[2] as usize, dims[3] as usize);
        if probabilities.len() < map_height * map_width {
            return Err(PipelineError::Other(anyhow::anyhow!(
                "detection output is shorter than its shape"
            )));
        }
        let boxes = det::detect(
            &probabilities[..map_height * map_width],
            map_width,
            map_height,
            working.width,
            working.height,
        );
        if boxes.is_empty() {
            return Err(PipelineError::NoText);
        }

        let crops: Vec<BgrImage> = boxes
            .iter()
            .map(|item| crop_quad(&working, &item.quad))
            .collect();
        let (recognized, dropped_low_confidence) = self
            .rec
            .recognize(&crops, min_confidence.unwrap_or(DEFAULT_MIN_CONFIDENCE))?;

        let quads: Vec<Quad> = boxes.iter().map(|item| item.quad).collect();
        let mapped = map_boxes_to_original(&mut quads.clone(), transform, width, height);
        let mut lines = Vec::new();
        for ((item, text), quad) in boxes.iter().zip(recognized).zip(mapped) {
            if text.0.is_empty() {
                continue;
            }
            lines.push(OcrLine {
                text: text.0,
                confidence: text.1,
                quad,
                det_score: item.score,
            });
        }
        if lines.is_empty() {
            return Err(PipelineError::NoText);
        }
        Ok(OcrOutput {
            lines,
            dropped_low_confidence,
            scale,
        })
    }
}

/// Largest scale not above `requested` whose aligned detection input fits
/// `max_det_pixels`. The detection tensor is allocated before inference, so an
/// upscale that cannot fit must be reduced here, before `det_input` allocates
/// anything. `Err` means even the unscaled image does not fit.
fn fit_scale(
    width: usize,
    height: usize,
    requested: f64,
    max_det_pixels: u64,
) -> Result<f64, PipelineError> {
    let requested = requested.max(1.0);
    let fits = |scale: f64| {
        let scaled_width = (width as f64 * scale).round().max(1.0) as usize;
        let scaled_height = (height as f64 * scale).round().max(1.0) as usize;
        det_input_size(scaled_width, scaled_height, DET_LIMIT_SIDE).is_some_and(
            |(det_width, det_height)| {
                (det_width as u64).saturating_mul(det_height as u64) <= max_det_pixels
            },
        )
    };
    if fits(requested) {
        return Ok(requested);
    }
    let (det_width, det_height) =
        det_input_size(width, height, DET_LIMIT_SIDE).unwrap_or((width, height));
    if !fits(1.0) {
        return Err(PipelineError::Limit(format!(
            "detection input {det_width}x{det_height} exceeds {max_det_pixels} pixels"
        )));
    }
    let (mut low, mut high) = (1.0f64, requested);
    for _ in 0..32 {
        let middle = (low + high) / 2.0;
        if fits(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    Ok(low)
}

fn verified_artifact(path: &Path, expected_bytes: usize, expected_sha256: &str) -> Result<Vec<u8>> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("cannot read OCR artifact {}", path.display()))?;
    if bytes.len() != expected_bytes {
        bail!(
            "{} has {} bytes, expected {expected_bytes}",
            path.display(),
            bytes.len()
        );
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != expected_sha256 {
        bail!(
            "{} has SHA-256 {digest}, expected {expected_sha256}",
            path.display()
        );
    }
    Ok(bytes)
}

impl From<DetBox> for Quad {
    fn from(item: DetBox) -> Self {
        item.quad
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_requested_scale_is_capped_to_the_detection_budget() {
        // 1200x1000 at scale 2 would align to 2400x2016 (4.8 MP); the largest
        // fitting factor is used instead of failing after allocating it.
        let scale = fit_scale(1200, 1000, 2.0, MAX_DET_PIXELS).unwrap();
        assert!(scale > 1.5 && scale < 2.0, "{scale}");
        let scaled_width = (1200.0 * scale).round() as usize;
        let scaled_height = (1000.0 * scale).round() as usize;
        let (det_width, det_height) =
            det_input_size(scaled_width, scaled_height, DET_LIMIT_SIDE).unwrap();
        assert!((det_width as u64) * (det_height as u64) <= MAX_DET_PIXELS);
        assert_eq!(fit_scale(1200, 1000, 1.0, MAX_DET_PIXELS).unwrap(), 1.0);
        // The low tier's 2.5 MP cap still admits a 1200x1000 screenshot at 1x.
        assert_eq!(fit_scale(1200, 1000, 1.0, 2_621_440).unwrap(), 1.0);
    }

    #[test]
    fn an_unscaled_image_that_cannot_fit_is_rejected_before_detection() {
        // A very tall thin image grows the short side to the detection limit,
        // producing an input far above the budget even without upscaling.
        assert!(matches!(
            fit_scale(32, 2016, 1.0, MAX_DET_PIXELS),
            Err(PipelineError::Limit(_))
        ));
        assert_eq!(fit_scale(2000, 2000, 1.0, MAX_DET_PIXELS).unwrap(), 1.0);
    }
}
