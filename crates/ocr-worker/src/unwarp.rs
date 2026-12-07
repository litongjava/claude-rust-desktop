//! Optional whole-page document unwarping model (`UVDoc.onnx`).
//!
//! Flattens curled book pages, creases, and perspective distortion before text
//! detection. A missing or unreadable model is skipped silently so normal
//! screenshots and flat scans work without it.

use std::path::Path;

use anyhow::{bail, Context, Result};
use ort::session::Session;
use ort::value::Tensor;

use crate::classify;
use crate::geometry::resize_bilinear;
use crate::image_input::BgrImage;

pub const UNWARP_FILE: &str = "UVDoc.onnx";
/// Cap the longest edge before running full-image CNN unwarping on CPU.
const MAX_UNWARP_SIDE: usize = 2000;

pub struct DocUnwarp {
    session: Session,
}

impl DocUnwarp {
    /// Loads `UVDoc.onnx` when installed. Any failure is logged to stderr and
    /// treated as absent so the default OCR path is never broken.
    pub fn load(model_dir: &Path, threads: usize) -> Option<Self> {
        let path = model_dir.join(UNWARP_FILE);
        if !path.is_file() {
            return None;
        }
        match classify::load_session(&path, threads) {
            Ok(session) => {
                eprintln!("dc-ocr-worker: optional doc unwarp model loaded");
                Some(Self { session })
            }
            Err(error) => {
                eprintln!("dc-ocr-worker: doc unwarp model skipped: {error:#}");
                None
            }
        }
    }

    /// Flattens a curled or warped page image and returns the unwarped BGR image.
    pub fn unwarp(&mut self, image: &BgrImage) -> Result<BgrImage> {
        if image.width == 0 || image.height == 0 {
            bail!("cannot unwarp an empty image");
        }
        let resized;
        let source = if let Some((target_w, target_h)) =
            bounded_size(image.width, image.height, MAX_UNWARP_SIDE)
        {
            resized = resize_bilinear(image, target_w, target_h);
            &resized
        } else {
            image
        };

        let input_data = bgr_to_nchw(source);
        let tensor = Tensor::from_array(([1usize, 3, source.height, source.width], input_data))
            .context("building UVDoc input tensor failed")?;
        let input_name = self
            .session
            .inputs
            .first()
            .map(|input| input.name.clone())
            .unwrap_or_else(|| "image".to_owned());
        let outputs = self
            .session
            .run(ort::inputs![input_name.as_str() => tensor])
            .context("UVDoc inference failed")?;
        let output = outputs
            .get("fetch_name_0")
            .or_else(|| outputs.get("output"))
            .or_else(|| (outputs.len() > 0).then(|| &outputs[0]))
            .context("UVDoc returned no output tensor")?;
        let (shape, values) = output
            .try_extract_tensor::<f32>()
            .context("UVDoc output is not float32")?;
        if shape.len() != 4 || shape[0] != 1 || shape[1] != 3 || shape[2] <= 0 || shape[3] <= 0 {
            bail!("unexpected UVDoc output shape: {:?}", &shape[..]);
        }
        let out_h = shape[2] as usize;
        let out_w = shape[3] as usize;
        nchw_to_bgr(values, out_w, out_h)
    }
}

/// Returns `(width, height)` when the longest side exceeds `max_side`, or
/// `None` when the image already fits.
pub(crate) fn bounded_size(width: usize, height: usize, max_side: usize) -> Option<(usize, usize)> {
    let longest = width.max(height);
    if longest <= max_side || longest == 0 {
        return None;
    }
    let scale = max_side as f64 / longest as f64;
    let new_w = ((width as f64 * scale).round() as usize).max(1);
    let new_h = ((height as f64 * scale).round() as usize).max(1);
    Some((new_w, new_h))
}

/// Converts a BGR image into `[1, 3, H, W]` float32 normalized to `[0.0, 1.0]`.
pub(crate) fn bgr_to_nchw(image: &BgrImage) -> Vec<f32> {
    let plane = image.width * image.height;
    let mut data = vec![0.0f32; plane * 3];
    for (idx, px) in image.pixels.chunks_exact(3).enumerate() {
        data[idx] = f32::from(px[0]) / 255.0;
        data[plane + idx] = f32::from(px[1]) / 255.0;
        data[2 * plane + idx] = f32::from(px[2]) / 255.0;
    }
    data
}

/// Converts a `[1, 3, H, W]` float32 tensor in `[0.0, 1.0]` back into a BGR image.
pub(crate) fn nchw_to_bgr(values: &[f32], width: usize, height: usize) -> Result<BgrImage> {
    let plane = width
        .checked_mul(height)
        .context("UVDoc output dimensions overflow")?;
    let expected = plane
        .checked_mul(3)
        .context("UVDoc output buffer size overflow")?;
    if values.len() != expected {
        bail!(
            "UVDoc output length {} does not match 3x{}x{} ({expected})",
            values.len(),
            height,
            width
        );
    }
    let mut pixels = vec![0u8; expected];
    for idx in 0..plane {
        let base = idx * 3;
        pixels[base] = to_u8(values[idx]);
        pixels[base + 1] = to_u8(values[plane + idx]);
        pixels[base + 2] = to_u8(values[2 * plane + idx]);
    }
    Ok(BgrImage {
        width,
        height,
        pixels,
    })
}

fn to_u8(value: f32) -> u8 {
    if !value.is_finite() {
        return 0;
    }
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgr_nchw_round_trips_and_clamps_out_of_range_values() {
        let img = BgrImage {
            width: 2,
            height: 2,
            pixels: vec![
                10, 20, 30, 40, 50, 60, // row 0
                70, 80, 90, 255, 0, 128, // row 1
            ],
        };
        let tensor = bgr_to_nchw(&img);
        let back = nchw_to_bgr(&tensor, 2, 2).unwrap();
        assert_eq!(back.width, 2);
        assert_eq!(back.height, 2);
        assert_eq!(back.pixels, img.pixels);

        let clamped = nchw_to_bgr(&[-0.5, 1.5, f32::NAN], 1, 1).unwrap();
        assert_eq!(clamped.pixels, vec![0, 255, 0]);
    }

    #[test]
    fn bounded_size_only_shrinks_oversized_images() {
        assert_eq!(bounded_size(1200, 1600, 2000), None);
        assert_eq!(bounded_size(4000, 2000, 2000), Some((2000, 1000)));
        assert_eq!(bounded_size(1000, 4000, 2000), Some((500, 2000)));
    }

    #[test]
    fn a_missing_model_is_silently_skipped() {
        let dir = std::env::temp_dir().join("dc-ocr-no-unwarp-model");
        assert!(DocUnwarp::load(&dir, 1).is_none());
    }
}
