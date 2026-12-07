//! Optional whole-page document layout analysis (`PP-DocLayoutV4.onnx`).
//!
//! Predicts region categories (25 layout classes including `doc_title`, `text`,
//! `table`, `seal`, `header`, `footer`), 4-point polygons, and D²RO reading
//! order logits in a single RT-DETR forward pass.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{bail, Context, Result};
use deepseek_code_ocr_protocol::LayoutRegion;
use ort::session::Session;
use ort::value::Tensor;

use crate::classify;
use crate::geometry::resize_bilinear;
use crate::image_input::BgrImage;

pub const LAYOUT_FILE: &str = "PP-DocLayoutV4.onnx";
pub const LAYOUT_THRESHOLD: f32 = 0.5;
const INPUT_SIZE: usize = 800;

/// Official 25-class label list from `PaddlePaddle/PP-DocLayoutV4_onnx/inference.yml`.
pub const LABELS: &[&str] = &[
    "abstract",
    "algorithm",
    "aside_text",
    "chart",
    "content",
    "display_formula",
    "doc_title",
    "figure_title",
    "footer",
    "footer_image",
    "footnote",
    "formula_number",
    "header",
    "header_image",
    "image",
    "inline_formula",
    "number",
    "paragraph_title",
    "reference",
    "reference_content",
    "seal",
    "table",
    "text",
    "vertical_text",
    "vision_footnote",
];

pub struct DocLayout {
    session: Session,
}

impl DocLayout {
    /// Loads `PP-DocLayoutV4.onnx` when installed. Any failure is logged to
    /// stderr and treated as absent so default OCR keeps working.
    pub fn load(model_dir: &Path, threads: usize) -> Option<Self> {
        let path = model_dir.join(LAYOUT_FILE);
        if !path.is_file() {
            return None;
        }
        match classify::load_session(&path, threads) {
            Ok(session) => {
                eprintln!("dc-ocr-worker: optional doc layout model loaded");
                Some(Self { session })
            }
            Err(error) => {
                eprintln!("dc-ocr-worker: doc layout model skipped: {error:#}");
                None
            }
        }
    }

    /// Runs layout analysis and returns regions sorted in reading order.
    pub fn analyze(&mut self, image: &BgrImage) -> Result<Vec<LayoutRegion>> {
        if image.width == 0 || image.height == 0 {
            bail!("cannot analyze layout of an empty image");
        }
        let resized = resize_bilinear(image, INPUT_SIZE, INPUT_SIZE);
        let img_data = bgr_to_rgb_nchw(&resized);
        let im_shape = Tensor::from_array(([1usize, 2], vec![INPUT_SIZE as f32, INPUT_SIZE as f32]))
            .context("building layout im_shape tensor failed")?;
        let image_tensor = Tensor::from_array(([1usize, 3, INPUT_SIZE, INPUT_SIZE], img_data))
            .context("building layout image tensor failed")?;
        let scale_factor = Tensor::from_array((
            [1usize, 2],
            vec![
                INPUT_SIZE as f32 / image.height as f32,
                INPUT_SIZE as f32 / image.width as f32,
            ],
        ))
        .context("building layout scale_factor tensor failed")?;

        let outputs = self
            .session
            .run(ort::inputs![
                "im_shape" => im_shape,
                "image" => image_tensor,
                "scale_factor" => scale_factor,
            ])
            .context("PP-DocLayoutV4 inference failed")?;

        let boxes_val = outputs
            .get("fetch_name_0")
            .or_else(|| (outputs.len() > 0).then(|| &outputs[0]))
            .context("PP-DocLayoutV4 returned no boxes tensor")?;
        let (boxes_shape, boxes) = boxes_val
            .try_extract_tensor::<f32>()
            .context("layout boxes tensor is not float32")?;
        if boxes_shape.len() != 2 || boxes_shape[1] < 10 {
            bail!("unexpected layout boxes shape: {:?}", &boxes_shape[..]);
        }
        let num_rows = boxes_shape[0] as usize;
        let stride = boxes_shape[1] as usize;

        let query_indices: Vec<usize> = outputs
            .get("fetch_name_2")
            .or_else(|| (outputs.len() > 2).then(|| &outputs[2]))
            .and_then(|v| v.try_extract_tensor::<i64>().ok())
            .map(|(_, data)| data.iter().map(|&q| q.max(0) as usize).collect())
            .unwrap_or_default();

        let rel_matrix = outputs
            .get("fetch_name_3")
            .or_else(|| (outputs.len() > 3).then(|| &outputs[3]))
            .and_then(|v| v.try_extract_tensor::<f32>().ok())
            .and_then(|(shape, data)| {
                (shape.len() == 3 && shape[1] > 0 && shape[2] == shape[1])
                    .then(|| (shape[1] as usize, data.to_vec()))
            });

        let succ_matrix = outputs
            .get("fetch_name_4")
            .or_else(|| (outputs.len() > 4).then(|| &outputs[4]))
            .and_then(|v| v.try_extract_tensor::<f32>().ok())
            .and_then(|(shape, data)| {
                (shape.len() == 3 && shape[1] > 0 && shape[2] == shape[1])
                    .then(|| (shape[1] as usize, data.to_vec()))
            });

        Ok(decode_regions(
            boxes,
            num_rows,
            stride,
            &query_indices,
            rel_matrix.as_ref().map(|(n, d)| (*n, d.as_slice())),
            succ_matrix.as_ref().map(|(n, d)| (*n, d.as_slice())),
            image.width as f32,
            image.height as f32,
            LAYOUT_THRESHOLD,
        ))
    }
}

fn bgr_to_rgb_nchw(image: &BgrImage) -> Vec<f32> {
    let plane = image.width * image.height;
    let mut data = vec![0.0f32; plane * 3];
    for (idx, px) in image.pixels.chunks_exact(3).enumerate() {
        data[idx] = f32::from(px[2]) / 255.0; // R
        data[plane + idx] = f32::from(px[1]) / 255.0; // G
        data[2 * plane + idx] = f32::from(px[0]) / 255.0; // B
    }
    data
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x.clamp(-20.0, 20.0)).exp())
}

#[derive(Clone)]
struct RawRegion {
    query_idx: usize,
    label: String,
    score: f32,
    polygon: [[f32; 2]; 4],
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_regions(
    boxes: &[f32],
    num_rows: usize,
    stride: usize,
    query_indices: &[usize],
    rel: Option<(usize, &[f32])>,
    succ: Option<(usize, &[f32])>,
    width: f32,
    height: f32,
    threshold: f32,
) -> Vec<LayoutRegion> {
    // Keep highest-scoring class per query index to avoid duplicate boxes for
    // the same RT-DETR query slot.
    let mut by_query: HashMap<usize, RawRegion> = HashMap::new();
    for row_idx in 0..num_rows {
        let row = &boxes[row_idx * stride..(row_idx + 1) * stride];
        let cls_id = row[0] as usize;
        let score = row[1];
        if !score.is_finite() || score < threshold {
            continue;
        }
        let label = LABELS
            .get(cls_id)
            .copied()
            .unwrap_or("unknown")
            .to_owned();
        let clamp_x = |v: f32| v.clamp(0.0, width);
        let clamp_y = |v: f32| v.clamp(0.0, height);
        let polygon = [
            [clamp_x(row[2]), clamp_y(row[3])],
            [clamp_x(row[4]), clamp_y(row[5])],
            [clamp_x(row[6]), clamp_y(row[7])],
            [clamp_x(row[8]), clamp_y(row[9])],
        ];
        let query_idx = query_indices.get(row_idx).copied().unwrap_or(row_idx);
        match by_query.get(&query_idx) {
            Some(existing) if existing.score >= score => {}
            _ => {
                by_query.insert(
                    query_idx,
                    RawRegion {
                        query_idx,
                        label,
                        score,
                        polygon,
                    },
                );
            }
        }
    }

    let items: Vec<RawRegion> = by_query.into_values().collect();
    if items.is_empty() {
        return Vec::new();
    }

    // D²RO reading order decoding: count pairwise precedence votes using the
    // relative-order matrix (with successor-order fusion when present).
    let scores: Vec<(usize, f32, f32)> = items
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let mut wins = 0.0f32;
            if let Some((dim, rel_data)) = rel {
                for (j, b) in items.iter().enumerate() {
                    if i == j || a.query_idx >= dim || b.query_idx >= dim {
                        continue;
                    }
                    let mut p = sigmoid(rel_data[a.query_idx * dim + b.query_idx]);
                    if let Some((sdim, succ_data)) = succ {
                        if a.query_idx < sdim && b.query_idx < sdim {
                            let s = sigmoid(succ_data[a.query_idx * sdim + b.query_idx]);
                            p = (p + 0.5 * s).min(1.0);
                        }
                    }
                    if p > 0.5 {
                        wins += 1.0;
                    }
                }
            }
            let top_y = a.polygon.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
            (i, wins, top_y)
        })
        .collect();

    let mut order_indices: Vec<usize> = (0..items.len()).collect();
    order_indices.sort_by(|&a, &b| {
        let (_, wins_a, y_a) = scores[a];
        let (_, wins_b, y_b) = scores[b];
        wins_b
            .partial_cmp(&wins_a)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| y_a.partial_cmp(&y_b).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut ordered = Vec::with_capacity(items.len());
    for (rank, idx) in order_indices.into_iter().enumerate() {
        let item = &items[idx];
        ordered.push(LayoutRegion {
            label: item.label.clone(),
            score: item.score,
            order: rank,
            polygon: item.polygon,
        });
    }
    ordered
}

/// Returns the index (reading order) of the layout region containing `point`,
/// or `None` when outside every region.
pub(crate) fn region_order_for_point(regions: &[LayoutRegion], x: f32, y: f32) -> Option<usize> {
    regions
        .iter()
        .filter(|region| point_in_bbox(&region.polygon, x, y))
        .min_by(|a, b| {
            bbox_area(&a.polygon)
                .partial_cmp(&bbox_area(&b.polygon))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|region| region.order)
}

fn point_in_bbox(poly: &[[f32; 2]; 4], x: f32, y: f32) -> bool {
    let min_x = poly.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
    let max_x = poly.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
    let min_y = poly.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
    let max_y = poly.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
    x >= min_x && x <= max_x && y >= min_y && y <= max_y
}

fn bbox_area(poly: &[[f32; 2]; 4]) -> f32 {
    let min_x = poly.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
    let max_x = poly.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
    let min_y = poly.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
    let max_y = poly.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
    (max_x - min_x).max(0.0) * (max_y - min_y).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_regions_deduplicates_queries_and_sorts_by_relative_order() {
        // Two queries (0 = body, 1 = title), plus a lower-scoring duplicate for query 1.
        let boxes = vec![
            22.0, 0.95, 10.0, 200.0, 300.0, 200.0, 300.0, 300.0, 10.0, 300.0, // text (q=0)
            6.0, 0.85, 10.0, 20.0, 300.0, 20.0, 300.0, 80.0, 10.0, 80.0, // doc_title (q=1)
            12.0, 0.60, 10.0, 20.0, 300.0, 20.0, 300.0, 80.0, 10.0, 80.0, // header dup (q=1)
        ];
        let queries = vec![0, 1, 1];
        // rel[1, 0] > 0 means q=1 (title) comes before q=0 (text).
        let rel = vec![
            0.0, -5.0, // row 0
            5.0, 0.0, // row 1
        ];
        let regions = decode_regions(
            &boxes,
            3,
            10,
            &queries,
            Some((2, &rel)),
            None,
            400.0,
            400.0,
            0.5,
        );
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].label, "doc_title");
        assert_eq!(regions[0].order, 0);
        assert_eq!(regions[1].label, "text");
        assert_eq!(regions[1].order, 1);
    }

    #[test]
    fn a_missing_model_is_silently_skipped() {
        let dir = std::env::temp_dir().join("dc-ocr-no-layout-model");
        assert!(DocLayout::load(&dir, 1).is_none());
    }
}
