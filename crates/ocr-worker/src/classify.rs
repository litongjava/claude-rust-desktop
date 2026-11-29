//! Shared preprocessing and score handling for the optional small models.
//!
//! Both the whole-page orientation model and the text-line orientation model
//! take a normalized BGR image and emit class logits. Keeping this arithmetic
//! in one place makes it directly testable without ONNX Runtime.

use anyhow::{bail, Context, Result};
use ort::session::Session;
use ort::value::Tensor;

use crate::geometry::resize_bilinear;
use crate::image_input::BgrImage;

/// Softmax over the class logits, returning the winning class and probability.
pub fn top_class(scores: &[f32]) -> (usize, f32) {
    if scores.is_empty() {
        return (0, 0.0);
    }
    let max = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut sum = 0.0f64;
    let mut best = 0usize;
    let mut best_score = f32::NEG_INFINITY;
    for (index, score) in scores.iter().enumerate() {
        sum += f64::from(*score - max).exp();
        if *score > best_score {
            best_score = *score;
            best = index;
        }
    }
    let probability = if sum > 0.0 {
        (f64::from(best_score - max).exp() / sum) as f32
    } else {
        0.0
    };
    (best, probability)
}

/// Builds `[1, 3, width, height]` normalized CHW BGR input.
///
/// The reference preprocessing is `(pixel / 255 - mean) / std`; the caller
/// passes the mean and standard deviation in BGR order, matching the
/// OpenCV-based reference pipeline.
pub fn normalized_input(
    image: &BgrImage,
    width: usize,
    height: usize,
    mean: [f32; 3],
    std: [f32; 3],
) -> Vec<f32> {
    let resized = resize_bilinear(image, width, height);
    let mut data = vec![0f32; 3 * width * height];
    for y in 0..height {
        for x in 0..width {
            let source = (y * width + x) * 3;
            let destination = y * width + x;
            for channel in 0..3 {
                let value = f32::from(resized.pixels[source + channel]) / 255.0;
                data[channel * width * height + destination] =
                    (value - mean[channel]) / std[channel];
            }
        }
    }
    data
}

/// Loads an optional classification model on the CPU provider.
///
/// These models are small and run after the main sessions; keeping them on the
/// CPU avoids tying the optional stage to whichever provider the main sessions
/// negotiated.
pub fn load_session(path: &std::path::Path, threads: usize) -> Result<Session> {
    Session::builder()?
        .with_parallel_execution(false)?
        .with_intra_threads(threads.clamp(1, 4))?
        .commit_from_file(path)
        .with_context(|| format!("cannot load {}", path.display()))
}

/// Runs a single-input classification session and returns its class scores.
pub fn run_scores(session: &mut Session, input: Tensor<f32>) -> Result<Vec<f32>> {
    let outputs = session
        .run(ort::inputs!["x" => input])
        .context("classification inference failed")?;
    let output = outputs
        .iter()
        .next()
        .map(|(_, value)| value)
        .context("classification model returned no output")?;
    let (shape, values) = output
        .try_extract_tensor::<f32>()
        .context("classification output is not float32")?;
    let classes = shape.as_ref().last().copied().unwrap_or(0) as usize;
    if classes == 0 || values.len() < classes {
        bail!("classification output is empty");
    }
    Ok(values[values.len() - classes..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_class_applies_softmax_over_logits() {
        let (class, confidence) = top_class(&[0.0, 8.0, 0.0, 0.0]);
        assert_eq!(class, 1);
        assert!(confidence > 0.99, "{confidence}");
        let (class, confidence) = top_class(&[0.0, 1.0, 0.0, 0.0]);
        assert_eq!(class, 1);
        assert!((confidence - 0.475).abs() < 0.01, "{confidence}");
        assert_eq!(top_class(&[]), (0, 0.0));
    }

    #[test]
    fn normalization_uses_bgr_channels_and_the_reference_formula() {
        // One white pixel: B=G=R=255.
        let image = BgrImage {
            width: 1,
            height: 1,
            pixels: vec![255, 255, 255],
        };
        let input = normalized_input(&image, 1, 1, [0.0; 3], [1.0; 3]);
        assert_eq!(input, vec![1.0, 1.0, 1.0]);
        // A pure red pixel (B=0, G=0, R=255) must land in the third channel.
        let red = BgrImage {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 255],
        };
        let input = normalized_input(&red, 1, 1, [0.5; 3], [0.5; 3]);
        assert_eq!(input, vec![-1.0, -1.0, 1.0]);
        // ImageNet-style mean/std, as used by the orientation model.
        let input = normalized_input(&image, 1, 1, [0.485, 0.456, 0.406], [0.229, 0.224, 0.225]);
        assert!((input[0] - (1.0 - 0.485) / 0.229).abs() < 1e-5);
        assert!((input[2] - (1.0 - 0.406) / 0.225).abs() < 1e-5);
    }

    #[test]
    fn normalization_resizes_to_the_requested_shape() {
        let image = BgrImage {
            width: 4,
            height: 3,
            pixels: vec![128; 4 * 3 * 3],
        };
        let input = normalized_input(&image, 192, 48, [0.5; 3], [0.5; 3]);
        assert_eq!(input.len(), 3 * 48 * 192);
    }
}
