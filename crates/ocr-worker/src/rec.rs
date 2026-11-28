//! PP-OCRv6 recognition: batching, CTC decoding and dictionary validation.

use crate::geometry::resize_bilinear;
use crate::image_input::BgrImage;
use anyhow::{bail, Context, Result};
use ort::session::Session;
use ort::value::Tensor;

const REC_HEIGHT: usize = 48;
const MIN_REC_WIDTH: f64 = 320.0;
/// Deliberately smaller than the reference default (6) so one desktop CPU
/// request stays bounded.
const REC_BATCH_SIZE: usize = 2;
/// Safety bound only. Recognition must preserve each line's aspect ratio; the
/// working image is at most 2016 pixels wide and the thinnest detected line is
/// 5 pixels, so a proportional row cannot exceed `48 * 2016 / 5 ≈ 19,354` and
/// this bound never squashes a real line.
const MAX_REC_WIDTH: usize = 20_480;
const DICTIONARY_LINES: usize = 18_708;
pub const DICTIONARY_CLASSES: usize = DICTIONARY_LINES + 2;
const BLANK_ID: usize = 0;

pub struct Recognizer {
    session: Session,
    dictionary: Vec<String>,
}

impl Recognizer {
    pub fn load(bytes: &[u8], intra_threads: usize) -> Result<Self> {
        let session = Session::builder()?
            .with_parallel_execution(false)?
            .with_intra_threads(intra_threads)?
            .commit_from_memory(bytes)
            .context("failed to create recognition session")?;
        let character = session
            .metadata()?
            .custom("character")?
            .context("recognition model has no embedded dictionary")?;
        let mut dictionary: Vec<String> = character.lines().map(str::to_owned).collect();
        if dictionary.len() == DICTIONARY_LINES + 1
            && dictionary.last().is_some_and(|line| line.is_empty())
        {
            dictionary.pop();
        }
        if dictionary.len() != DICTIONARY_LINES {
            bail!(
                "unexpected OCR dictionary length {} (expected {DICTIONARY_LINES})",
                dictionary.len()
            );
        }
        Ok(Self {
            session,
            dictionary,
        })
    }

    pub fn recognize(
        &mut self,
        crops: &[BgrImage],
        min_confidence: f32,
    ) -> Result<(Vec<(String, f32)>, usize)> {
        if crops.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let Self {
            session,
            dictionary,
        } = self;
        let mut order: Vec<usize> = (0..crops.len()).collect();
        order.sort_by(|a, b| {
            aspect(&crops[*a])
                .partial_cmp(&aspect(&crops[*b]))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut results: Vec<(String, f32)> = vec![(String::new(), 0.0); crops.len()];
        let mut dropped = 0usize;
        for chunk in order.chunks(REC_BATCH_SIZE) {
            let batch_width = batch_width(chunk.iter().map(|index| &crops[*index]));
            let mut batch = Vec::with_capacity(chunk.len() * 3 * REC_HEIGHT * batch_width);
            for index in chunk {
                batch.extend(normalized_line(&crops[*index], batch_width));
            }
            let batch_size = chunk.len();
            let input = Tensor::from_array(([batch_size, 3, REC_HEIGHT, batch_width], batch))?;
            let outputs = session
                .run(ort::inputs!["x" => input])
                .context("recognition inference failed")?;
            let output = outputs
                .get("fetch_name_0")
                .or_else(|| outputs.get("output"))
                .context("recognition model returned no output")?;
            let (shape, probabilities) = output
                .try_extract_tensor::<f32>()
                .context("recognition output is not float32")?;
            let dims = shape.as_ref();
            if dims.len() != 3 {
                bail!("unexpected recognition output rank {}", dims.len());
            }
            let (output_batch, steps, classes) =
                (dims[0] as usize, dims[1] as usize, dims[2] as usize);
            if output_batch != batch_size || classes != DICTIONARY_CLASSES {
                bail!(
                    "recognition output [{output_batch},{steps},{classes}] does not match batch {batch_size} and {DICTIONARY_CLASSES} classes"
                );
            }
            for (offset, index) in chunk.iter().enumerate() {
                let (text, score) = Self::decode(
                    dictionary,
                    &probabilities[offset * steps * classes..(offset + 1) * steps * classes],
                    steps,
                    classes,
                );
                if score < min_confidence && !text.is_empty() {
                    dropped += 1;
                    results[*index] = (String::new(), score);
                } else {
                    results[*index] = (text, score);
                }
            }
        }
        Ok((results, dropped))
    }

    fn decode(
        dictionary: &[String],
        probabilities: &[f32],
        steps: usize,
        classes: usize,
    ) -> (String, f32) {
        let mut text = String::new();
        let mut confidence_sum = 0.0f64;
        let mut kept = 0usize;
        let mut previous = usize::MAX;
        let space_id = dictionary.len() + 1;
        for step in 0..steps {
            let row = &probabilities[step * classes..(step + 1) * classes];
            let mut best_id = 0usize;
            let mut best = f32::NEG_INFINITY;
            for (id, value) in row.iter().enumerate() {
                if *value > best {
                    best = *value;
                    best_id = id;
                }
            }
            let duplicate = best_id == previous;
            previous = best_id;
            if best_id == BLANK_ID || duplicate {
                continue;
            }
            // Indices are blank, dictionary entries, then one appended space.
            let character = if best_id == space_id {
                " "
            } else if best_id > BLANK_ID && best_id <= dictionary.len() {
                dictionary[best_id - 1].as_str()
            } else {
                continue;
            };
            text.push_str(character);
            confidence_sum += f64::from(best);
            kept += 1;
        }
        let score = if kept == 0 {
            0.0
        } else {
            (confidence_sum / kept as f64) as f32
        };
        (text, round5(score))
    }
}

fn round5(value: f32) -> f32 {
    (f64::from(value) * 100_000.0).round() as f32 / 100_000.0
}

fn aspect(image: &BgrImage) -> f64 {
    image.width as f64 / image.height.max(1) as f64
}

/// Width of this line at 48 pixels high, preserving its aspect ratio.
fn line_width(image: &BgrImage) -> usize {
    ((REC_HEIGHT as f64 * aspect(image)).ceil() as usize).max(1)
}

/// Widest proportional line in the batch, padded to the reference minimum.
///
/// The previous implementation clamped this value to 1024 pixels, which
/// squashed a 1900x20 terminal line by 4.4x and dropped characters. Longitudinal
/// detail must never be traded away silently: clamp only in the unreachable
/// safety range above.
fn batch_width<'a>(lines: impl IntoIterator<Item = &'a BgrImage>) -> usize {
    lines
        .into_iter()
        .map(line_width)
        .max()
        .unwrap_or(0)
        .max(MIN_REC_WIDTH as usize)
        .min(MAX_REC_WIDTH)
}

fn normalized_line(image: &BgrImage, batch_width: usize) -> Vec<f32> {
    let resized_width = line_width(image).min(batch_width).max(1);
    let resized = resize_bilinear(image, resized_width, REC_HEIGHT);
    let mut tensor = vec![0f32; 3 * REC_HEIGHT * batch_width];
    for y in 0..REC_HEIGHT {
        for x in 0..resized_width {
            let source = (y * resized_width + x) * 3;
            let destination = y * batch_width + x;
            for channel in 0..3 {
                tensor[channel * REC_HEIGHT * batch_width + destination] =
                    f32::from(resized.pixels[source + channel]) / 127.5 - 1.0;
            }
        }
    }
    tensor
}

/// Decodes an explicit list of class IDs. Exposed for parity tests.
#[cfg(test)]
pub fn ctc_decode(dictionary: &[String], ids: &[usize]) -> String {
    let mut text = String::new();
    let mut previous = usize::MAX;
    let space_id = dictionary.len() + 1;
    for &id in ids {
        let duplicate = id == previous;
        previous = id;
        if id == BLANK_ID || duplicate {
            continue;
        }
        if id == space_id {
            text.push(' ');
        } else if id > BLANK_ID && id <= dictionary.len() {
            text.push_str(&dictionary[id - 1]);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_collapses_repeats_and_drops_blanks() {
        let dictionary = vec!["a".to_owned(), "b".to_owned()];
        // blank, a, a, blank, a, b, b, blank, space
        let ids = [0, 1, 1, 0, 1, 2, 2, 0, 3];
        assert_eq!(ctc_decode(&dictionary, &ids), "aab ");
    }

    #[test]
    fn appended_space_is_not_a_dictionary_entry() {
        let dictionary = vec!["x".to_owned()];
        assert_eq!(ctc_decode(&dictionary, &[1, 2, 1]), "x x");
    }

    #[test]
    fn a_wide_terminal_line_keeps_its_aspect_ratio() {
        // A 1900x20 line needs 48 * 95 = 4560 pixels. The old 1024 cap
        // squashed it to 22% of its proportional width.
        let line = BgrImage {
            width: 1900,
            height: 20,
            pixels: vec![0; 1900 * 20 * 3],
        };
        assert_eq!(line_width(&line), 4560);
        assert_eq!(batch_width([&line]), 4560);
    }

    #[test]
    fn a_batch_uses_the_widest_line_without_stretching_others() {
        let wide = BgrImage {
            width: 1000,
            height: 20,
            pixels: vec![0; 1000 * 20 * 3],
        };
        let narrow = BgrImage {
            width: 100,
            height: 20,
            pixels: vec![0; 100 * 20 * 3],
        };
        assert_eq!(batch_width([&wide, &narrow]), 2400);
        // Each line keeps its own proportional width; only padding grows.
        assert_eq!(line_width(&narrow), 240);
        assert_eq!(line_width(&wide), 2400);
    }
}
