//! Model loading, pinned artifact validation, and the det → crop → rec flow.

use crate::det::{self, DetBox};
use crate::geometry::{
    apply_vertical_padding, crop_quad, det_input, map_boxes_to_original, resize_bicubic,
    resize_within_bounds, Quad, Transform,
};
use crate::image_input::BgrImage;
use crate::rec::Recognizer;
use anyhow::{bail, Context, Result};
use deepseek_code_ocr_protocol::{MAX_DET_PIXELS, MAX_PROCESSED_PIXELS};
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
    pub width: u32,
    pub height: u32,
    pub lines: Vec<OcrLine>,
    pub dropped_low_confidence: usize,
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
}

impl Pipeline {
    pub fn load(model_dir: &Path, intra_threads: usize) -> Result<Self> {
        let det_bytes = verified_artifact(&model_dir.join(DET_FILE), DET_BYTES, DET_SHA256)
            .context("detection model failed verification")?;
        let rec_bytes = verified_artifact(&model_dir.join(REC_FILE), REC_BYTES, REC_SHA256)
            .context("recognition model failed verification")?;

        let det = Session::builder()?
            .with_parallel_execution(false)?
            .with_intra_threads(intra_threads)?
            .commit_from_memory(&det_bytes)
            .context("failed to create detection session")?;
        let rec = Recognizer::load(&rec_bytes, intra_threads)?;
        Ok(Self { det, rec })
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
        let scale = f64::from(scale.max(1.0));
        let (working, transform) = if scale > 1.0 {
            let scaled_width = (working.width as f64 * scale).round().max(1.0) as usize;
            let scaled_height = (working.height as f64 * scale).round().max(1.0) as usize;
            if (scaled_width as u64).saturating_mul(scaled_height as u64) > MAX_PROCESSED_PIXELS {
                return Err(PipelineError::Limit(format!(
                    "scaled image {scaled_width}x{scaled_height} exceeds {MAX_PROCESSED_PIXELS} pixels; use a smaller region or scale"
                )));
            }
            (
                resize_bicubic(&working, scaled_width, scaled_height),
                Transform { scale, ..transform },
            )
        } else {
            (working, transform)
        };
        let Some((tensor_data, input_width, input_height)) = det_input(&working, DET_LIMIT_SIDE)
        else {
            return Err(PipelineError::NoText);
        };
        if (input_width as u64).saturating_mul(input_height as u64) > MAX_DET_PIXELS {
            return Err(PipelineError::Limit(format!(
                "detection input {input_width}x{input_height} exceeds {MAX_DET_PIXELS} pixels"
            )));
        }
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
            width: width as u32,
            height: height as u32,
            lines,
            dropped_low_confidence,
        })
    }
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
