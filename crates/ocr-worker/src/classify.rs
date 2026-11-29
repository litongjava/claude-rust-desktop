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

/// Whether the scores already look like a probability distribution.
///
/// The official PaddleOCR/PaddleX exports include a final Softmax, but some
/// conversions stop at the logits. Applying softmax twice compresses a
/// confident `0.997` to `0.474` for four classes and would silently keep both
/// optional orientation stages below their 0.90 threshold.
fn is_probability_distribution(scores: &[f32]) -> bool {
    if scores.len() < 2 {
        return false;
    }
    let mut sum = 0.0f64;
    for score in scores {
        if !score.is_finite() || *score < 0.0 || *score > 1.001 {
            return false;
        }
        sum += f64::from(*score);
    }
    (sum - 1.0).abs() <= 1e-3
}

/// Returns the winning class and its probability.
///
/// A model that already ends in Softmax keeps its raw probabilities; raw
/// logits are normalized here instead.
pub fn top_class(scores: &[f32]) -> (usize, f32) {
    if scores.is_empty() {
        return (0, 0.0);
    }
    let mut best = 0usize;
    let mut best_score = f32::NEG_INFINITY;
    for (index, score) in scores.iter().enumerate() {
        if *score > best_score {
            best_score = *score;
            best = index;
        }
    }
    if is_probability_distribution(scores) {
        return (best, best_score);
    }
    let mut sum = 0.0f64;
    for score in scores {
        sum += f64::from(*score - best_score).exp();
    }
    let probability = if sum > 0.0 {
        (f64::from(best_score - best_score).exp() / sum) as f32
    } else {
        0.0
    };
    (best, probability)
}

/// Resizes the short side to `short_side` and center-crops a `crop`-pixel
/// square, matching the doc-orientation reference `Resize` + center-crop pair.
///
/// Only the cropped window is allocated: a decoded page may hold 16 MP, and
/// materializing the whole scaled copy of an extreme page could allocate many
/// times that. Sampling the composed coordinates is equivalent to resizing
/// first and cropping afterwards.
pub fn resize_short_center_crop(image: &BgrImage, short_side: usize, crop: usize) -> BgrImage {
    let (width, height) = (image.width, image.height);
    if width == 0 || height == 0 || crop == 0 {
        return BgrImage {
            width: crop,
            height: crop,
            pixels: vec![0u8; crop * crop * 3],
        };
    }
    let scale = short_side as f64 / width.min(height) as f64;
    let resized_width = ((width as f64 * scale).round() as usize).max(crop);
    let resized_height = ((height as f64 * scale).round() as usize).max(crop);
    let left = (resized_width - crop) / 2;
    let top = (resized_height - crop) / 2;
    let step_x = width as f64 / resized_width as f64;
    let step_y = height as f64 / resized_height as f64;
    let mut pixels = vec![0u8; crop * crop * 3];
    for y in 0..crop {
        let source_y = (((top + y) as f64 + 0.5) * step_y - 0.5).clamp(0.0, height as f64 - 1.0);
        let y0 = source_y.floor() as usize;
        let y1 = (y0 + 1).min(height - 1);
        let fy = source_y - y0 as f64;
        for x in 0..crop {
            let source_x =
                (((left + x) as f64 + 0.5) * step_x - 0.5).clamp(0.0, width as f64 - 1.0);
            let x0 = source_x.floor() as usize;
            let x1 = (x0 + 1).min(width - 1);
            let fx = source_x - x0 as f64;
            let destination = (y * crop + x) * 3;
            for channel in 0..3 {
                let p00 = f64::from(image.pixels[(y0 * width + x0) * 3 + channel]);
                let p01 = f64::from(image.pixels[(y0 * width + x1) * 3 + channel]);
                let p10 = f64::from(image.pixels[(y1 * width + x0) * 3 + channel]);
                let p11 = f64::from(image.pixels[(y1 * width + x1) * 3 + channel]);
                let top_value = p00 + (p01 - p00) * fx;
                let bottom_value = p10 + (p11 - p10) * fx;
                pixels[destination + channel] = (top_value + (bottom_value - top_value) * fy)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }
    }
    BgrImage {
        width: crop,
        height: crop,
        pixels,
    }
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
    // Export scripts disagree on the input tensor name (`x`, `image`,
    // `inputs`); use the name the loaded graph declares.
    let input_name = session
        .inputs
        .first()
        .map(|input| input.name.clone())
        .unwrap_or_else(|| "x".to_owned());
    let outputs = session
        .run(ort::inputs![input_name.as_str() => input])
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
    fn top_class_keeps_a_softmaxed_output_unchanged() {
        // The official exports already end in Softmax; a second pass would
        // turn 0.997 into roughly 0.474 and disable the orientation stages.
        let (class, confidence) = top_class(&[0.001, 0.997, 0.001, 0.001]);
        assert_eq!(class, 1);
        assert!((confidence - 0.997).abs() < 1e-6, "{confidence}");
        let (class, confidence) = top_class(&[0.01, 0.99]);
        assert_eq!(class, 1);
        assert!((confidence - 0.99).abs() < 1e-6, "{confidence}");
    }

    #[test]
    fn top_class_applies_softmax_over_raw_logits() {
        let (class, confidence) = top_class(&[0.0, 8.0, 0.0, 0.0]);
        assert_eq!(class, 1);
        assert!(confidence > 0.99, "{confidence}");
        // A sum far from 1.0 is not a probability distribution.
        assert!(!is_probability_distribution(&[0.0, 8.0, 0.0, 0.0]));
        let (class, confidence) = top_class(&[1.0, 2.0]);
        assert_eq!(class, 1);
        assert!((confidence - 0.731).abs() < 0.01, "{confidence}");
        assert_eq!(top_class(&[]), (0, 0.0));
    }

    #[test]
    fn top_class_falls_back_to_softmax_outside_the_probability_range() {
        // Negative values and values above 1 cannot be probabilities.
        assert!(!is_probability_distribution(&[-0.5, 1.5]));
        assert!(!is_probability_distribution(&[0.2, 0.2]));
        assert!(!is_probability_distribution(&[f32::NAN, 1.0]));
        assert!(is_probability_distribution(&[0.25, 0.75]));
        assert_eq!(top_class(&[]), (0, 0.0));
    }

    fn encoded(width: usize, height: usize) -> BgrImage {
        let mut pixels = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[x as u8, y as u8, 0]);
            }
        }
        BgrImage {
            width,
            height,
            pixels,
        }
    }

    #[test]
    fn short_side_resize_then_center_crop_keeps_the_middle() {
        // A 4x2 image is already at the requested short side, so this checks
        // the crop arithmetic without interpolation blur.
        let cropped = resize_short_center_crop(&encoded(4, 2), 2, 2);
        assert_eq!((cropped.width, cropped.height), (2, 2));
        assert_eq!(&cropped.pixels[0..3], &[1, 0, 0]);
        assert_eq!(&cropped.pixels[9..12], &[2, 1, 0]);

        // The same image rotated: the crop keeps the middle rows.
        let cropped = resize_short_center_crop(&encoded(2, 4), 2, 2);
        assert_eq!((cropped.width, cropped.height), (2, 2));
        assert_eq!(&cropped.pixels[0..3], &[0, 1, 0]);
        assert_eq!(&cropped.pixels[9..12], &[1, 2, 0]);
    }

    #[test]
    fn short_side_resize_scales_wide_and_tall_pages_before_cropping() {
        for (width, height) in [(100, 50), (50, 100), (32, 2016)] {
            let image = BgrImage {
                width,
                height,
                pixels: vec![7; width * height * 3],
            };
            let cropped = resize_short_center_crop(&image, 256, 224);
            assert_eq!(
                (cropped.width, cropped.height),
                (224, 224),
                "{width}x{height}"
            );
            // Uniform input stays uniform through the composed resize/crop.
            assert!(cropped.pixels.iter().all(|value| *value == 7));
        }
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
