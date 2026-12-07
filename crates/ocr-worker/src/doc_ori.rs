//! Optional whole-page orientation model (`PP-LCNet_x1_0_doc_ori`).
//!
//! The model predicts the page's current clockwise orientation (`0`, `90`,
//! `180`, `270` degrees). We invert that angle (`(360 - angle) % 360`) to get
//! the clockwise rotation needed to bring the page upright. A missing or
//! unreadable model is skipped: screenshots have a canonical orientation and
//! must still work without it.

use std::path::Path;

use anyhow::{Context, Result};
use ort::session::Session;
use ort::value::Tensor;

use crate::classify;
use crate::image_input::BgrImage;

pub const DOC_ORI_FILE: &str = "PP-LCNet_x1_0_doc_ori.onnx";
/// Below this probability the page is left untouched.
pub const DOC_ORI_THRESHOLD: f32 = 0.90;
/// The reference resizes the short side to 256, then center-crops 224x224.
const RESIZE_SHORT_SIDE: usize = 256;
const SIZE: usize = 224;
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

pub struct DocOrientation {
    session: Session,
}

impl DocOrientation {
    /// Loads the model when it is installed. An unusable file is reported on
    /// stderr and treated as absent, so a corrupt optional model never breaks
    /// the default OCR path.
    pub fn load(model_dir: &Path, threads: usize) -> Option<Self> {
        let path = model_dir.join(DOC_ORI_FILE);
        if !path.is_file() {
            return None;
        }
        match classify::load_session(&path, threads) {
            Ok(session) => {
                eprintln!("dc-ocr-worker: optional doc orientation model loaded");
                Some(Self { session })
            }
            Err(error) => {
                eprintln!("dc-ocr-worker: doc orientation model skipped: {error:#}");
                None
            }
        }
    }

    /// Returns the clockwise rotation and its confidence, or `None` when the
    /// page is already upright or the classifier is not confident enough.
    pub fn classify(&mut self, image: &BgrImage) -> Result<(Option<u16>, f32)> {
        // The official inference.yml does not squash the page: it scales the
        // short side to 256 and center-crops 224x224, preserving the aspect.
        let cropped = classify::resize_short_center_crop(image, RESIZE_SHORT_SIDE, SIZE);
        let input = classify::normalized_input(&cropped, SIZE, SIZE, MEAN, STD);
        let tensor = Tensor::from_array(([1usize, 3, SIZE, SIZE], input))?;
        let scores = classify::run_scores(&mut self.session, tensor)
            .context("doc orientation classification failed")?;
        Ok(rotation_from_scores(&scores))
    }
}

/// Maps class scores (observed clockwise page orientation: 0/90/180/270) to
/// the corrective clockwise angle needed to bring the page upright.
pub fn rotation_from_scores(scores: &[f32]) -> (Option<u16>, f32) {
    let (class, confidence) = classify::top_class(scores);
    if class != 0 && confidence >= DOC_ORI_THRESHOLD {
        let observed = ((class % 4) as u16) * 90;
        let corrective = (360 - observed) % 360;
        (Some(corrective), confidence)
    } else {
        (None, confidence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confident_quarter_turn_is_selected() {
        // Class 1 = page rotated 90° clockwise -> rotate 270° clockwise to fix.
        let (rotation, confidence) = rotation_from_scores(&[0.0, 12.0, 0.0, 0.0]);
        assert_eq!(rotation, Some(270));
        assert!(confidence > 0.99);
        // Class 2 = page upside down (180°) -> rotate 180° to fix.
        assert_eq!(rotation_from_scores(&[0.0, 0.0, 9.0, 0.0]).0, Some(180));
        // Class 3 = page rotated 270° clockwise (90° CCW) -> rotate 90° clockwise to fix.
        assert_eq!(rotation_from_scores(&[0.0, 0.0, 0.0, 9.0]).0, Some(90));
    }

    #[test]
    fn a_softmaxed_output_still_triggers_the_rotation() {
        // A second Softmax would map 0.997 to about 0.474, below the threshold.
        let (rotation, confidence) = rotation_from_scores(&[0.001, 0.997, 0.001, 0.001]);
        assert_eq!(rotation, Some(270));
        assert!((confidence - 0.997).abs() < 1e-6, "{confidence}");
    }

    #[test]
    fn an_upright_or_uncertain_page_is_left_alone() {
        // Already upright, even with certainty.
        assert_eq!(rotation_from_scores(&[12.0, 0.0, 0.0, 0.0]).0, None);
        // A near-uniform distribution stays below the 0.90 threshold.
        let (rotation, confidence) = rotation_from_scores(&[1.0, 1.1, 1.0, 1.0]);
        assert_eq!(rotation, None);
        assert!(confidence < DOC_ORI_THRESHOLD, "{confidence}");
    }

    #[test]
    fn a_missing_model_is_silently_skipped() {
        let directory = tempfile::tempdir().unwrap();
        assert!(DocOrientation::load(directory.path(), 1).is_none());
    }
}
