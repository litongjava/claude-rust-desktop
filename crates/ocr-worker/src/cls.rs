//! Optional text-line orientation model (`0` or `180` degrees).
//!
//! Either the newer `PP-LCNet_x0_25_textline_ori` or the classic
//! `ch_ppocr_mobile_v2.0_cls` is accepted. The two exports do not share
//! preprocessing, so the loaded file name selects its own geometry and
//! normalization. A missing model is skipped, so the default screenshot path
//! is unchanged.

use std::path::Path;

use anyhow::{Context, Result};
use ort::session::Session;
use ort::value::Tensor;

use crate::classify;
use crate::geometry::resize_bilinear;
use crate::image_input::BgrImage;

/// The first installed model wins.
pub const CLS_FILES: &[&str] = &[
    "PP-LCNet_x0_25_textline_ori.onnx",
    "ch_ppocr_mobile_v2.0_cls.onnx",
];
/// Below this probability a line is left as detected.
pub const CLS_THRESHOLD: f32 = 0.90;

const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];
const HALF: [f32; 3] = [0.5; 3];

/// Preprocessing declared by the two supported text-line exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClsModelKind {
    /// `PP-LCNet_x0_25_textline_ori.onnx`: 160x80 tensor, ImageNet mean/std,
    /// the line is resized directly to the model input.
    LcNet160x80,
    /// `ch_ppocr_mobile_v2.0_cls.onnx`: 192x48 tensor, aspect-preserving resize
    /// to height 48, right zero padding to 192, mean/std 0.5.
    ClassicCls192x48,
}

impl ClsModelKind {
    fn from_file(name: &str) -> Self {
        if name.contains("textline_ori") {
            Self::LcNet160x80
        } else {
            Self::ClassicCls192x48
        }
    }

    fn size(self) -> (usize, usize) {
        match self {
            Self::LcNet160x80 => (160, 80),
            Self::ClassicCls192x48 => (192, 48),
        }
    }

    /// The normalized CHW input for one line and its `(width, height)`.
    fn preprocess(self, line: &BgrImage) -> (Vec<f32>, usize, usize) {
        let (width, height) = self.size();
        let data = match self {
            Self::LcNet160x80 => {
                classify::normalized_input(line, width, height, IMAGENET_MEAN, IMAGENET_STD)
            }
            Self::ClassicCls192x48 => classic_line_input(line, width, height),
        };
        (data, width, height)
    }
}

/// The classic classifier's reference `resize_norm_img`: keep the aspect ratio
/// while scaling the height to `height`, then leave the right side as zero
/// padding after normalization.
fn classic_line_input(line: &BgrImage, width: usize, height: usize) -> Vec<f32> {
    let ratio = line.width as f64 / line.height.max(1) as f64;
    let resized_width = ((height as f64 * ratio).ceil() as usize).clamp(1, width);
    let resized = resize_bilinear(line, resized_width, height);
    let normalized = classify::normalized_input(&resized, resized_width, height, HALF, HALF);
    let mut data = vec![0f32; 3 * width * height];
    for channel in 0..3 {
        let source_channel = channel * resized_width * height;
        let destination_channel = channel * width * height;
        for y in 0..height {
            let source = source_channel + y * resized_width;
            let destination = destination_channel + y * width;
            data[destination..destination + resized_width]
                .copy_from_slice(&normalized[source..source + resized_width]);
        }
    }
    data
}

pub struct TextlineOrientation {
    session: Session,
    kind: ClsModelKind,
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
                    eprintln!(
                        "dc-ocr-worker: optional text-line orientation model loaded ({name})"
                    );
                    Some(Self {
                        session,
                        kind: ClsModelKind::from_file(name),
                    })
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
        let (data, width, height) = self.kind.preprocess(line);
        let tensor = Tensor::from_array(([1usize, 3, height, width], data))?;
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
        // The official export already ends in Softmax.
        let (flip, confidence) = flip_from_scores(&[0.01, 0.99]);
        assert!(flip);
        assert!((confidence - 0.99).abs() < 1e-6, "{confidence}");
    }

    #[test]
    fn the_lcnet_model_uses_160x80_imagenet_normalization() {
        let line = BgrImage {
            width: 320,
            height: 80,
            pixels: vec![255; 320 * 80 * 3],
        };
        let (data, width, height) = ClsModelKind::LcNet160x80.preprocess(&line);
        assert_eq!((width, height), (160, 80));
        assert_eq!(data.len(), 3 * 80 * 160);
        let expected = (1.0 - 0.485) / 0.229;
        assert!((data[0] - expected).abs() < 1e-5, "{}", data[0]);
    }

    #[test]
    fn the_classic_model_keeps_aspect_ratio_and_pads_on_the_right() {
        // A square line only fills the first 48 columns of the 192-wide input.
        let line = BgrImage {
            width: 48,
            height: 48,
            pixels: vec![255; 48 * 48 * 3],
        };
        let (data, width, height) = ClsModelKind::ClassicCls192x48.preprocess(&line);
        assert_eq!((width, height), (192, 48));
        assert_eq!(data.len(), 3 * 48 * 192);
        // White maps to +1 with mean/std 0.5.
        assert_eq!(data[0], 1.0);
        assert_eq!(data[47], 1.0);
        assert_eq!(data[48], 0.0);
        // Every channel plane follows the same layout.
        let plane = 48 * 192;
        for channel in 0..3 {
            assert_eq!(data[channel * plane], 1.0);
            assert_eq!(data[channel * plane + 47], 1.0);
            assert_eq!(data[channel * plane + 48], 0.0);
        }
    }

    #[test]
    fn a_wide_classic_line_fills_the_reference_width() {
        let line = BgrImage {
            width: 384,
            height: 48,
            pixels: vec![255; 384 * 48 * 3],
        };
        let (data, _, _) = ClsModelKind::ClassicCls192x48.preprocess(&line);
        // 192 columns are entirely filled, so the last column is not padding.
        let plane = 48 * 192;
        for channel in 0..3 {
            assert_eq!(data[channel * plane + 191], 1.0);
        }
    }

    #[test]
    fn the_model_kind_follows_the_loaded_file_name() {
        assert_eq!(
            ClsModelKind::from_file("PP-LCNet_x0_25_textline_ori.onnx"),
            ClsModelKind::LcNet160x80
        );
        assert_eq!(
            ClsModelKind::from_file("ch_ppocr_mobile_v2.0_cls.onnx"),
            ClsModelKind::ClassicCls192x48
        );
    }
}
