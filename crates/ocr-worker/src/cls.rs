//! Optional text-line orientation model (`0` or `180` degrees).
//!
//! Either the newer `PP-LCNet_x0_25_textline_ori` or the classic
//! `ch_ppocr_mobile_v2.0_cls` is accepted. A missing model is skipped, so the
//! default screenshot path is unchanged.

use std::path::Path;

use anyhow::{Context, Result};
use ort::session::Session;
use ort::value::Tensor;

use crate::classify;
use crate::image_input::BgrImage;

/// The first installed model wins.
pub const CLS_FILES: &[&str] = &[
    "PP-LCNet_x0_25_textline_ori.onnx",
    "ch_ppocr_mobile_v2.0_cls.onnx",
];
/// Below this probability a line is left as detected.
pub const CLS_THRESHOLD: f32 = 0.90;
const WIDTH: usize = 192;
const HEIGHT: usize = 48;
const MEAN: [f32; 3] = [0.5; 3];
const STD: [f32; 3] = [0.5; 3];

pub struct TextlineOrientation {
    session: Session,
}

impl TextlineOrientation {
    pub fn load(model_dir: &Path, threads: usize) -> Option<Self> {
        for name in CLS_FILES {
            let path = model_dir.join(name);
            if !path.is_file() {
                continue;
            }
            return match classify::load_session(&path, threads) {
                Ok(session) => {
                    eprintln!("dc-ocr-worker: optional text-line orientation model loaded");
                    Some(Self { session })
                }
                Err(error) => {
                    eprintln!("dc-ocr-worker: text-line orientation skipped: {error:#}");
                    None
                }
            };
        }
        None
    }

    /// Whether this crop is upside down, with the classifier's confidence.
    pub fn is_upside_down(&mut self, line: &BgrImage) -> Result<(bool, f32)> {
        let input = classify::normalized_input(line, WIDTH, HEIGHT, MEAN, STD);
        let tensor = Tensor::from_array(([1usize, 3, HEIGHT, WIDTH], input))?;
        let scores = classify::run_scores(&mut self.session, tensor)
            .context("text line orientation classification failed")?;
        Ok(flip_from_scores(&scores))
    }
}

/// Class 1 with enough confidence means the line needs a 180-degree turn.
pub fn flip_from_scores(scores: &[f32]) -> (bool, f32) {
    let (class, confidence) = classify::top_class(scores);
    (class == 1 && confidence >= CLS_THRESHOLD, confidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_confident_upside_down_line_is_flipped() {
        let (flip, confidence) = flip_from_scores(&[0.0, 12.0]);
        assert!(flip);
        assert!(confidence > 0.99);
        assert!(!flip_from_scores(&[12.0, 0.0]).0);
        let (flip, confidence) = flip_from_scores(&[1.0, 1.05]);
        assert!(!flip);
        assert!(confidence < CLS_THRESHOLD, "{confidence}");
    }
}
