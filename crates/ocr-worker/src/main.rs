//! `dc-ocr-worker`: a short-lived, pipe-driven OCR process.
//!
//! The host sends one framed image at a time and receives one JSON line per
//! request. All model inference stays in this process so a crash or a stuck
//! ONNX Runtime call cannot take the chat engine down with it.

mod classify;
mod cls;
mod det;
mod doc_ori;
mod ep;
mod formula;
mod geometry;
mod image_input;
mod layout;
mod model;
mod pdf;
mod rec;
mod seal;
mod table;
mod unwarp;

use anyhow::{Context, Result};
use deepseek_code_ocr_protocol::{
    bounded_text, ErrorCode, Line, Region, Request, Response, WorkerProgress, MAX_IMAGE_BYTES,
    MAX_LINES, MAX_SCALE, MAX_TEXT_BYTES, PROTOCOL_VERSION,
};
use std::io::{BufReader, BufWriter, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::Instant;

struct Options {
    model_dir: PathBuf,
    ort_dll: Option<PathBuf>,
    pdfium_dll: Option<PathBuf>,
    intra_threads: usize,
    backend: ep::BackendPreference,
    rec_batch: usize,
    max_det_pixels: u64,
}

fn parse_args() -> Result<Option<Options>> {
    let mut model_dir = None;
    let mut ort_dll = None;
    let mut pdfium_dll = None;
    let mut intra_threads = 2usize;
    let mut backend = ep::BackendPreference::Auto;
    let mut rec_batch = 2usize;
    let mut max_det_pixels = deepseek_code_ocr_protocol::MAX_DET_PIXELS;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model-dir" => model_dir = args.next().map(PathBuf::from),
            "--ort-dll" => ort_dll = args.next().map(PathBuf::from),
            "--pdfium-dll" => pdfium_dll = args.next().map(PathBuf::from),
            "--threads" => {
                let value = args.next().context("--threads needs a value")?;
                intra_threads = value.parse().context("--threads must be a number")?;
            }
            "--backend" => {
                let value = args.next().context("--backend needs a value")?;
                backend = ep::BackendPreference::parse(&value)?;
            }
            "--rec-batch" => {
                let value = args.next().context("--rec-batch needs a value")?;
                rec_batch = value.parse().context("--rec-batch must be a number")?;
            }
            "--max-det-pixels" => {
                let value = args.next().context("--max-det-pixels needs a value")?;
                max_det_pixels = value.parse().context("--max-det-pixels must be a number")?;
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
                    "usage: dc-ocr-worker --model-dir <dir> [--ort-dll <path>] [--pdfium-dll <path>] \
[--threads <n>] [--backend auto|cpu|cuda|directml|openvino|npu] [--rec-batch <n>] \
[--max-det-pixels <n>]"
                );
                return Ok(None);
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    let model_dir = model_dir.context("--model-dir is required")?;
    let (intra_threads, rec_batch, max_det_pixels) =
        clamp_limits(intra_threads, rec_batch, max_det_pixels);
    Ok(Some(Options {
        model_dir,
        ort_dll,
        pdfium_dll,
        intra_threads,
        backend,
        rec_batch,
        max_det_pixels,
    }))
}

/// Keeps host-supplied limits inside the range the pipeline can honor, so an
/// out-of-range value from an old or misconfigured host cannot allocate an
/// unbounded tensor.
fn clamp_limits(threads: usize, rec_batch: usize, max_det_pixels: u64) -> (usize, usize, u64) {
    (
        threads.clamp(1, 8),
        rec_batch.clamp(1, 6),
        max_det_pixels.clamp(1_048_576, deepseek_code_ocr_protocol::MAX_DET_PIXELS),
    )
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

fn write_progress(writer: &mut impl Write, progress: &WorkerProgress) -> Result<()> {
    let line = serde_json::to_vec(progress)?;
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
    // Provider libraries live beside ONNX Runtime; otherwise look beside the
    // worker, which is where a packaged install puts both.
    let runtime_dir = options
        .ort_dll
        .as_deref()
        .and_then(std::path::Path::parent)
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(PathBuf::from))
        });
    let mut pipeline = model::Pipeline::load(
        &options.model_dir,
        options.intra_threads,
        options.backend,
        options.rec_batch,
        options.max_det_pixels,
        runtime_dir.as_deref(),
    )
    .context("failed to load OCR models")?;

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    // pdfium is loaded lazily on the first PDF page and stays initialized for
    // the life of this process; image requests never touch it.
    let mut pdf_runtime = PdfRuntime::default();

    while let Some((request, payload)) = read_request(&mut reader)? {
        let backend = Some(pipeline.backend().to_owned());
        let response = {
            let mut progress = |stage: &str, current: usize, total: usize| {
                let frame = WorkerProgress::new(request.id, stage, current, total)
                    .with_backend(backend.clone());
                // A failed progress write means the host is gone; the final
                // response write reports the same failure.
                let _ = write_progress(&mut writer, &frame);
            };
            match catch_unwind(AssertUnwindSafe(|| {
                handle(
                    &mut pipeline,
                    &mut pdf_runtime,
                    &options,
                    runtime_dir.as_deref(),
                    &request,
                    &payload,
                    &mut progress,
                )
            })) {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => Response::failure_with_capability(
                    request.id,
                    error.code,
                    format!("{:#}", error.source),
                    error.capability,
                ),
                Err(_) => Response::failure(
                    request.id,
                    ErrorCode::Internal,
                    "OCR worker panicked while processing the image",
                ),
            }
        };
        write_response(&mut writer, &response)?;
    }
    Ok(())
}

/// Lazily initialized pdfium. A failure is cached so a missing library does
/// not retry loading for every page of a large document.
struct PdfRuntime<P = pdf::Pdfium> {
    loaded: Option<P>,
    error: Option<pdf::PdfError>,
}

impl<P> Default for PdfRuntime<P> {
    fn default() -> Self {
        Self {
            loaded: None,
            error: None,
        }
    }
}

impl<P> PdfRuntime<P> {
    fn get_or_load_with<F>(&mut self, load: F) -> std::result::Result<&P, WorkerError>
    where
        F: FnOnce() -> std::result::Result<P, pdf::PdfError>,
    {
        if self.loaded.is_none() {
            if let Some(error) = &self.error {
                return Err(WorkerError::with_capability(
                    error.code,
                    deepseek_code_ocr_protocol::CAPABILITY_PDFIUM,
                    anyhow::anyhow!(error.message.clone()),
                ));
            }
            match load() {
                Ok(loaded) => self.loaded = Some(loaded),
                Err(error) => {
                    let result = WorkerError::with_capability(
                        error.code,
                        deepseek_code_ocr_protocol::CAPABILITY_PDFIUM,
                        anyhow::anyhow!(error.message.clone()),
                    );
                    self.error = Some(error);
                    return Err(result);
                }
            }
        }
        Ok(self.loaded.as_ref().expect("pdfium was just loaded"))
    }
}

impl PdfRuntime<pdf::Pdfium> {
    fn render(
        &mut self,
        options: &Options,
        runtime_dir: Option<&std::path::Path>,
        path: &std::path::Path,
        page: u32,
        dpi: u16,
    ) -> std::result::Result<image_input::BgrImage, WorkerError> {
        let pdfium =
            self.get_or_load_with(|| pdf::Pdfium::load(options.pdfium_dll.as_deref(), runtime_dir))?;
        pdfium
            .render_page(path, page, dpi, options.max_det_pixels)
            .map_err(|error| WorkerError::new(error.code, anyhow::anyhow!(error.message)))
    }
}

#[derive(Debug)]
struct WorkerError {
    code: ErrorCode,
    capability: Option<String>,
    source: anyhow::Error,
}

impl WorkerError {
    fn new(code: ErrorCode, source: impl Into<anyhow::Error>) -> Self {
        Self {
            code,
            capability: None,
            source: source.into(),
        }
    }

    fn with_capability(
        code: ErrorCode,
        capability: impl Into<String>,
        source: impl Into<anyhow::Error>,
    ) -> Self {
        Self {
            code,
            capability: Some(capability.into()),
            source: source.into(),
        }
    }
}

/// Validates and dispatches an `ocr_pdf_page` request before touching the
/// target path, emitting progress, or invoking the PDF renderer.
fn dispatch_pdf_render<F>(
    request: &Request,
    payload: &[u8],
    progress: &mut dyn FnMut(&str, usize, usize),
    render: F,
) -> std::result::Result<image_input::BgrImage, WorkerError>
where
    F: FnOnce(&std::path::Path, u32, u16) -> std::result::Result<image_input::BgrImage, WorkerError>,
{
    if !payload.is_empty() {
        return Err(WorkerError::new(
            ErrorCode::UnsupportedInput,
            anyhow::anyhow!("ocr_pdf_page takes an empty payload"),
        ));
    }
    let (path, page) = pdf_target(request)?;
    // Rendering is the first observable stage of a PDF page.
    progress("rendering", 0, 0);
    render(&path, page, request.dpi.unwrap_or(150))
}

fn handle(
    pipeline: &mut model::Pipeline,
    pdf_runtime: &mut PdfRuntime,
    options: &Options,
    runtime_dir: Option<&std::path::Path>,
    request: &Request,
    payload: &[u8],
    progress: &mut dyn FnMut(&str, usize, usize),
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
    let min_confidence = checked_min_confidence(request.min_confidence)?;
    let rotate = checked_rotation(request.rotate)?;
    let recognize_options = model::RecognizeOptions {
        min_confidence,
        scale: 1.0,
        rotate,
        use_doc_ori: request.use_doc_ori == Some(true),
        use_cls: request.use_cls == Some(true),
        use_unwarp: request.use_unwarp == Some(true),
        use_layout: request.use_layout == Some(true),
        use_seal: request.use_seal,
        use_table: request.use_table,
        use_formula: request.use_formula,
        save_image_path: request.save_image_path.clone(),
    };
    let (source_width, source_height, effective_region, applied_scale, extra_stages, result) =
        match request.op.as_str() {
            "ocr" => {
                let (image, region, scale, source_width, source_height) =
                    image_request(payload, request)?;
                let result = recognize(pipeline, image, scale, &recognize_options, progress)?;
                (
                    source_width,
                    source_height,
                    region,
                    scale,
                    Vec::new(),
                    result,
                )
            }
            "ocr_pdf_page" => {
                let image = dispatch_pdf_render(request, payload, progress, |path, page, dpi| {
                    pdf_runtime.render(options, runtime_dir, path, page, dpi)
                })?;
                let (width, height) = (image.width, image.height);
                let result = recognize(pipeline, image, None, &recognize_options, progress)?;
                (
                    width as u32,
                    height as u32,
                    None,
                    None,
                    vec!["rendering".to_owned()],
                    result,
                )
            }
            other => {
                return Err(WorkerError::new(
                    ErrorCode::UnsupportedInput,
                    anyhow::anyhow!("unsupported OCR operation: {other}"),
                ))
            }
        };

    let mut lines: Vec<Line> = result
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
    let mut layout_regions = result.layout_regions;
    let mut seal_lines = result.seal_lines;
    let mut tables = result.tables;
    let mut formulas = result.formulas;
    if let Some(region) = effective_region {
        offset_quads(&mut lines, region);
        let dx = region.x as f32;
        let dy = region.y as f32;
        for lr in &mut layout_regions {
            for pt in &mut lr.polygon {
                pt[0] += dx;
                pt[1] += dy;
            }
        }
        for sl in &mut seal_lines {
            for pt in &mut sl.polygon {
                pt[0] += dx;
                pt[1] += dy;
            }
        }
        for tb in &mut tables {
            for pt in &mut tb.polygon {
                pt[0] += dx;
                pt[1] += dy;
            }
        }
        for fm in &mut formulas {
            for pt in &mut fm.polygon {
                pt[0] += dx;
                pt[1] += dy;
            }
        }
    }
    let (lines, text, truncated) = finalize_lines(lines);
    let mut pipeline_stages = extra_stages;
    pipeline_stages.extend(result.pipeline_stages);
    Ok(Response {
        id: request.id,
        ok: true,
        error: None,
        width: Some(source_width),
        height: Some(source_height),
        text: Some(text),
        truncated,
        lines,
        dropped_low_confidence: result.dropped_low_confidence,
        region: effective_region,
        // Report the scale that was actually applied, which may be lower than
        // requested when the detection budget limited it.
        scale: applied_scale.map(|_| result.scale as f32),
        elapsed_ms: Some(started.elapsed().as_millis() as u64),
        backend: Some(pipeline.backend().to_owned()),
        applied_rotation: result.applied_rotation,
        pipeline_stages,
        layout_regions,
        seal_lines,
        tables,
        formulas,
        saved_image_path: result.saved_image_path,
    })
}

/// Decodes and crops one `ocr` payload. Returns the image, the effective crop,
/// the requested scale, and the source dimensions (the crop does not change
/// the response's width/height contract).
fn image_request(
    payload: &[u8],
    request: &Request,
) -> std::result::Result<(image_input::BgrImage, Option<Region>, Option<f32>, u32, u32), WorkerError>
{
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
    // The response reports the source image size; `region` names the crop, and
    // line quads are mapped back to these source pixels.
    let (source_width, source_height) = (image.width, image.height);
    let effective_region = match request.region {
        None => None,
        Some(region) => {
            let region =
                clamped_region(source_width, source_height, region).map_err(|message| {
                    WorkerError::new(ErrorCode::UnsupportedInput, anyhow::anyhow!(message))
                })?;
            image = image.crop(
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
            );
            Some(region)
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
    Ok((
        image,
        effective_region,
        applied_scale,
        source_width as u32,
        source_height as u32,
    ))
}

/// Validates the path and page of an `ocr_pdf_page` request before pdfium is
/// touched, so a malformed page never counts against the lazy loader.
fn pdf_target(request: &Request) -> std::result::Result<(std::path::PathBuf, u32), WorkerError> {
    let path = request
        .pdf_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            WorkerError::new(
                ErrorCode::UnsupportedInput,
                anyhow::anyhow!("pdf_path is required for ocr_pdf_page"),
            )
        })?;
    let page = request.page.ok_or_else(|| {
        WorkerError::new(
            ErrorCode::UnsupportedInput,
            anyhow::anyhow!("page is required for ocr_pdf_page"),
        )
    })?;
    let path = std::path::PathBuf::from(path);
    if !path.is_file() {
        return Err(WorkerError::new(
            ErrorCode::UnsupportedInput,
            anyhow::anyhow!("PDF file not found: {}", path.display()),
        ));
    }
    Ok((path, page))
}

fn recognize(
    pipeline: &mut model::Pipeline,
    image: image_input::BgrImage,
    scale: Option<f32>,
    options: &model::RecognizeOptions,
    progress: &mut dyn FnMut(&str, usize, usize),
) -> std::result::Result<model::OcrOutput, WorkerError> {
    pipeline
        .recognize(
            image,
            model::RecognizeOptions {
                min_confidence: options.min_confidence,
                scale: scale.unwrap_or(1.0),
                rotate: options.rotate,
                use_doc_ori: options.use_doc_ori,
                use_cls: options.use_cls,
                use_unwarp: options.use_unwarp,
                use_layout: options.use_layout,
                use_seal: options.use_seal,
                use_table: options.use_table,
                use_formula: options.use_formula,
                save_image_path: options.save_image_path.clone(),
            },
            progress,
        )
        .map_err(|error| match error {
            model::PipelineError::NoText => {
                WorkerError::new(ErrorCode::NoText, anyhow::anyhow!("no text detected"))
            }
            model::PipelineError::Limit(message) => {
                WorkerError::new(ErrorCode::LimitExceeded, anyhow::anyhow!(message))
            }
            model::PipelineError::Other(error) => WorkerError::new(ErrorCode::Internal, error),
        })
}

/// Accepts only the four right-angle rotations; anything else is a caller bug
/// that must not silently produce a skewed reading.
fn checked_rotation(value: Option<u16>) -> std::result::Result<Option<u16>, WorkerError> {
    match value {
        Some(degrees) if !matches!(degrees, 0 | 90 | 180 | 270) => Err(WorkerError::new(
            ErrorCode::UnsupportedInput,
            anyhow::anyhow!("rotate must be 0, 90, 180 or 270 degrees"),
        )),
        value => Ok(value),
    }
}

/// Rejects a request threshold outside the protocol's 0..=1 range (NaN and
/// infinities included) before any inference work starts.
fn checked_min_confidence(value: Option<f32>) -> std::result::Result<Option<f32>, WorkerError> {
    match value {
        Some(value) if !(0.0..=1.0).contains(&value) => Err(WorkerError::new(
            ErrorCode::UnsupportedInput,
            anyhow::anyhow!("min_confidence must be between 0 and 1"),
        )),
        value => Ok(value),
    }
}

/// Validates a requested crop against the source image. A start outside the
/// image is an error, never a one-pixel edge strip; a crop crossing the right
/// or bottom edge is clamped there.
fn clamped_region(width: usize, height: usize, region: Region) -> Result<Region, &'static str> {
    let x = region.x as usize;
    let y = region.y as usize;
    if x >= width || y >= height {
        return Err("the requested region starts outside the image");
    }
    if region.width == 0 || region.height == 0 {
        return Err("the requested region has no pixels");
    }
    Ok(Region {
        x: region.x,
        y: region.y,
        width: (region.width as usize).min(width - x) as u32,
        height: (region.height as usize).min(height - y) as u32,
    })
}

/// Moves crop-relative line quads into source-image pixels, matching the
/// protocol's `Line.quad` contract.
fn offset_quads(lines: &mut [Line], region: Region) {
    for line in lines {
        for point in &mut line.quad {
            point[0] += region.x as f32;
            point[1] += region.y as f32;
        }
    }
}

/// Applies the line and text budgets in that order, so `text` never contains
/// lines that were dropped from `lines`, and `lines` never contains lines that
/// are missing from `text`.
fn finalize_lines(mut lines: Vec<Line>) -> (Vec<Line>, String, bool) {
    let exceeded_line_limit = lines.len() > MAX_LINES;
    lines.truncate(MAX_LINES);
    let (text, kept, text_truncated) = bounded_text(&lines, MAX_TEXT_BYTES);
    lines.truncate(kept);
    (lines, text, text_truncated || exceeded_line_limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Line {
        Line {
            text: text.into(),
            confidence: 0.9,
            quad: [[0.0, 0.0]; 4],
            det_score: None,
        }
    }

    #[test]
    fn worker_limits_are_clamped_to_the_pipeline_range() {
        assert_eq!(clamp_limits(0, 0, 0), (1, 1, 1_048_576));
        assert_eq!(
            clamp_limits(99, 99, u64::MAX),
            (8, 6, deepseek_code_ocr_protocol::MAX_DET_PIXELS)
        );
        // In-range values pass through unchanged, including the low tier's cap.
        assert_eq!(clamp_limits(2, 1, 2_621_440), (2, 1, 2_621_440));
        assert_eq!(clamp_limits(4, 4, 4_194_304), (4, 4, 4_194_304));
    }

    #[test]
    fn rotation_accepts_only_right_angles() {
        for degrees in [0u16, 90, 180, 270] {
            assert_eq!(checked_rotation(Some(degrees)).unwrap(), Some(degrees));
        }
        assert_eq!(checked_rotation(None).unwrap(), None);
        for degrees in [45u16, 89, 360, 450] {
            let error = checked_rotation(Some(degrees)).unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsupportedInput, "{degrees}");
        }
    }

    #[test]
    fn min_confidence_must_be_a_probability() {
        assert_eq!(checked_min_confidence(None).unwrap(), None);
        for value in [0.0, 0.5, 1.0] {
            assert_eq!(checked_min_confidence(Some(value)).unwrap(), Some(value));
        }
        for value in [-0.1, 1.1, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let error = checked_min_confidence(Some(value)).unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsupportedInput, "{value}");
        }
    }

    #[test]
    fn pdf_requests_need_a_path_page_and_an_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.pdf");
        let request = |path: Option<&std::path::Path>, page: Option<u32>| Request {
            id: 1,
            version: PROTOCOL_VERSION,
            op: "ocr_pdf_page".into(),
            image_sha256: None,
            min_confidence: None,
            region: None,
            scale: None,
            use_doc_ori: None,
            use_cls: None,
            use_unwarp: None,
            use_layout: None,
            use_seal: None,
            use_table: None,
            use_formula: None,
            rotate: None,
            pdf_path: path.map(|path| path.to_string_lossy().into_owned()),
            page,
            dpi: None,
            save_image_path: None,
        };

        let error = pdf_target(&request(None, Some(1))).unwrap_err();
        assert_eq!(error.code, ErrorCode::UnsupportedInput);
        assert!(format!("{:#}", error.source).contains("pdf_path"));

        let error = pdf_target(&request(Some(&missing), Some(1))).unwrap_err();
        assert_eq!(error.code, ErrorCode::UnsupportedInput);
        assert!(format!("{:#}", error.source).contains("not found"));

        // A missing page is rejected before the file is even opened.
        let error = pdf_target(&request(Some(&missing), None)).unwrap_err();
        assert_eq!(error.code, ErrorCode::UnsupportedInput);
        assert!(format!("{:#}", error.source).contains("page is required"));

        let existing = directory.path().join("报告.pdf");
        std::fs::write(&existing, b"%PDF-1.7\n").unwrap();
        let (path, page) = pdf_target(&request(Some(&existing), Some(27))).unwrap();
        assert_eq!(path, existing);
        assert_eq!(page, 27);
    }

    #[test]
    fn text_and_lines_agree_under_the_byte_budget() {
        // 200 lines of 300 bytes exceed the 32 KiB text budget while staying
        // under the line limit; both outputs must keep the same prefix.
        let lines: Vec<Line> = (0..MAX_LINES).map(|_| line(&"x".repeat(300))).collect();
        let (lines, text, truncated) = finalize_lines(lines);
        assert!(truncated);
        assert!(!lines.is_empty() && lines.len() < MAX_LINES);
        assert!(text.len() <= MAX_TEXT_BYTES);
        assert_eq!(text.matches('\n').count() + 1, lines.len());
    }

    #[test]
    fn regions_starting_outside_the_image_are_rejected() {
        for region in [
            Region {
                x: 100,
                y: 0,
                width: 10,
                height: 10,
            },
            Region {
                x: 0,
                y: 50,
                width: 10,
                height: 10,
            },
            Region {
                x: 0,
                y: 0,
                width: 0,
                height: 10,
            },
            Region {
                x: 0,
                y: 0,
                width: 10,
                height: 0,
            },
        ] {
            assert!(clamped_region(100, 50, region).is_err(), "{region:?}");
        }
        // The last pixel is still a valid one-pixel crop.
        assert_eq!(
            clamped_region(
                100,
                50,
                Region {
                    x: 99,
                    y: 49,
                    width: 10,
                    height: 10
                }
            )
            .unwrap(),
            Region {
                x: 99,
                y: 49,
                width: 1,
                height: 1
            }
        );
    }

    #[test]
    fn regions_crossing_the_edge_are_clamped() {
        assert_eq!(
            clamped_region(
                100,
                50,
                Region {
                    x: 40,
                    y: 20,
                    width: 100,
                    height: 100
                }
            )
            .unwrap(),
            Region {
                x: 40,
                y: 20,
                width: 60,
                height: 30
            }
        );
    }

    #[test]
    fn quads_are_offset_into_source_pixels() {
        let mut lines = vec![line("a")];
        lines[0].quad = [[1.0, 2.0], [3.0, 4.0], [5.0, 6.0], [7.0, 8.0]];
        offset_quads(
            &mut lines,
            Region {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            },
        );
        assert_eq!(
            lines[0].quad,
            [[11.0, 22.0], [13.0, 24.0], [15.0, 26.0], [17.0, 28.0]]
        );
    }

    #[test]
    fn text_is_built_from_the_bounded_line_list() {
        let lines: Vec<Line> = (0..MAX_LINES + 5)
            .map(|index| line(&format!("line-{index}")))
            .collect();
        let (lines, text, truncated) = finalize_lines(lines);
        assert_eq!(lines.len(), MAX_LINES);
        assert_eq!(text.lines().count(), MAX_LINES);
        assert!(truncated);
        assert!(!text.contains("line-200"), "{text}");
    }

    #[test]
    fn pdf_runtime_caches_initial_load_failure_with_pdfium_capability() {
        let mut runtime: PdfRuntime<()> = PdfRuntime::default();
        let mut calls = 0usize;
        let first = runtime
            .get_or_load_with(|| {
                calls += 1;
                Err(pdf::PdfError::unavailable("missing pdfium.dll"))
            })
            .unwrap_err();
        let second = runtime
            .get_or_load_with(|| {
                calls += 1;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(first.code, ErrorCode::Unavailable);
        assert_eq!(
            first.capability.as_deref(),
            Some(deepseek_code_ocr_protocol::CAPABILITY_PDFIUM)
        );
        assert_eq!(second.code, ErrorCode::Unavailable);
        assert_eq!(
            second.capability.as_deref(),
            Some(deepseek_code_ocr_protocol::CAPABILITY_PDFIUM)
        );
    }

    #[test]
    fn pdf_dispatch_rejects_non_empty_payload_before_progress_or_render() {
        let request = Request {
            version: PROTOCOL_VERSION,
            id: 42,
            op: "ocr_pdf_page".into(),
            image_sha256: None,
            min_confidence: None,
            region: None,
            scale: None,
            use_doc_ori: None,
            use_cls: None,
            use_unwarp: None,
            use_layout: None,
            use_seal: None,
            use_table: None,
            use_formula: None,
            rotate: None,
            pdf_path: Some("missing.pdf".into()),
            page: Some(1),
            dpi: Some(150),
            save_image_path: None,
        };
        let mut progress_calls = 0usize;
        let mut render_calls = 0usize;
        let error = dispatch_pdf_render(
            &request,
            b"abc",
            &mut |_, _, _| progress_calls += 1,
            |_, _, _| {
                render_calls += 1;
                unreachable!("render must not run for non-empty payload")
            },
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::UnsupportedInput);
        assert_eq!(error.capability, None);
        assert_eq!(progress_calls, 0);
        assert_eq!(render_calls, 0);
    }
}
