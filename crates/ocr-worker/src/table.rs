//! Optional table structure recognition (`SLANet_plus.onnx` + `table_structure_dict_ch.txt`).
//!
//! Runs on `table` regions detected by `PP-DocLayoutV4` (or the full image
//! when `use_table` is requested without layout `table` regions), decodes HTML
//! structure tokens + cell bounding boxes, matches OCR lines into each cell,
//! and produces a complete `<table>...</table>` HTML representation.

use crate::geometry::{resize_bilinear, Quad};
use crate::image_input::BgrImage;
use anyhow::{bail, Context, Result};
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use std::path::Path;

pub const TABLE_MODEL_FILE: &str = "SLANet_plus.onnx";
pub const TABLE_DICT_FILE: &str = "table_structure_dict_ch.txt";

const TABLE_MAX_SIDE: usize = 488;

/// Built-in fallback copy of PaddleOCR `table_structure_dict_ch.txt` (48 entries)
/// so `SLANet_plus.onnx` still works even if the tiny `.txt` file wasn't copied.
const DEFAULT_TABLE_DICT: &[&str] = &[
    "<thead>",
    "</thead>",
    "<tbody>",
    "</tbody>",
    "<tr>",
    "</tr>",
    "<td>",
    "<td",
    ">",
    "</td>",
    " colspan=\"2\"",
    " colspan=\"3\"",
    " colspan=\"4\"",
    " colspan=\"5\"",
    " colspan=\"6\"",
    " colspan=\"7\"",
    " colspan=\"8\"",
    " colspan=\"9\"",
    " colspan=\"10\"",
    " colspan=\"11\"",
    " colspan=\"12\"",
    " colspan=\"13\"",
    " colspan=\"14\"",
    " colspan=\"15\"",
    " colspan=\"16\"",
    " colspan=\"17\"",
    " colspan=\"18\"",
    " colspan=\"19\"",
    " colspan=\"20\"",
    " rowspan=\"2\"",
    " rowspan=\"3\"",
    " rowspan=\"4\"",
    " rowspan=\"5\"",
    " rowspan=\"6\"",
    " rowspan=\"7\"",
    " rowspan=\"8\"",
    " rowspan=\"9\"",
    " rowspan=\"10\"",
    " rowspan=\"11\"",
    " rowspan=\"12\"",
    " rowspan=\"13\"",
    " rowspan=\"14\"",
    " rowspan=\"15\"",
    " rowspan=\"16\"",
    " rowspan=\"17\"",
    " rowspan=\"18\"",
    " rowspan=\"19\"",
    " rowspan=\"20\"",
];

#[derive(Debug, Clone)]
pub struct RawTable {
    /// Decoded HTML structure tokens (e.g. `["<tr>", "<td></td>", ...]`).
    pub tokens: Vec<String>,
    /// One bounding box `[x1, y1, x2, y2]` in working-page coordinates for each
    /// cell token (`<td></td>` or `<td`).
    pub cell_boxes: Vec<[f32; 4]>,
    /// Bounding polygon of the table region in working-page coordinates.
    pub polygon: [[f32; 2]; 4],
    /// Mean token confidence.
    pub score: f32,
}

pub struct TableRecognizer {
    session: Session,
    vocab: Vec<String>,
}

impl TableRecognizer {
    /// Loads `SLANet_plus.onnx` if present; a missing file is silent so the
    /// optional stage never blocks default OCR.
    pub fn load(model_dir: &Path, intra_threads: usize) -> Option<Self> {
        let path = model_dir.join(TABLE_MODEL_FILE);
        if !path.is_file() {
            return None;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!(
                    "dc-ocr-worker: ignoring unreadable table model {}: {error}",
                    path.display()
                );
                return None;
            }
        };
        let session = match Session::builder()
            .and_then(|builder| builder.with_optimization_level(GraphOptimizationLevel::Level3))
            .and_then(|builder| builder.with_intra_threads(intra_threads.max(1)))
            .and_then(|builder| builder.with_inter_threads(1))
            .and_then(|builder| builder.commit_from_memory(&bytes))
        {
            Ok(session) => session,
            Err(error) => {
                eprintln!(
                    "dc-ocr-worker: ignoring table model {}: {error}",
                    path.display()
                );
                return None;
            }
        };
        let dict_path = model_dir.join(TABLE_DICT_FILE);
        let raw_dict: Vec<String> = match std::fs::read_to_string(&dict_path) {
            Ok(text) => text
                .lines()
                .map(|line| line.trim_end_matches('\r').to_owned())
                .filter(|line| !line.is_empty())
                .collect(),
            Err(_) => DEFAULT_TABLE_DICT.iter().map(|s| (*s).to_owned()).collect(),
        };
        let vocab = build_slanet_vocab(&raw_dict);
        eprintln!("dc-ocr-worker: optional table structure model loaded ({TABLE_MODEL_FILE})");
        Some(Self { session, vocab })
    }

    /// Predicts table HTML structure and cell boxes for `crop`, offsetting
    /// coordinates by `(offset_x, offset_y)` into working-page pixels.
    pub fn recognize(
        &mut self,
        crop: &BgrImage,
        offset_x: f32,
        offset_y: f32,
        polygon: [[f32; 2]; 4],
    ) -> Result<RawTable> {
        if crop.width < 8 || crop.height < 8 {
            bail!("table crop too small ({}x{})", crop.width, crop.height);
        }
        let long_side = crop.width.max(crop.height) as f32;
        let tensor_data = preprocess_slanet(crop);
        let input = Tensor::from_array(([1usize, 3, TABLE_MAX_SIDE, TABLE_MAX_SIDE], tensor_data))
            .context("table input tensor failed")?;
        let input_name = self
            .session
            .inputs
            .first()
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "x".to_owned());
        let outputs = self
            .session
            .run(ort::inputs![input_name.as_str() => input])
            .context("table structure inference failed")?;
        if outputs.len() < 2 {
            bail!("table model returned fewer than 2 outputs");
        }
        let (loc_shape, loc_data) = outputs[0]
            .try_extract_tensor::<f32>()
            .context("table loc output is not float32")?;
        let (struct_shape, struct_data) = outputs[1]
            .try_extract_tensor::<f32>()
            .context("table structure output is not float32")?;
        let loc_dims = loc_shape.as_ref();
        let struct_dims = struct_shape.as_ref();
        if loc_dims.len() != 3 || struct_dims.len() != 3 {
            bail!("unexpected table output shapes loc={loc_dims:?} struct={struct_dims:?}");
        }
        let steps = struct_dims[1] as usize;
        let classes = struct_dims[2] as usize;
        let loc_dim = loc_dims[2] as usize;
        if loc_dim < 4 {
            bail!("unexpected table loc dim {loc_dim}");
        }
        let (tokens, cell_boxes, score) = decode_slanet_outputs(
            &self.vocab,
            loc_data,
            loc_dim,
            struct_data,
            steps,
            classes,
            long_side,
            offset_x,
            offset_y,
        );
        Ok(RawTable {
            tokens,
            cell_boxes,
            polygon,
            score,
        })
    }
}

/// PaddleOCR `TableLabelDecode` (`merge_no_span_structure = true`):
/// `["sos"] + (dict without "<td>") + ["<td></td>", "eos"]`.
pub(crate) fn build_slanet_vocab(raw_dict: &[String]) -> Vec<String> {
    let mut vocab = Vec::with_capacity(raw_dict.len() + 2);
    vocab.push("sos".to_owned());
    for entry in raw_dict {
        if entry != "<td>" {
            vocab.push(entry.clone());
        }
    }
    vocab.push("<td></td>".to_owned());
    vocab.push("eos".to_owned());
    vocab
}

fn preprocess_slanet(crop: &BgrImage) -> Vec<f32> {
    let scale = TABLE_MAX_SIDE as f64 / crop.width.max(crop.height).max(1) as f64;
    let rw = ((crop.width as f64 * scale).round() as usize).clamp(1, TABLE_MAX_SIDE);
    let rh = ((crop.height as f64 * scale).round() as usize).clamp(1, TABLE_MAX_SIDE);
    let resized = resize_bilinear(crop, rw, rh);

    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    let plane = TABLE_MAX_SIDE * TABLE_MAX_SIDE;
    let mut data = vec![0.0f32; 3 * plane];
    for y in 0..rh {
        for x in 0..rw {
            let src = (y * rw + x) * 3;
            let dst = y * TABLE_MAX_SIDE + x;
            for c in 0..3 {
                let v = f32::from(resized.pixels[src + c]) / 255.0;
                data[c * plane + dst] = (v - MEAN[c]) / STD[c];
            }
        }
    }
    data
}

#[allow(clippy::too_many_arguments)]
fn decode_slanet_outputs(
    vocab: &[String],
    loc_data: &[f32],
    loc_dim: usize,
    struct_data: &[f32],
    steps: usize,
    classes: usize,
    long_side: f32,
    offset_x: f32,
    offset_y: f32,
) -> (Vec<String>, Vec<[f32; 4]>, f32) {
    let mut tokens = Vec::new();
    let mut cell_boxes = Vec::new();
    let mut score_sum = 0.0f32;
    let mut score_count = 0usize;

    for t in 0..steps {
        let row = &struct_data[t * classes..(t + 1) * classes];
        let mut best_idx = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_val {
                best_val = v;
                best_idx = i;
            }
        }
        let tok = vocab.get(best_idx).map(String::as_str).unwrap_or("");
        if tok == "eos" {
            break;
        }
        if tok == "sos" || tok.is_empty() {
            continue;
        }
        score_sum += best_val;
        score_count += 1;
        tokens.push(tok.to_owned());
        if tok == "<td></td>" || tok == "<td" {
            let l = &loc_data[t * loc_dim..(t + 1) * loc_dim];
            let (x1, y1, x2, y2) = if loc_dim >= 8 {
                let xs = [l[0], l[2], l[4], l[6]];
                let ys = [l[1], l[3], l[5], l[7]];
                (
                    xs.into_iter().fold(f32::INFINITY, f32::min),
                    ys.into_iter().fold(f32::INFINITY, f32::min),
                    xs.into_iter().fold(f32::NEG_INFINITY, f32::max),
                    ys.into_iter().fold(f32::NEG_INFINITY, f32::max),
                )
            } else {
                (l[0], l[1], l[2], l[3])
            };
            cell_boxes.push([
                x1 * long_side + offset_x,
                y1 * long_side + offset_y,
                x2 * long_side + offset_x,
                y2 * long_side + offset_y,
            ]);
        }
    }
    let mean_score = if score_count > 0 {
        score_sum / score_count as f32
    } else {
        0.0
    };
    (tokens, cell_boxes, mean_score)
}

/// Fills a `RawTable`'s HTML structure tokens with the recognized OCR lines
/// whose centers fall inside each predicted cell box.
pub fn assemble_table_html(raw: &RawTable, ocr_lines: &[(String, Quad)]) -> String {
    let mut cell_texts: Vec<Vec<(f32, f32, String)>> = vec![Vec::new(); raw.cell_boxes.len()];
    for (text, quad) in ocr_lines {
        if text.trim().is_empty() {
            continue;
        }
        let cx = (quad[0].x + quad[1].x + quad[2].x + quad[3].x) as f32 / 4.0;
        let cy = (quad[0].y + quad[1].y + quad[2].y + quad[3].y) as f32 / 4.0;
        let mut best_cell: Option<usize> = None;
        let mut best_dist = f32::INFINITY;
        for (i, &[x1, y1, x2, y2]) in raw.cell_boxes.iter().enumerate() {
            let margin = 4.0;
            if cx >= x1 - margin && cx <= x2 + margin && cy >= y1 - margin && cy <= y2 + margin {
                let d = (cx - (x1 + x2) * 0.5).hypot(cy - (y1 + y2) * 0.5);
                if d < best_dist {
                    best_dist = d;
                    best_cell = Some(i);
                }
            }
        }
        if let Some(cell_idx) = best_cell {
            cell_texts[cell_idx].push((cy, cx, text.clone()));
        }
    }
    let rendered_cells: Vec<String> = cell_texts
        .into_iter()
        .map(|mut items| {
            items.sort_by(|a, b| {
                a.0.partial_cmp(&b.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            });
            let joined = items
                .into_iter()
                .map(|(_, _, t)| t)
                .collect::<Vec<_>>()
                .join(" ");
            escape_html(&joined)
        })
        .collect();

    let mut html = String::from("<table>");
    let has_tbody = raw.tokens.iter().any(|t| t == "<tbody>" || t == "<thead>");
    if !has_tbody {
        html.push_str("<tbody>");
    }
    let mut cell_idx = 0usize;
    let mut waiting_close_gt = false;
    for tok in &raw.tokens {
        if tok == "<td></td>" {
            html.push_str("<td>");
            if let Some(content) = rendered_cells.get(cell_idx) {
                html.push_str(content);
            }
            html.push_str("</td>");
            cell_idx += 1;
        } else if tok == "<td" {
            html.push_str("<td");
            waiting_close_gt = true;
        } else if tok == ">" && waiting_close_gt {
            html.push('>');
            if let Some(content) = rendered_cells.get(cell_idx) {
                html.push_str(content);
            }
            cell_idx += 1;
            waiting_close_gt = false;
        } else {
            html.push_str(tok);
        }
    }
    if !has_tbody {
        html.push_str("</tbody>");
    }
    html.push_str("</table>");
    html
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Point;

    #[test]
    fn missing_model_returns_none() {
        let dir = std::env::temp_dir().join("dc-ocr-table-missing-test");
        assert!(TableRecognizer::load(&dir, 1).is_none());
    }

    #[test]
    fn slanet_vocab_merges_no_span_td_to_end() {
        let raw: Vec<String> = DEFAULT_TABLE_DICT.iter().map(|s| (*s).to_owned()).collect();
        let vocab = build_slanet_vocab(&raw);
        assert_eq!(vocab.len(), 50);
        assert_eq!(vocab[0], "sos");
        assert_eq!(vocab[48], "<td></td>");
        assert_eq!(vocab[49], "eos");
    }

    #[test]
    fn assemble_table_html_maps_lines_into_cells() {
        let raw = RawTable {
            tokens: vec![
                "<tr>".into(),
                "<td></td>".into(),
                "<td></td>".into(),
                "</tr>".into(),
            ],
            cell_boxes: vec![[0.0, 0.0, 100.0, 50.0], [100.0, 0.0, 200.0, 50.0]],
            polygon: [[0.0, 0.0], [200.0, 0.0], [200.0, 50.0], [0.0, 50.0]],
            score: 0.99,
        };
        let q1 = [
            Point::new(10.0, 10.0),
            Point::new(80.0, 10.0),
            Point::new(80.0, 30.0),
            Point::new(10.0, 30.0),
        ];
        let q2 = [
            Point::new(110.0, 10.0),
            Point::new(180.0, 10.0),
            Point::new(180.0, 30.0),
            Point::new(110.0, 30.0),
        ];
        let html = assemble_table_html(&raw, &[("姓名".into(), q1), ("A&B".into(), q2)]);
        assert_eq!(
            html,
            "<table><tbody><tr><td>姓名</td><td>A&amp;B</td></tr></tbody></table>"
        );
    }
}
