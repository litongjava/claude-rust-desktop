//! Optional mathematical formula recognition (`PP-FormulaNet_plus-S.onnx` +
//! `unimernet_tokenizer.json`).
//!
//! Runs on `display_formula` / `inline_formula` regions detected by
//! `PP-DocLayoutV4` (or the full image when `use_formula` is requested without
//! layout formula regions) and decodes the autoregressive ONNX token IDs into
//! a LaTeX string.

use crate::image_input::BgrImage;
use anyhow::{bail, Context, Result};
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

pub const FORMULA_MODEL_FILE: &str = "PP-FormulaNet_plus-S.onnx";
pub const FORMULA_TOKENIZER_FILE: &str = "unimernet_tokenizer.json";

const FORMULA_SIZE: usize = 384;
const BOS_ID: i64 = 0;
const PAD_ID: i64 = 1;
const EOS_ID: i64 = 2;
const UNK_ID: i64 = 3;

pub struct FormulaRecognizer {
    session: Session,
    id_to_token: HashMap<i64, String>,
}

impl FormulaRecognizer {
    /// Loads `PP-FormulaNet_plus-S.onnx` and `unimernet_tokenizer.json` if
    /// present; missing files are silent so the optional stage never blocks
    /// default OCR.
    pub fn load(model_dir: &Path, intra_threads: usize) -> Option<Self> {
        let model_path = model_dir.join(FORMULA_MODEL_FILE);
        let tok_path = model_dir.join(FORMULA_TOKENIZER_FILE);
        if !model_path.is_file() || !tok_path.is_file() {
            return None;
        }
        let tok_text = match std::fs::read_to_string(&tok_path) {
            Ok(text) => text,
            Err(error) => {
                eprintln!(
                    "dc-ocr-worker: ignoring unreadable formula tokenizer {}: {error}",
                    tok_path.display()
                );
                return None;
            }
        };
        let id_to_token = match parse_tokenizer_vocab(&tok_text) {
            Ok(map) => map,
            Err(error) => {
                eprintln!(
                    "dc-ocr-worker: ignoring invalid formula tokenizer {}: {error:#}",
                    tok_path.display()
                );
                return None;
            }
        };
        let bytes = match std::fs::read(&model_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!(
                    "dc-ocr-worker: ignoring unreadable formula model {}: {error}",
                    model_path.display()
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
                    "dc-ocr-worker: ignoring formula model {}: {error}",
                    model_path.display()
                );
                return None;
            }
        };
        eprintln!("dc-ocr-worker: optional formula recognition model loaded ({FORMULA_MODEL_FILE})");
        Some(Self {
            session,
            id_to_token,
        })
    }

    /// Recognizes a single formula crop and returns its decoded LaTeX string.
    pub fn recognize(&mut self, crop: &BgrImage) -> Result<String> {
        if crop.width < 4 || crop.height < 4 {
            return Ok(String::new());
        }
        let tensor_data = preprocess_formula(crop);
        let input = Tensor::from_array(([1usize, 1, FORMULA_SIZE, FORMULA_SIZE], tensor_data))
            .context("formula input tensor failed")?;
        let input_name = self
            .session
            .inputs
            .first()
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "x".to_owned());
        let outputs = self
            .session
            .run(ort::inputs![input_name.as_str() => input])
            .context("formula recognition inference failed")?;
        let output = outputs
            .get("fetch_name_0")
            .or_else(|| outputs.get("output"))
            .or_else(|| (outputs.len() > 0).then(|| &outputs[0]))
            .context("formula model returned no output")?;
        let (_shape, ids) = output
            .try_extract_tensor::<i64>()
            .context("formula output is not int64")?;
        Ok(decode_token_ids(&self.id_to_token, ids))
    }
}

fn parse_tokenizer_vocab(json_text: &str) -> Result<HashMap<i64, String>> {
    let root: Value = serde_json::from_str(json_text).context("tokenizer JSON parse failed")?;
    let mut map = HashMap::new();
    if let Some(vocab) = root
        .get("model")
        .and_then(|m| m.get("vocab"))
        .and_then(Value::as_object)
    {
        for (token, id) in vocab {
            if let Some(id_num) = id.as_i64() {
                map.insert(id_num, token.clone());
            }
        }
    }
    if let Some(added) = root.get("added_tokens").and_then(Value::as_array) {
        for item in added {
            if let (Some(id_num), Some(content)) = (
                item.get("id").and_then(Value::as_i64),
                item.get("content").and_then(Value::as_str),
            ) {
                map.insert(id_num, content.to_owned());
            }
        }
    }
    if map.is_empty() {
        bail!("tokenizer vocabulary is empty");
    }
    Ok(map)
}

fn preprocess_formula(crop: &BgrImage) -> Vec<f32> {
    // 1. Convert BGR to grayscale and find tight non-white bounding box.
    let w = crop.width;
    let h = crop.height;
    let mut gray = vec![255u8; w * h];
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found_ink = false;
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 3;
            let b = f32::from(crop.pixels[idx]);
            let g = f32::from(crop.pixels[idx + 1]);
            let r = f32::from(crop.pixels[idx + 2]);
            let luma = (0.299 * r + 0.587 * g + 0.114 * b).round().clamp(0.0, 255.0) as u8;
            gray[y * w + x] = luma;
            if luma < 245 {
                found_ink = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let (cx0, cy0, cw, ch) = if found_ink {
        (min_x, min_y, max_x - min_x + 1, max_y - min_y + 1)
    } else {
        (0, 0, w, h)
    };

    // 2. Resize keeping aspect ratio into FORMULA_SIZE x FORMULA_SIZE,
    //    center-pasted onto a white (255) canvas, normalized (v/255 - 0.5)/0.5.
    let scale = (FORMULA_SIZE as f64 / cw as f64).min(FORMULA_SIZE as f64 / ch as f64);
    let rw = ((cw as f64 * scale).round() as usize).clamp(1, FORMULA_SIZE);
    let rh = ((ch as f64 * scale).round() as usize).clamp(1, FORMULA_SIZE);
    let pad_x = (FORMULA_SIZE - rw) / 2;
    let pad_y = (FORMULA_SIZE - rh) / 2;

    // White pixel normalized: (255/255 - 0.5)/0.5 = 1.0
    let mut canvas = vec![1.0f32; FORMULA_SIZE * FORMULA_SIZE];
    let sx_ratio = cw as f64 / rw as f64;
    let sy_ratio = ch as f64 / rh as f64;
    for y in 0..rh {
        let src_y = ((y as f64 + 0.5) * sy_ratio - 0.5).clamp(0.0, (ch - 1) as f64);
        let y0 = src_y.floor() as usize;
        let y1 = (y0 + 1).min(ch - 1);
        let fy = src_y - y0 as f64;
        for x in 0..rw {
            let src_x = ((x as f64 + 0.5) * sx_ratio - 0.5).clamp(0.0, (cw - 1) as f64);
            let x0 = src_x.floor() as usize;
            let x1 = (x0 + 1).min(cw - 1);
            let fx = src_x - x0 as f64;
            let p00 = f64::from(gray[(cy0 + y0) * w + (cx0 + x0)]);
            let p01 = f64::from(gray[(cy0 + y0) * w + (cx0 + x1)]);
            let p10 = f64::from(gray[(cy0 + y1) * w + (cx0 + x0)]);
            let p11 = f64::from(gray[(cy0 + y1) * w + (cx0 + x1)]);
            let top = p00 + (p01 - p00) * fx;
            let bot = p10 + (p11 - p10) * fx;
            let val = (top + (bot - top) * fy) as f32;
            canvas[(pad_y + y) * FORMULA_SIZE + (pad_x + x)] = (val / 255.0 - 0.5) / 0.5;
        }
    }
    canvas
}

fn decode_token_ids(id_to_token: &HashMap<i64, String>, ids: &[i64]) -> String {
    let mut raw = String::new();
    for &tid in ids {
        if tid == EOS_ID {
            if !raw.is_empty() {
                break;
            }
            continue;
        }
        if tid == BOS_ID || tid == PAD_ID || tid == UNK_ID {
            continue;
        }
        if let Some(tok) = id_to_token.get(&tid) {
            raw.push_str(tok);
        }
    }
    raw.replace('\u{0120}', " ")
        .replace('\u{010A}', "\n")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_model_returns_none() {
        let dir = std::env::temp_dir().join("dc-ocr-formula-missing-test");
        assert!(FormulaRecognizer::load(&dir, 1).is_none());
    }

    #[test]
    fn decode_token_ids_stops_at_eos_and_unescapes_bpe_spaces() {
        let mut map = HashMap::new();
        map.insert(10, "x".into());
        map.insert(11, "\u{0120}+".into());
        map.insert(12, "\u{0120}y".into());
        map.insert(13, "\u{0120}=".into());
        map.insert(14, "\u{0120}z".into());
        map.insert(99, "ignored".into());
        let decoded = decode_token_ids(&map, &[0, 0, 10, 11, 12, 13, 14, 2, 99]);
        assert_eq!(decoded, "x + y = z");
    }

    #[test]
    fn preprocess_formula_tight_crops_and_normalizes() {
        let mut pixels = vec![255u8; 40 * 20 * 3];
        // Place a small black mark in the center
        for y in 8..12 {
            for x in 15..25 {
                let idx = (y * 40 + x) * 3;
                pixels[idx] = 0;
                pixels[idx + 1] = 0;
                pixels[idx + 2] = 0;
            }
        }
        let img = BgrImage {
            width: 40,
            height: 20,
            pixels,
        };
        let tensor = preprocess_formula(&img);
        assert_eq!(tensor.len(), FORMULA_SIZE * FORMULA_SIZE);
        // Top-left corner is white padding (+1.0), center is black ink (-1.0).
        assert!((tensor[0] - 1.0).abs() < 1e-4);
        let center = tensor[(FORMULA_SIZE / 2) * FORMULA_SIZE + (FORMULA_SIZE / 2)];
        assert!(center < -0.5, "center={center}");
    }
}
