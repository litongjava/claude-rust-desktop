//! Model loading, pinned artifact validation, and the det → crop → rec flow.

use crate::cls::TextlineOrientation;
use crate::det::{self, DetBox};
use crate::doc_ori::DocOrientation;
use crate::ep;
use crate::formula::FormulaRecognizer;
use crate::geometry::{
    apply_vertical_padding, crop_quad, det_input, det_input_size, map_boxes_to_original,
    resize_bicubic, resize_bilinear, resize_within_bounds, rotate_image_cw, unrotate_quad, Quad,
    Transform,
};
use crate::image_input::BgrImage;
use crate::layout::{region_order_for_point, DocLayout};
use crate::rec::Recognizer;
use crate::seal::SealDetector;
use crate::table::{assemble_table_html, RawTable, TableRecognizer};
use crate::unwarp::DocUnwarp;
use anyhow::{bail, Context, Result};
use deepseek_code_ocr_protocol::{
    FormulaResult, LayoutRegion, SealLine, TableResult, MAX_DET_PIXELS,
};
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
    /// Clockwise rotation applied before detection.
    pub applied_rotation: Option<u16>,
    /// Stages executed, in order: `rotate`/`doc_ori`, optional `unwarp`,
    /// optional `layout`, optional `seal`, optional `table`, optional `formula`,
    /// `det`, optional `cls`, `rec`.
    pub pipeline_stages: Vec<String>,
    /// Optional layout regions from `PP-DocLayoutV4.onnx` in reading order.
    pub layout_regions: Vec<LayoutRegion>,
    /// Optional seal text lines recognized after curved-text unwrapping.
    pub seal_lines: Vec<SealLine>,
    /// Optional recognized tables (`SLANet_plus.onnx`).
    pub tables: Vec<TableResult>,
    /// Optional recognized mathematical formulas (`PP-FormulaNet_plus-S.onnx`).
    pub formulas: Vec<FormulaResult>,
    /// Path where the upright working page image was saved, if requested.
    pub saved_image_path: Option<String>,
}

/// Per-request pipeline switches. Absolute values are validated by the caller.
pub struct RecognizeOptions {
    pub min_confidence: Option<f32>,
    pub scale: f32,
    /// Explicit clockwise rotation. Takes priority over `use_doc_ori`, and
    /// `Some(0)` suppresses the classifier.
    pub rotate: Option<u16>,
    pub use_doc_ori: bool,
    pub use_cls: bool,
    pub use_unwarp: bool,
    pub use_layout: bool,
    /// `None` = auto when `use_layout` detects `seal` regions; `Some(true)` =
    /// always run; `Some(false)` = never run.
    pub use_seal: Option<bool>,
    /// `None` = auto when `use_layout` detects `table` regions; `Some(true)` =
    /// always run; `Some(false)` = never run.
    pub use_table: Option<bool>,
    /// `None` = auto when `use_layout` detects formula regions; `Some(true)` =
    /// always run; `Some(false)` = never run.
    pub use_formula: Option<bool>,
    /// Optional PNG output path for the upright working image.
    pub save_image_path: Option<String>,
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
    /// Optional whole-page orientation model.
    doc_ori: Option<DocOrientation>,
    /// Optional whole-page document unwarping model (`UVDoc.onnx`).
    unwarp: Option<DocUnwarp>,
    /// Optional whole-page document layout analysis model (`PP-DocLayoutV4.onnx`).
    layout: Option<DocLayout>,
    /// Optional seal text detection model (`PP-OCRv4_server_seal_det.onnx` / mobile).
    seal: Option<SealDetector>,
    /// Optional table structure recognition model (`SLANet_plus.onnx`).
    table: Option<TableRecognizer>,
    /// Optional formula recognition model (`PP-FormulaNet_plus-S.onnx`).
    formula: Option<FormulaRecognizer>,
    /// Optional text-line orientation model.
    cls: Option<TextlineOrientation>,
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
        let (det, rec_session, backend) =
            ep::build_sessions(&det_bytes, &rec_bytes, intra_threads, backend, runtime_dir)?;
        let rec = Recognizer::from_session(rec_session, rec_batch_size)?;
        let doc_ori = DocOrientation::load(model_dir, intra_threads);
        let unwarp = DocUnwarp::load(model_dir, intra_threads);
        let layout = DocLayout::load(model_dir, intra_threads);
        let seal = SealDetector::load(model_dir, intra_threads);
        let table = TableRecognizer::load(model_dir, intra_threads);
        let formula = FormulaRecognizer::load(model_dir, intra_threads);
        let cls = TextlineOrientation::load(model_dir, intra_threads);
        Ok(Self {
            det,
            rec,
            backend,
            max_det_pixels: max_det_pixels.clamp(1_048_576, MAX_DET_PIXELS),
            doc_ori,
            unwarp,
            layout,
            seal,
            table,
            formula,
            cls,
        })
    }

    /// The provider that actually created the sessions.
    pub fn backend(&self) -> &'static str {
        self.backend.as_str()
    }

    pub fn recognize(
        &mut self,
        image: BgrImage,
        options: RecognizeOptions,
        progress: &mut dyn FnMut(&str, usize, usize),
    ) -> std::result::Result<OcrOutput, PipelineError> {
        let (original_width, original_height) = (image.width, image.height);
        let mut stages: Vec<String> = Vec::new();
        let mut applied_rotation = None;
        let mut image = image;
        // An explicit angle always wins: `Some(0)` means "the caller checked
        // the orientation", so the classifier must not override it.
        let rotation = match options.rotate {
            Some(degrees) => {
                if degrees % 360 != 0 {
                    stages.push("rotate".to_owned());
                    Some(degrees % 360)
                } else {
                    None
                }
            }
            None if options.use_doc_ori => match self.doc_ori.as_mut() {
                Some(classifier) => {
                    stages.push("doc_ori".to_owned());
                    progress("orienting", 0, 0);
                    match classifier.classify(&image) {
                        Ok((degrees, _confidence)) => degrees,
                        Err(error) => {
                            // The optional model must never break the default
                            // path; keep the image as supplied.
                            eprintln!("dc-ocr-worker: doc orientation skipped: {error:#}");
                            None
                        }
                    }
                }
                None => None,
            },
            None => None,
        };
        if let Some(degrees) = rotation {
            image = rotate_image_cw(&image, degrees);
            applied_rotation = Some(degrees);
        }
        if options.use_unwarp {
            if let Some(unwarper) = self.unwarp.as_mut() {
                stages.push("unwarp".to_owned());
                progress("unwarping", 0, 0);
                match unwarper.unwarp(&image) {
                    Ok(flat) => image = flat,
                    Err(error) => {
                        // The optional model must never break the default path;
                        // keep the rotated image as supplied.
                        eprintln!("dc-ocr-worker: doc unwarp skipped: {error:#}");
                    }
                }
            }
        }
        // Ratios and quads below are relative to the working page; the final
        // map undoes the rotation back to the caller's pixels.
        let (rotated_width, rotated_height) = (image.width, image.height);
        let saved_image_path = options
            .save_image_path
            .as_deref()
            .and_then(|path| save_bgr_png(&image, Path::new(path)).then(|| path.to_owned()));
        let mut layout_regions: Vec<LayoutRegion> = Vec::new();
        if options.use_layout {
            if let Some(analyzer) = self.layout.as_mut() {
                stages.push("layout".to_owned());
                progress("layout", 0, 0);
                match analyzer.analyze(&image) {
                    Ok(regions) => layout_regions = regions,
                    Err(error) => {
                        eprintln!("dc-ocr-worker: doc layout skipped: {error:#}");
                    }
                }
            }
        }
        let mut seal_lines: Vec<SealLine> = Vec::new();
        let seal_regions_exist = layout_regions.iter().any(|r| r.label == "seal");
        let run_seal = match options.use_seal {
            Some(true) => true,
            Some(false) => false,
            None => seal_regions_exist,
        };
        if run_seal {
            if let Some(detector) = self.seal.as_mut() {
                stages.push("seal".to_owned());
                progress("seal", 0, 0);
                let mut seal_strips = Vec::new();
                let seal_regions: Vec<&LayoutRegion> = layout_regions
                    .iter()
                    .filter(|r| r.label == "seal")
                    .collect();
                if seal_regions.is_empty() && layout_regions.is_empty() {
                    match detector.detect_and_unwrap(&image, 0.0, 0.0) {
                        Ok(strips) => seal_strips.extend(strips),
                        Err(error) => {
                            eprintln!("dc-ocr-worker: seal detection skipped: {error:#}");
                        }
                    }
                } else if !seal_regions.is_empty() {
                    for region in seal_regions {
                        let min_x = region
                            .polygon
                            .iter()
                            .map(|p| p[0])
                            .fold(f32::INFINITY, f32::min);
                        let min_y = region
                            .polygon
                            .iter()
                            .map(|p| p[1])
                            .fold(f32::INFINITY, f32::min);
                        let max_x = region
                            .polygon
                            .iter()
                            .map(|p| p[0])
                            .fold(f32::NEG_INFINITY, f32::max);
                        let max_y = region
                            .polygon
                            .iter()
                            .map(|p| p[1])
                            .fold(f32::NEG_INFINITY, f32::max);
                        let pad = 24.0f32;
                        let x0 = (min_x - pad).max(0.0).floor() as usize;
                        let y0 = (min_y - pad).max(0.0).floor() as usize;
                        let x1 = ((max_x + pad).ceil() as usize).min(image.width);
                        let y1 = ((max_y + pad).ceil() as usize).min(image.height);
                        if x1 > x0 + 8 && y1 > y0 + 8 {
                            let crop = image.crop(x0, y0, x1 - x0, y1 - y0);
                            match detector.detect_and_unwrap(&crop, x0 as f32, y0 as f32) {
                                Ok(strips) => seal_strips.extend(strips),
                                Err(error) => {
                                    eprintln!(
                                        "dc-ocr-worker: seal crop detection skipped: {error:#}"
                                    );
                                }
                            }
                        }
                    }
                }
                if !seal_strips.is_empty() {
                    let strip_images: Vec<BgrImage> =
                        seal_strips.iter().map(|s| s.image.clone()).collect();
                    let min_conf = options.min_confidence.unwrap_or(DEFAULT_MIN_CONFIDENCE);
                    match self
                        .rec
                        .recognize(&strip_images, min_conf, &mut |_, _| {})
                    {
                        Ok((recognized_seals, _)) => {
                            for (strip, (text, confidence)) in
                                seal_strips.into_iter().zip(recognized_seals)
                            {
                                if text.is_empty() {
                                    continue;
                                }
                                let polygon = match applied_rotation {
                                    Some(degrees) => strip
                                        .polygon
                                        .into_iter()
                                        .map(|[px, py]| {
                                            unrotate_point_f32(
                                                px,
                                                py,
                                                original_width,
                                                original_height,
                                                degrees,
                                            )
                                        })
                                        .collect(),
                                    None => strip.polygon,
                                };
                                seal_lines.push(SealLine {
                                    text,
                                    confidence,
                                    det_score: Some(strip.det_score),
                                    polygon,
                                });
                            }
                        }
                        Err(error) => {
                            eprintln!("dc-ocr-worker: seal recognition skipped: {error:#}");
                        }
                    }
                }
            }
        }
        let mut raw_tables: Vec<RawTable> = Vec::new();
        let table_regions_exist = layout_regions.iter().any(|r| r.label == "table");
        let run_table = match options.use_table {
            Some(true) => true,
            Some(false) => false,
            None => table_regions_exist,
        };
        if run_table {
            if let Some(recognizer) = self.table.as_mut() {
                stages.push("table".to_owned());
                progress("table", 0, 0);
                let table_regions: Vec<&LayoutRegion> = layout_regions
                    .iter()
                    .filter(|r| r.label == "table")
                    .collect();
                if table_regions.is_empty() && layout_regions.is_empty() {
                    let full_poly = [
                        [0.0, 0.0],
                        [image.width as f32, 0.0],
                        [image.width as f32, image.height as f32],
                        [0.0, image.height as f32],
                    ];
                    match recognizer.recognize(&image, 0.0, 0.0, full_poly) {
                        Ok(t) => raw_tables.push(t),
                        Err(error) => {
                            eprintln!("dc-ocr-worker: table recognition skipped: {error:#}");
                        }
                    }
                } else if !table_regions.is_empty() {
                    for region in table_regions {
                        let (x0, y0, x1, y1) = padded_region_bounds(
                            &region.polygon,
                            8.0,
                            image.width,
                            image.height,
                        );
                        if x1 > x0 + 8 && y1 > y0 + 8 {
                            let crop = image.crop(x0, y0, x1 - x0, y1 - y0);
                            match recognizer.recognize(
                                &crop,
                                x0 as f32,
                                y0 as f32,
                                region.polygon,
                            ) {
                                Ok(t) => raw_tables.push(t),
                                Err(error) => {
                                    eprintln!(
                                        "dc-ocr-worker: table crop recognition skipped: {error:#}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut formulas: Vec<FormulaResult> = Vec::new();
        let formula_regions_exist = layout_regions
            .iter()
            .any(|r| r.label == "display_formula" || r.label == "inline_formula");
        let run_formula = match options.use_formula {
            Some(true) => true,
            Some(false) => false,
            None => formula_regions_exist,
        };
        if run_formula {
            if let Some(recognizer) = self.formula.as_mut() {
                stages.push("formula".to_owned());
                progress("formula", 0, 0);
                let formula_regions: Vec<&LayoutRegion> = layout_regions
                    .iter()
                    .filter(|r| r.label == "display_formula" || r.label == "inline_formula")
                    .collect();
                if formula_regions.is_empty() && layout_regions.is_empty() {
                    match recognizer.recognize(&image) {
                        Ok(latex) if !latex.is_empty() => {
                            let poly = unrotate_poly4(
                                [
                                    [0.0, 0.0],
                                    [image.width as f32, 0.0],
                                    [image.width as f32, image.height as f32],
                                    [0.0, image.height as f32],
                                ],
                                original_width,
                                original_height,
                                applied_rotation,
                            );
                            formulas.push(FormulaResult {
                                latex,
                                kind: "formula".to_owned(),
                                polygon: poly,
                            });
                        }
                        Ok(_) => {}
                        Err(error) => {
                            eprintln!("dc-ocr-worker: formula recognition skipped: {error:#}");
                        }
                    }
                } else if !formula_regions.is_empty() {
                    for region in formula_regions {
                        let (x0, y0, x1, y1) = padded_region_bounds(
                            &region.polygon,
                            6.0,
                            image.width,
                            image.height,
                        );
                        if x1 > x0 + 4 && y1 > y0 + 4 {
                            let crop = image.crop(x0, y0, x1 - x0, y1 - y0);
                            match recognizer.recognize(&crop) {
                                Ok(latex) if !latex.is_empty() => {
                                    let poly = unrotate_poly4(
                                        region.polygon,
                                        original_width,
                                        original_height,
                                        applied_rotation,
                                    );
                                    formulas.push(FormulaResult {
                                        latex,
                                        kind: region.label.clone(),
                                        polygon: poly,
                                    });
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    eprintln!(
                                        "dc-ocr-worker: formula crop recognition skipped: {error:#}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        progress("detecting", 0, 0);
        stages.push("det".to_owned());
        let (working, transform) = resize_within_bounds(image, OUTER_MIN_SIDE, OUTER_MAX_SIDE);
        let (working, transform) =
            apply_vertical_padding(working, transform, WIDTH_HEIGHT_RATIO, VERTICAL_MIN_HEIGHT);
        // On a low-memory machine the detection budget (2.5 MP) is below what
        // the 2000-pixel outer bound can produce, so a normal desktop
        // screenshot must be proportionally downscaled instead of rejected.
        // The extra ratio is folded into the transform, so quads still map to
        // source pixels.
        let (working, transform) = fit_outer_to_budget(working, transform, self.max_det_pixels)?;
        // Upscale after the reference bounds pass. Doing it before would let
        // the 2000-pixel long-side shrink cancel the requested extra detail.
        // The requested factor is capped here so the aligned detection input
        // stays inside `MAX_DET_PIXELS`; the effective value goes back to the
        // host instead of failing after allocating the tensor.
        let scale = fit_scale(
            working.width,
            working.height,
            f64::from(options.scale.max(1.0)),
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
        if boxes.is_empty() && seal_lines.is_empty() && raw_tables.is_empty() && formulas.is_empty()
        {
            return Err(PipelineError::NoText);
        }

        let mut crops: Vec<BgrImage> = boxes
            .iter()
            .map(|item| crop_quad(&working, &item.quad))
            .collect();
        if options.use_cls {
            if let Some(classifier) = self.cls.as_mut() {
                stages.push("cls".to_owned());
                let total = crops.len();
                for (index, crop) in crops.iter_mut().enumerate() {
                    match classifier.is_upside_down(crop) {
                        Ok((true, _)) => *crop = rotate_image_cw(crop, 180),
                        Ok((false, _)) => {}
                        Err(error) => {
                            eprintln!("dc-ocr-worker: text line orientation skipped: {error:#}");
                        }
                    }
                    progress("classifying", index + 1, total);
                }
            }
        }
        stages.push("rec".to_owned());
        let (recognized, dropped_low_confidence) = self.rec.recognize(
            &crops,
            options.min_confidence.unwrap_or(DEFAULT_MIN_CONFIDENCE),
            &mut |done, total| progress("recognizing", done, total),
        )?;

        let quads: Vec<Quad> = boxes.iter().map(|item| item.quad).collect();
        let rotated_mapped =
            map_boxes_to_original(&mut quads.clone(), transform, rotated_width, rotated_height);
        // Undo the page rotation so `Line.quad` stays in the caller's pixels;
        // the caller then applies the crop offset (region) on top.
        let mapped: Vec<Quad> = match applied_rotation {
            Some(degrees) => rotated_mapped
                .iter()
                .map(|quad| unrotate_quad(*quad, original_width, original_height, degrees))
                .collect(),
            None => rotated_mapped.clone(),
        };
        let mut ordered_lines: Vec<(usize, usize, OcrLine)> = Vec::new();
        let mut working_ocr_lines: Vec<(String, Quad)> = Vec::new();
        for (idx, (((item, text), rot_quad), quad)) in boxes
            .iter()
            .zip(recognized)
            .zip(rotated_mapped.iter())
            .zip(mapped)
            .enumerate()
        {
            if text.0.is_empty() {
                continue;
            }
            working_ocr_lines.push((text.0.clone(), *rot_quad));
            let cx = (rot_quad[0].x + rot_quad[1].x + rot_quad[2].x + rot_quad[3].x) as f32 / 4.0;
            let cy = (rot_quad[0].y + rot_quad[1].y + rot_quad[2].y + rot_quad[3].y) as f32 / 4.0;
            let region_rank = if layout_regions.is_empty() {
                0
            } else {
                region_order_for_point(&layout_regions, cx, cy).unwrap_or(usize::MAX)
            };
            ordered_lines.push((
                region_rank,
                idx,
                OcrLine {
                    text: text.0,
                    confidence: text.1,
                    quad,
                    det_score: item.score,
                },
            ));
        }
        if !layout_regions.is_empty() {
            ordered_lines.sort_by_key(|(rank, idx, _)| (*rank, *idx));
        }
        let lines: Vec<OcrLine> = ordered_lines.into_iter().map(|(_, _, line)| line).collect();
        let tables: Vec<TableResult> = raw_tables
            .into_iter()
            .map(|raw| {
                let html = assemble_table_html(&raw, &working_ocr_lines);
                let polygon = unrotate_poly4(
                    raw.polygon,
                    original_width,
                    original_height,
                    applied_rotation,
                );
                TableResult {
                    html,
                    score: raw.score,
                    polygon,
                }
            })
            .collect();
        if let Some(degrees) = applied_rotation {
            for region in &mut layout_regions {
                region.polygon = unrotate_poly4(
                    region.polygon,
                    original_width,
                    original_height,
                    Some(degrees),
                );
            }
        }
        if lines.is_empty() && seal_lines.is_empty() && tables.is_empty() && formulas.is_empty() {
            return Err(PipelineError::NoText);
        }
        Ok(OcrOutput {
            lines,
            dropped_low_confidence,
            scale,
            applied_rotation,
            pipeline_stages: stages,
            layout_regions,
            seal_lines,
            tables,
            formulas,
            saved_image_path,
        })
    }
}

fn save_bgr_png(image: &BgrImage, path: &Path) -> bool {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let mut rgb = vec![0u8; image.width * image.height * 3];
    for i in 0..(image.width * image.height) {
        rgb[i * 3] = image.pixels[i * 3 + 2];
        rgb[i * 3 + 1] = image.pixels[i * 3 + 1];
        rgb[i * 3 + 2] = image.pixels[i * 3];
    }
    match image::save_buffer_with_format(
        path,
        &rgb,
        image.width as u32,
        image.height as u32,
        image::ColorType::Rgb8,
        image::ImageFormat::Png,
    ) {
        Ok(()) => true,
        Err(error) => {
            eprintln!(
                "dc-ocr-worker: failed to save rendered image {}: {error}",
                path.display()
            );
            false
        }
    }
}

fn padded_region_bounds(
    polygon: &[[f32; 2]; 4],
    pad: f32,
    width: usize,
    height: usize,
) -> (usize, usize, usize, usize) {
    let min_x = polygon.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
    let min_y = polygon.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
    let max_x = polygon
        .iter()
        .map(|p| p[0])
        .fold(f32::NEG_INFINITY, f32::max);
    let max_y = polygon
        .iter()
        .map(|p| p[1])
        .fold(f32::NEG_INFINITY, f32::max);
    let x0 = (min_x - pad).max(0.0).floor() as usize;
    let y0 = (min_y - pad).max(0.0).floor() as usize;
    let x1 = ((max_x + pad).ceil() as usize).min(width);
    let y1 = ((max_y + pad).ceil() as usize).min(height);
    (x0, y0, x1, y1)
}

fn unrotate_poly4(
    polygon: [[f32; 2]; 4],
    original_width: usize,
    original_height: usize,
    applied_rotation: Option<u16>,
) -> [[f32; 2]; 4] {
    match applied_rotation {
        Some(degrees) => [
            unrotate_point_f32(polygon[0][0], polygon[0][1], original_width, original_height, degrees),
            unrotate_point_f32(polygon[1][0], polygon[1][1], original_width, original_height, degrees),
            unrotate_point_f32(polygon[2][0], polygon[2][1], original_width, original_height, degrees),
            unrotate_point_f32(polygon[3][0], polygon[3][1], original_width, original_height, degrees),
        ],
        None => polygon,
    }
}

fn unrotate_point_f32(
    x: f32,
    y: f32,
    original_width: usize,
    original_height: usize,
    degrees: u16,
) -> [f32; 2] {
    let max_x = original_width.saturating_sub(1) as f32;
    let max_y = original_height.saturating_sub(1) as f32;
    match degrees % 360 {
        90 => [y, max_y - x],
        180 => [max_x - x, max_y - y],
        270 => [max_x - y, x],
        _ => [x, y],
    }
}

/// Shrinks the working image until its aligned detection input fits
/// `max_det_pixels`, folding the extra ratio into `transform`.
///
/// The fixed outer bound (2000 pixels) was chosen for a 4 MP detection budget.
/// A low-memory host caps detection at 2.5 MP, where a plain 2000x1500
/// screenshot no longer fits. Uniform downscaling cannot help an extreme
/// sliver though: below `DET_LIMIT_SIDE` the detection input area depends only
/// on the aspect ratio, because the short side is grown to the limit. Such an
/// image is reported as a limit error instead of being silently degraded.
fn fit_outer_to_budget(
    image: BgrImage,
    transform: Transform,
    max_det_pixels: u64,
) -> std::result::Result<(BgrImage, Transform), PipelineError> {
    let fits = |width: usize, height: usize| {
        det_input_size(width, height, DET_LIMIT_SIDE).is_some_and(|(det_width, det_height)| {
            (det_width as u64).saturating_mul(det_height as u64) <= max_det_pixels
        })
    };
    if fits(image.width, image.height) {
        return Ok((image, transform));
    }
    let (det_width, det_height) = det_input_size(image.width, image.height, DET_LIMIT_SIDE)
        .unwrap_or((image.width, image.height));
    let reject = || {
        PipelineError::Limit(format!(
            "detection input {det_width}x{det_height} exceeds {max_det_pixels} pixels"
        ))
    };
    if image.width.min(image.height) < DET_LIMIT_SIDE {
        return Err(reject());
    }
    // Below this factor the short side would fall under the detection limit
    // and be grown back, so the usable range is `[minimum, 1.0]`.
    let minimum = (DET_LIMIT_SIDE as f64 / image.width as f64)
        .max(DET_LIMIT_SIDE as f64 / image.height as f64);
    let sizes = |factor: f64| {
        (
            ((image.width as f64 * factor).round() as usize).clamp(DET_LIMIT_SIDE, image.width),
            ((image.height as f64 * factor).round() as usize).clamp(DET_LIMIT_SIDE, image.height),
        )
    };
    let (initial_width, initial_height) = sizes(minimum);
    if minimum >= 1.0 || !fits(initial_width, initial_height) {
        return Err(reject());
    }
    let (mut low, mut high) = (minimum, 1.0f64);
    for _ in 0..32 {
        let middle = (low + high) / 2.0;
        let (width, height) = sizes(middle);
        if fits(width, height) {
            low = middle;
        } else {
            high = middle;
        }
    }
    let (width, height) = sizes(low);
    if !fits(width, height) {
        return Err(reject());
    }
    let ratio_w = image.width as f64 / width as f64;
    let ratio_h = image.height as f64 / height as f64;
    Ok((
        resize_bilinear(&image, width, height),
        Transform {
            ratio_w: transform.ratio_w * ratio_w,
            ratio_h: transform.ratio_h * ratio_h,
            ..transform
        },
    ))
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
    fn the_low_tier_downscales_a_normal_screenshot_instead_of_failing() {
        let plain = Transform {
            ratio_h: 1.0,
            ratio_w: 1.0,
            pad_top: 0,
            scale: 1.0,
        };
        for (width, height) in [(2000, 1500), (1920, 1440), (1920, 1080), (1600, 1600)] {
            let image = BgrImage {
                width,
                height,
                pixels: vec![0; width * height * 3],
            };
            let (fitted, transform) = fit_outer_to_budget(image, plain, 2_621_440)
                .unwrap_or_else(|_| panic!("{width}x{height} must fit the low tier"));
            let (det_width, det_height) =
                det_input_size(fitted.width, fitted.height, DET_LIMIT_SIDE).unwrap();
            assert!(
                (det_width as u64) * (det_height as u64) <= 2_621_440,
                "{width}x{height} -> {det_width}x{det_height}"
            );
            // The ratio still reconstructs the source size, so quads map back
            // to the original screenshot pixels.
            assert!(
                (fitted.width as f64 * transform.ratio_w - width as f64).abs() < 1.0,
                "{width}x{height} width"
            );
            assert!(
                (fitted.height as f64 * transform.ratio_h - height as f64).abs() < 1.0,
                "{width}x{height} height"
            );
            let mut quads = vec![[crate::geometry::Point::new(10.0, 20.0); 4]];
            let mapped = map_boxes_to_original(&mut quads, transform, width, height);
            assert!(
                (mapped[0][0].x - 10.0 * transform.ratio_w).abs() < 1.0,
                "{width}x{height} mapped x"
            );
            assert!(
                (mapped[0][0].y - 20.0 * transform.ratio_h).abs() < 1.0,
                "{width}x{height} mapped y"
            );
        }
        // 2000x1500 really is shrunk; 1600x1600 already fits at 2.56 MP.
        let image = BgrImage {
            width: 2000,
            height: 1500,
            pixels: vec![0; 2000 * 1500 * 3],
        };
        let (fitted, _) = fit_outer_to_budget(image, plain, 2_621_440).unwrap();
        assert!(fitted.width < 2000);
    }

    #[test]
    fn an_extreme_sliver_is_still_rejected_on_the_low_tier() {
        // Shrinking cannot reduce the detection area of a 32-pixel-wide strip:
        // the short side is grown to the detection limit first.
        let image = BgrImage {
            width: 32,
            height: 2016,
            pixels: vec![0; 32 * 2016 * 3],
        };
        let plain = Transform {
            ratio_h: 1.0,
            ratio_w: 1.0,
            pad_top: 0,
            scale: 1.0,
        };
        assert!(matches!(
            fit_outer_to_budget(image, plain, 2_621_440),
            Err(PipelineError::Limit(_))
        ));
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
