//! `dc-ocr-worker`: a short-lived, pipe-driven OCR process.
//!
//! The host sends one framed image at a time and receives one JSON line per
//! request. All model inference stays in this process so a crash or a stuck
//! ONNX Runtime call cannot take the chat engine down with it.

mod det;
mod geometry;
mod image_input;
mod model;
mod rec;

use anyhow::{Context, Result};
use deepseek_code_ocr_protocol::{
    bounded_text, ErrorCode, Line, Region, Request, Response, MAX_IMAGE_BYTES, MAX_LINES,
    MAX_SCALE, MAX_TEXT_BYTES, PROTOCOL_VERSION,
};
use std::io::{BufReader, BufWriter, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::Instant;

struct Options {
    model_dir: PathBuf,
    ort_dll: Option<PathBuf>,
    intra_threads: usize,
}

fn parse_args() -> Result<Option<Options>> {
    let mut model_dir = None;
    let mut ort_dll = None;
    let mut intra_threads = 2usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model-dir" => model_dir = args.next().map(PathBuf::from),
            "--ort-dll" => ort_dll = args.next().map(PathBuf::from),
            "--threads" => {
                let value = args.next().context("--threads needs a value")?;
                intra_threads = value.parse().context("--threads must be a number")?;
            }
            "--version" => {
                println!(
                    "dc-ocr-worker {} pipeline {}",
                    env!("CARGO_PKG_VERSION"),
                    PROTOCOL_VERSION
                );
                return Ok(None);
            }
            "-h" | "--help" => {
                println!(
                    "usage: dc-ocr-worker --model-dir <dir> [--ort-dll <path>] [--threads <n>]"
                );
                return Ok(None);
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    let model_dir = model_dir.context("--model-dir is required")?;
    Ok(Some(Options {
        model_dir,
        ort_dll,
        intra_threads: intra_threads.clamp(1, 8),
    }))
}

fn init_ort(options: &Options) -> Result<()> {
    if let Some(path) = &options.ort_dll {
        anyhow::ensure!(
            path.is_file(),
            "ONNX Runtime library not found: {}",
            path.display()
        );
        let first = ort::init_from(path.display().to_string())
            .commit()
            .context("failed to load ONNX Runtime")?;
        anyhow::ensure!(first, "ONNX Runtime environment was already initialized");
    } else {
        ort::init()
            .commit()
            .context("failed to load ONNX Runtime (set --ort-dll or ORT_DYLIB_PATH)")?;
    }
    Ok(())
}

/// Reads one framed request. Returns `None` on a clean end of input.
fn read_request(reader: &mut impl Read) -> Result<Option<(Request, Vec<u8>)>> {
    let mut prefix = [0u8; 8];
    match reader.read_exact(&mut prefix) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let header_len = u32::from_le_bytes(prefix[0..4].try_into()?) as usize;
    let payload_len = u32::from_le_bytes(prefix[4..8].try_into()?) as usize;
    anyhow::ensure!(
        header_len > 0 && header_len <= 64 * 1024,
        "invalid header length"
    );
    anyhow::ensure!(
        payload_len <= MAX_IMAGE_BYTES + 1,
        "image payload too large"
    );
    let mut header = vec![0u8; header_len];
    reader.read_exact(&mut header)?;
    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload)?;
    let request: Request = serde_json::from_slice(&header).context("invalid request header")?;
    Ok(Some((request, payload)))
}

fn write_response(writer: &mut impl Write, response: &Response) -> Result<()> {
    let line = serde_json::to_vec(response)?;
    writer.write_all(&line)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        // stderr is captured by the host for diagnosis; never write image bytes.
        eprintln!("dc-ocr-worker: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let Some(options) = parse_args()? else {
        return Ok(());
    };
    init_ort(&options)?;
    let mut pipeline = model::Pipeline::load(&options.model_dir, options.intra_threads)
        .context("failed to load OCR models")?;

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());

    while let Some((request, payload)) = read_request(&mut reader)? {
        let response = match catch_unwind(AssertUnwindSafe(|| {
            handle(&mut pipeline, &request, &payload)
        })) {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                Response::failure(request.id, error.code, format!("{:#}", error.source))
            }
            Err(_) => Response::failure(
                request.id,
                ErrorCode::Internal,
                "OCR worker panicked while processing the image",
            ),
        };
        write_response(&mut writer, &response)?;
    }
    Ok(())
}

struct WorkerError {
    code: ErrorCode,
    source: anyhow::Error,
}

impl WorkerError {
    fn new(code: ErrorCode, source: impl Into<anyhow::Error>) -> Self {
        Self {
            code,
            source: source.into(),
        }
    }
}

fn handle(
    pipeline: &mut model::Pipeline,
    request: &Request,
    payload: &[u8],
) -> std::result::Result<Response, WorkerError> {
    let started = Instant::now();
    if request.version != PROTOCOL_VERSION {
        return Err(WorkerError::new(
            ErrorCode::Unavailable,
            anyhow::anyhow!(
                "protocol version {} is not supported by this worker",
                request.version
            ),
        ));
    }
    if request.op != "ocr" {
        return Err(WorkerError::new(
            ErrorCode::UnsupportedInput,
            anyhow::anyhow!("unsupported OCR operation: {}", request.op),
        ));
    }
    if payload.is_empty() {
        return Err(WorkerError::new(
            ErrorCode::UnsupportedInput,
            anyhow::anyhow!("empty image payload"),
        ));
    }
    if payload.len() > MAX_IMAGE_BYTES {
        return Err(WorkerError::new(
            ErrorCode::LimitExceeded,
            anyhow::anyhow!("image is larger than {MAX_IMAGE_BYTES} bytes"),
        ));
    }
    let mut image = image_input::decode(payload)
        .map_err(|error| WorkerError::new(ErrorCode::UnsupportedInput, error))?;
    let effective_region = match request.region {
        None => None,
        Some(region) => {
            let x = (region.x as usize).min(image.width.saturating_sub(1));
            let y = (region.y as usize).min(image.height.saturating_sub(1));
            let width = (region.width as usize).min(image.width - x);
            let height = (region.height as usize).min(image.height - y);
            if width == 0 || height == 0 {
                return Err(WorkerError::new(
                    ErrorCode::UnsupportedInput,
                    anyhow::anyhow!("the requested region is outside the image"),
                ));
            }
            image = image.crop(x, y, width, height);
            Some(Region {
                x: x as u32,
                y: y as u32,
                width: width as u32,
                height: height as u32,
            })
        }
    };
    let applied_scale = match request.scale {
        None => None,
        Some(scale) => {
            if !(1.0..=MAX_SCALE).contains(&scale) {
                return Err(WorkerError::new(
                    ErrorCode::UnsupportedInput,
                    anyhow::anyhow!("scale must be between 1 and {MAX_SCALE}"),
                ));
            }
            Some(scale)
        }
    };
    let result = pipeline
        .recognize(image, request.min_confidence, applied_scale.unwrap_or(1.0))
        .map_err(|error| match error {
            model::PipelineError::NoText => {
                WorkerError::new(ErrorCode::NoText, anyhow::anyhow!("no text detected"))
            }
            model::PipelineError::Limit(message) => {
                WorkerError::new(ErrorCode::LimitExceeded, anyhow::anyhow!(message))
            }
            model::PipelineError::Other(error) => WorkerError::new(ErrorCode::Internal, error),
        })?;

    let lines: Vec<Line> = result
        .lines
        .iter()
        .map(|line| Line {
            text: line.text.clone(),
            confidence: line.confidence,
            quad: [
                [line.quad[0].x as f32, line.quad[0].y as f32],
                [line.quad[1].x as f32, line.quad[1].y as f32],
                [line.quad[2].x as f32, line.quad[2].y as f32],
                [line.quad[3].x as f32, line.quad[3].y as f32],
            ],
            det_score: Some(line.det_score),
        })
        .collect();
    let (text, truncated) = bounded_text(&lines, MAX_TEXT_BYTES);
    let line_count = lines.len();
    let lines = lines.into_iter().take(MAX_LINES).collect::<Vec<Line>>();
    Ok(Response {
        id: request.id,
        ok: true,
        error: None,
        width: Some(result.width),
        height: Some(result.height),
        text: Some(text),
        truncated: truncated || line_count > MAX_LINES,
        lines,
        dropped_low_confidence: result.dropped_low_confidence,
        region: effective_region,
        scale: applied_scale,
        elapsed_ms: Some(started.elapsed().as_millis() as u64),
    })
}
