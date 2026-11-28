//! Image decoding and BGR conversion for the OCR pipeline.
//!
//! The reference pipeline consumes BGR u8 pixels. Everything here is bounded:
//! dimensions are checked before pixels are allocated, and unsupported or
//! animated inputs are rejected or reduced to their first frame explicitly.

use anyhow::{bail, Context, Result};
use deepseek_code_ocr_protocol::MAX_IMAGE_PIXELS;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, RgbaImage};
use std::io::Cursor;

#[derive(Debug, Clone)]
pub struct BgrImage {
    pub width: usize,
    pub height: usize,
    /// Interleaved BGR, `width * height * 3` bytes.
    pub pixels: Vec<u8>,
}

impl BgrImage {
    /// Copies an axis-aligned window. The caller clamps the window to bounds.
    pub fn crop(&self, x: usize, y: usize, width: usize, height: usize) -> BgrImage {
        let mut pixels = Vec::with_capacity(width * height * 3);
        for row in y..y + height {
            let start = (row * self.width + x) * 3;
            pixels.extend_from_slice(&self.pixels[start..start + width * 3]);
        }
        BgrImage {
            width,
            height,
            pixels,
        }
    }
}

#[cfg(test)]
impl BgrImage {
    pub fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let offset = (y * self.width + x) * 3;
        [
            self.pixels[offset],
            self.pixels[offset + 1],
            self.pixels[offset + 2],
        ]
    }
}

pub fn decode(bytes: &[u8]) -> Result<BgrImage> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("unrecognized image format")?;
    let format = reader.format();
    if !matches!(
        format,
        Some(ImageFormat::Png)
            | Some(ImageFormat::Jpeg)
            | Some(ImageFormat::Gif)
            | Some(ImageFormat::WebP)
    ) {
        bail!("only PNG, JPEG, GIF and WebP images are supported");
    }
    let (width, height) = reader.into_dimensions().context("invalid image header")?;
    let (width, height) = (width as u64, height as u64);
    if width == 0 || height == 0 {
        bail!("image has no pixels");
    }
    if width.saturating_mul(height) > MAX_IMAGE_PIXELS {
        bail!("image exceeds {MAX_IMAGE_PIXELS} pixels; crop or resize it first");
    }

    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("unrecognized image format")?;
    let mut decoder = reader.into_decoder().context("invalid image data")?;
    let orientation = decoder.orientation().ok();
    let decoded = DynamicImage::from_decoder(decoder).context("failed to decode image")?;
    let mut decoded = decoded;
    if let Some(orientation) = orientation {
        decoded.apply_orientation(orientation);
    }
    let (width, height) = decoded.dimensions();
    let rgba = decoded.to_rgba8();
    Ok(BgrImage {
        width: width as usize,
        height: height as usize,
        pixels: rgba_to_bgr(&rgba),
    })
}

fn rgba_to_bgr(image: &RgbaImage) -> Vec<u8> {
    let (width, height) = image.dimensions();
    let mut has_transparency = false;
    for pixel in image.pixels() {
        if pixel.0[3] != 255 {
            has_transparency = true;
            break;
        }
    }
    let background = if has_transparency {
        let mut luminance_sum = 0.0f64;
        let mut count = 0u64;
        for pixel in image.pixels() {
            if pixel.0[3] == 0 {
                continue;
            }
            luminance_sum += 0.299 * f64::from(pixel.0[0])
                + 0.587 * f64::from(pixel.0[1])
                + 0.114 * f64::from(pixel.0[2]);
            count += 1;
        }
        if count == 0 || luminance_sum / (count as f64) < 128.0 {
            255u8
        } else {
            0u8
        }
    } else {
        255
    };

    let mut out = Vec::with_capacity(width as usize * height as usize * 3);
    for pixel in image.pixels() {
        let [r, g, b, a] = pixel.0;
        let blend = |channel: u8| -> u8 {
            if a == 255 {
                channel
            } else {
                let alpha = f32::from(a) / 255.0;
                (f32::from(channel) * alpha + f32::from(background) * (1.0 - alpha)).round() as u8
            }
        };
        out.extend_from_slice(&[blend(b), blend(g), blend(r)]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn transparent_pixels_use_a_readable_background() {
        let mut image: RgbaImage = ImageBuffer::new(2, 1);
        image.put_pixel(0, 0, Rgba([0, 0, 0, 0]));
        image.put_pixel(1, 0, Rgba([0, 0, 0, 255]));
        let bgr = rgba_to_bgr(&image);
        // The average luminance is dark, so the transparent pixel becomes white.
        assert_eq!(&bgr[0..3], &[255, 255, 255]);
        assert_eq!(&bgr[3..6], &[0, 0, 0]);
    }
}
