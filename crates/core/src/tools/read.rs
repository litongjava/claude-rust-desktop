//! Read, aligned with the reference CLI: text with line numbers, images as
//! model image content, PDFs by page range and notebooks as cells.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::db::session_store::{FileReadStamp, SessionDb};
use crate::native_engine::tool_loop::EngineEvent;
use tokio::sync::mpsc;

/// Text over this size needs offset/limit or allow_large.
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Maximum files in one multi-file Read call.
const MAX_MULTI_FILES: usize = 20;

pub(crate) fn requested_paths(input: &Value) -> Vec<&str> {
    if let Some(files) = input.get("files").and_then(Value::as_array) {
        files
            .iter()
            .filter_map(|entry| entry.get("file_path").and_then(Value::as_str))
            .collect()
    } else if let Some(path) = input.get("file_path").and_then(Value::as_str) {
        vec![path]
    } else {
        Vec::new()
    }
}

/// Appended to `Read`'s description only when the active model receives images
/// visually (`ImageMode::Preserve`), so vision models inspect the already-upright
/// cached OCR page PNG directly instead of re-rendering with Python or OcrImage.
pub(crate) const VISION_PDF_VERIFY_HINT: &str = " When OCR text on a scanned PDF page looks garbled, incomplete, or obscured by a stamp, first call Read(file_path: \"<image_path>\") directly on the already-upright cached page PNG named in (OCR from <image_path>) to inspect it visually—you have direct image vision, so do not re-render, test rotations with Python, or re-run OcrImage unless you still need a higher-DPI crop after viewing it.";

pub fn definition() -> super::ToolDefinition {
    super::ToolDefinition {
        summary: Some("Read one or more workspace files and return text with 1-based line numbers".into()),
        name: "Read".into(),
        description: "Read one or more files and return text with 1-based line numbers. For one file, pass file_path (with optional offset, limit, pages, allow_large, raw). To read multiple text files in one call, pass files as an array of {file_path, offset?, limit?, allow_large?, raw?} entries (up to 20 files, do not combine with top-level file_path), e.g. {\"files\":[{\"file_path\":\"src/a.ts\"},{\"file_path\":\"src/b.ts\",\"offset\":1,\"limit\":120}]}. Text reads 2000 lines from line 1 by default; offset and limit select another range, and rendered output over 256 KiB is refused unless allow_large is true. Prefer Read over shell cat/sed/head/tail, batch related files in one Read call or in parallel in one turn, and read whole files or 200-400-line blocks at once instead of slicing 60-100-line chunks. PNG, JPEG, GIF and WebP images up to 5 MiB return as image content when read individually via file_path; PDFs return page text for the pages range, with scanned pages recognized locally by OCR (marked (OCR from <image_path>); layout analysis is enabled by default and automatically recognizes detected seals, tables, and formulas when those optional models are installed; a batch limit defers extra scanned pages, so continue with the next pages range); .ipynb files return cells with outputs. Long base64 runs in text are replaced with a short placeholder; pass raw=true to read them unchanged. A missing path or directory is an error, and an empty file returns only a warning.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "file_path": {"description": "Path to a single file; relative paths resolve against the working directory.", "type": "string"},
                "offset": {"description": "First line to return, 1-based (0 is treated as 1); defaults to 1.", "type": "integer", "minimum": 0},
                "limit": {"description": "Maximum lines to return; defaults to 2000 and must be greater than 0.", "type": "integer", "exclusiveMinimum": 0},
                "pages": {"description": "PDF page range such as \"2\" or \"3-7\", at most 20 pages, required when the PDF has more than 10 pages. Scanned pages are recognized locally with layout analysis (auto seal/table/formula when installed) and marked (OCR from <image_path>).", "type": "string"},
                "allow_large": {"description": "Allow text output over the 256 KiB limit; use only when the whole file is really needed.", "type": "boolean"},
                "raw": {"description": "Return the file text without collapsing long base64 data.", "type": "boolean"},
                "files": {
                    "type": "array",
                    "description": "Read multiple text files in one call (up to 20). Provide either files or file_path, not both.",
                    "minItems": 1,
                    "maxItems": MAX_MULTI_FILES,
                    "items": {
                        "type": "object",
                        "properties": {
                            "file_path": {"description": "Path to the file; relative paths resolve against the working directory.", "type": "string"},
                            "offset": {"description": "First line to return, 1-based (0 is treated as 1); defaults to 1.", "type": "integer", "minimum": 0},
                            "limit": {"description": "Maximum lines to return; defaults to 2000 and must be greater than 0.", "type": "integer", "exclusiveMinimum": 0},
                            "allow_large": {"description": "Allow text output over the 256 KiB limit for this entry.", "type": "boolean"},
                            "raw": {"description": "Return the file text without collapsing long base64 data.", "type": "boolean"}
                        },
                        "required": ["file_path"],
                        "additionalProperties": false
                    }
                }
            },
            "required": [],
            "additionalProperties": false
        }),
    }
}

pub fn execute(input: Value, cwd: &str) -> Result<Value> {
    execute_bound(input, cwd, None)
}

fn execute_multi(
    input: &Value,
    cwd: &str,
    session: Option<&crate::db::session_store::SessionDb>,
) -> Result<Value> {
    let entries = input["files"]
        .as_array()
        .ok_or_else(|| anyhow!("files must be an array"))?;
    anyhow::ensure!(!entries.is_empty(), "files must not be empty");
    anyhow::ensure!(
        entries.len() <= MAX_MULTI_FILES,
        "files supports at most {MAX_MULTI_FILES} entries per Read call"
    );
    let top_allow_large = input["allow_large"].as_bool() == Some(true);
    let top_raw = input["raw"].as_bool() == Some(true);
    let mut sections = Vec::with_capacity(entries.len());
    let mut results = Vec::with_capacity(entries.len());
    let mut total_bytes = 0usize;
    let mut succeeded = 0usize;

    let forward_slashes = super::uses_brush_shell();
    for entry in entries {
        let file_path = entry["file_path"]
            .as_str()
            .ok_or_else(|| anyhow!("each files entry requires file_path"))?;
        let display_path = super::format_tool_path(file_path, forward_slashes);
        let mut item = entry.clone();
        if top_allow_large && item.get("allow_large").is_none() {
            item["allow_large"] = json!(true);
        }
        if top_raw && item.get("raw").is_none() {
            item["raw"] = json!(true);
        }
        let item_allow_large = item["allow_large"].as_bool() == Some(true);
        let outcome = execute_single_sync(item, cwd, session);
        match outcome {
            Ok(val) if val.get("image").is_some() => {
                let msg = format!(
                    "Image file '{display_path}' must be read individually with file_path."
                );
                sections.push(format!("=== {display_path} (error) ===\n{msg}"));
                results.push(json!({"file_path": display_path, "ok": false, "error": msg}));
            }
            Ok(val) if val["is_error"].as_bool() == Some(true) => {
                let msg = val["content"].as_str().unwrap_or("Read error").to_owned();
                sections.push(format!("=== {display_path} (error) ===\n{msg}"));
                results.push(json!({"file_path": display_path, "ok": false, "error": msg}));
            }
            Ok(val) => {
                let content = val["content"].as_str().unwrap_or_default();
                total_bytes += content.len();
                if total_bytes > MAX_TEXT_BYTES && !top_allow_large && !item_allow_large {
                    bail!(
                        "Combined multi-file Read output ({} KB) exceeds the {} KB read limit. Read fewer files, use offset/limit, or pass allow_large=true.",
                        total_bytes / 1024,
                        MAX_TEXT_BYTES / 1024
                    );
                }
                succeeded += 1;
                sections.push(format!("=== {display_path} ===\n{content}"));
                // The text is already in the combined `content`; a copy here
                // would reach the model a second time as metadata.
                let mut row = json!({
                    "file_path": display_path,
                    "ok": true,
                });
                if let Some(lines) = val.get("lines") {
                    row["lines"] = lines.clone();
                }
                if let Some(truncated) = val.get("truncated") {
                    row["truncated"] = truncated.clone();
                }
                results.push(row);
            }
            Err(error) => {
                let msg = error.to_string();
                sections.push(format!("=== {display_path} (error) ===\n{msg}"));
                results.push(json!({"file_path": display_path, "ok": false, "error": msg}));
            }
        }
    }

    Ok(json!({
        "content": sections.join("\n\n"),
        "files": results,
        "is_error": succeeded == 0,
    }))
}

fn execute_single_sync(
    input: Value,
    cwd: &str,
    session: Option<&crate::db::session_store::SessionDb>,
) -> Result<Value> {
    match prepare_read_single(input, cwd, session)? {
        PreparedRead::Done(value) => Ok(value),
        PreparedRead::Pdf(prepared) => {
            let value = pdf(
                &prepared.display_path,
                prepared.pages.as_deref(),
                &prepared.bytes,
            )?;
            if let (Some(session), Some(stamp)) = (session, prepared.stamp.as_ref()) {
                session.commit_file_read(stamp)?;
            }
            Ok(value)
        }
    }
}

/// One authorized target, resolved once for both entry points.
enum ResolvedTarget {
    Bundled(Vec<u8>),
    File(PathBuf),
}

fn resolve_read_target(input: &Value, cwd: &str) -> Result<ResolvedTarget> {
    let file_path = input["file_path"]
        .as_str()
        .ok_or_else(|| anyhow!("file_path required"))?;
    if let Some(bytes) = crate::skills::bundled_resources::read(Path::new(file_path)) {
        return Ok(ResolvedTarget::Bundled(bytes));
    }
    let path = if super::screenshot_file::readable(Path::new(file_path))
        || is_readable_upload_pdf(Path::new(file_path))
        || is_user_selected_file(Path::new(file_path))
        || is_readable_ocr_cache_image(Path::new(file_path))
    {
        Path::new(file_path).canonicalize()?
    } else {
        PathBuf::from(super::resolve_read_path(file_path, cwd)?)
    };
    Ok(ResolvedTarget::File(path))
}

fn is_readable_ocr_cache_image(path: &Path) -> bool {
    let ext = extension_of(path);
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
        return false;
    }
    crate::ocr::service().is_some_and(|service| service.is_source_cache_path(path))
}

fn user_selected_files() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static ALLOWED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    ALLOWED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Grants process-scoped read-only `Read` access to a specific file explicitly
/// selected by the user through the native OS file dialog, without copying the
/// file or expanding writable workspace roots.
pub fn allow_user_selected_file(path: &Path) -> Result<PathBuf> {
    let canonical = path.canonicalize()?;
    anyhow::ensure!(
        canonical.is_file(),
        "{} is not a regular file",
        canonical.display()
    );
    let mut guard = user_selected_files()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(canonical.clone());
    Ok(canonical)
}

fn is_user_selected_file(path: &Path) -> bool {
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    canonical.is_file()
        && user_selected_files()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&canonical)
}

/// Allows read-only `Read` access to PDF files uploaded into `<data>/uploads/`
/// without expanding writable workspace roots. Only direct regular `.pdf`
/// children of the canonical uploads directory are permitted.
fn is_readable_upload_pdf(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    if !ext.eq_ignore_ascii_case("pdf") {
        return false;
    }
    let Ok(data_dir) = crate::runtime::resolve_default_data_dir() else {
        return false;
    };
    let uploads = crate::data_layout::DataLayout::from_root(&data_dir).uploads();
    is_direct_pdf_in_dir(&uploads, path)
}

fn is_direct_pdf_in_dir(uploads_dir: &Path, path: &Path) -> bool {
    let Ok(root) = uploads_dir.canonicalize() else {
        return false;
    };
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    canonical.is_file()
        && canonical.parent() == Some(root.as_path())
        && canonical
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

fn target_problem(path: &Path) -> Option<Value> {
    if !path.exists() {
        return Some(
            json!({"content": format!("File not found: {}", path.display()), "is_error": true}),
        );
    }
    if path.is_dir() {
        return Some(json!({
            "content": format!("{} is a directory, not a file. Use Bash `ls` or Glob to list it.", path.display()),
            "is_error": true,
        }));
    }
    None
}

fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// The blocking preparation: either a finished ordinary result or the bytes
/// and captured stamp of a PDF that still needs analysis and OCR.
enum PreparedRead {
    Done(Value),
    Pdf(PreparedPdf),
}

struct PreparedPdf {
    display_path: PathBuf,
    bytes: Vec<u8>,
    pages: Option<String>,
    use_layout: bool,
    use_seal: Option<bool>,
    use_table: Option<bool>,
    use_formula: Option<bool>,
    stamp: Option<FileReadStamp>,
}

/// Resolves, authorizes and (for ordinary files) renders a Read exactly once.
fn prepare_read(input: Value, cwd: &str, session: Option<&SessionDb>) -> Result<PreparedRead> {
    if input.get("files").is_some_and(|v| !v.is_null()) {
        anyhow::ensure!(
            input.get("file_path").is_none_or(Value::is_null),
            "Provide either file_path or files, not both"
        );
        return Ok(PreparedRead::Done(execute_multi(&input, cwd, session)?));
    }
    prepare_read_single(input, cwd, session)
}

fn prepare_read_single(input: Value, cwd: &str, session: Option<&SessionDb>) -> Result<PreparedRead> {
    let path = match resolve_read_target(&input, cwd)? {
        ResolvedTarget::Bundled(bytes) => {
            return Ok(PreparedRead::Done(text(
                std::str::from_utf8(&bytes)?,
                &input,
            )?))
        }
        ResolvedTarget::File(path) => path,
    };
    pause_resolution_for_test(&path);
    if let Some(problem) = target_problem(&path) {
        return Ok(PreparedRead::Done(problem));
    }
    let extension = extension_of(&path);
    if extension == "pdf" {
        // Validate the optional argument before the expensive read.
        let pages = optional_pages(&input)?.map(str::to_owned);
        let (bytes, stamp) = match session {
            Some(session) => {
                let (bytes, stamp) = session.capture_tracked_file(&path)?;
                (bytes, Some(stamp))
            }
            None => (std::fs::read(&path)?, None),
        };
        return Ok(PreparedRead::Pdf(PreparedPdf {
            display_path: path,
            bytes,
            pages,
            use_layout: true,
            use_seal: None,
            use_table: None,
            use_formula: None,
            stamp,
        }));
    }
    let render = |bytes: Vec<u8>| render_ordinary(&path, &extension, &input, bytes);
    let value = match session {
        Some(session) => session.render_tracked_file(&path, render)?,
        None => render(std::fs::read(&path)?)?,
    };
    Ok(PreparedRead::Done(value))
}

async fn prepare_read_async(
    input: Value,
    cwd: &str,
    session: Option<&SessionDb>,
) -> Result<PreparedRead> {
    let session = session.cloned();
    let cwd = cwd.to_owned();
    // The path scope is captured before crossing to the blocking thread.
    tokio::task::spawn_blocking(crate::tools::path_scope::carry(move || {
        prepare_read(input, &cwd, session.as_ref())
    }))
    .await
    .map_err(|error| anyhow!("Read preparation was cancelled: {error}"))?
}

/// Asynchronous Read entry point. Every engine Read uses this path so the
/// resolver, metadata checks and ordinary rendering stay off the executor.
pub(crate) async fn execute_bound_async(
    input: Value,
    cwd: &str,
    session: Option<&SessionDb>,
    events: mpsc::Sender<EngineEvent>,
) -> Result<Value> {
    let prepared = prepare_read_async(input, cwd, session).await?;
    match prepared {
        PreparedRead::Done(value) => Ok(value),
        PreparedRead::Pdf(prepared) => {
            // OCR discovery runs only after an authorized PDF target exists.
            #[cfg(test)]
            PDF_SERVICE_RESOLUTIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let service = crate::ocr::service().map(|service| service.as_ref());
            finish_pdf(prepared, session, service, events).await
        }
    }
}

/// Testable variant with an explicit OCR service.
pub(crate) async fn execute_bound_async_with(
    input: Value,
    cwd: &str,
    session: Option<&SessionDb>,
    events: mpsc::Sender<EngineEvent>,
    service: Option<&crate::ocr::OcrService>,
) -> Result<Value> {
    let prepared = prepare_read_async(input, cwd, session).await?;
    match prepared {
        PreparedRead::Done(value) => Ok(value),
        PreparedRead::Pdf(prepared) => finish_pdf(prepared, session, service, events).await,
    }
}

/// Test-only variant with a synchronized page exchange.
#[cfg(test)]
pub(crate) async fn execute_bound_async_with_exchange(
    input: Value,
    cwd: &str,
    session: Option<&SessionDb>,
    events: mpsc::Sender<EngineEvent>,
    service: Option<&crate::ocr::OcrService>,
    exchange: &mut dyn crate::ocr::pdf::PageExchange,
) -> Result<Value> {
    let prepared = prepare_read_async(input, cwd, session).await?;
    match prepared {
        PreparedRead::Done(value) => Ok(value),
        PreparedRead::Pdf(prepared) => {
            let value = crate::ocr::pdf::read_pdf(crate::ocr::pdf::PdfReadRequest {
                display_path: prepared.display_path,
                bytes: prepared.bytes,
                pages: prepared.pages.as_deref(),
                use_layout: prepared.use_layout,
                use_seal: prepared.use_seal,
                use_table: prepared.use_table,
                use_formula: prepared.use_formula,
                service,
                sender: events,
                digest: prepared.stamp.as_ref().map(FileReadStamp::sha256_hex),
                exchange: Some(exchange),
                admission: None,
            })
            .await?;
            commit_read(session, prepared.stamp).await?;
            Ok(value)
        }
    }
}

/// A successful `read_pdf` result commits the captured stamp, including a
/// `partial: true` result that still contains the requested page text. An
/// `Err` (invalid range, unreadable structure) or a cancelled future never
/// reaches the commit.
async fn finish_pdf(
    prepared: PreparedPdf,
    session: Option<&SessionDb>,
    service: Option<&crate::ocr::OcrService>,
    events: mpsc::Sender<EngineEvent>,
) -> Result<Value> {
    let value = crate::ocr::pdf::read_pdf(crate::ocr::pdf::PdfReadRequest {
        display_path: prepared.display_path,
        bytes: prepared.bytes,
        pages: prepared.pages.as_deref(),
        use_layout: prepared.use_layout,
        use_seal: prepared.use_seal,
        use_table: prepared.use_table,
        use_formula: prepared.use_formula,
        service,
        sender: events,
        digest: prepared.stamp.as_ref().map(FileReadStamp::sha256_hex),
        #[cfg(test)]
        exchange: None,
        #[cfg(test)]
        admission: None,
    })
    .await?;
    commit_read(session, prepared.stamp).await?;
    Ok(value)
}

async fn commit_read(session: Option<&SessionDb>, stamp: Option<FileReadStamp>) -> Result<()> {
    let (Some(session), Some(stamp)) = (session, stamp) else {
        return Ok(());
    };
    let session = session.clone();
    tokio::task::spawn_blocking(crate::tools::path_scope::carry(move || {
        session.commit_file_read(&stamp)
    }))
    .await
    .map_err(|error| anyhow!("Recording the read was cancelled: {error}"))??;
    Ok(())
}

pub(crate) fn execute_bound(input: Value, cwd: &str, session: Option<&SessionDb>) -> Result<Value> {
    match prepare_read(input, cwd, session)? {
        PreparedRead::Done(value) => Ok(value),
        PreparedRead::Pdf(prepared) => {
            // Sync callers never launch OCR; render the text layer only.
            let value = pdf(
                &prepared.display_path,
                prepared.pages.as_deref(),
                &prepared.bytes,
            )?;
            if let (Some(session), Some(stamp)) = (session, prepared.stamp.as_ref()) {
                session.commit_file_read(stamp)?;
            }
            Ok(value)
        }
    }
}

fn render_ordinary(path: &Path, extension: &str, input: &Value, bytes: Vec<u8>) -> Result<Value> {
    if image_media_type(extension).is_some() {
        return image(path, extension, &bytes);
    }
    let pages = optional_pages(input)?;
    anyhow::ensure!(pages.is_none(),"pages applies only to PDF files; omit pages for text files and use offset/limit for line ranges");
    let content = std::str::from_utf8(&bytes)
        .map_err(|error| anyhow!("Cannot read {} as UTF-8 text: {error}", path.display()))?;
    if extension == "ipynb" {
        if let Ok(notebook) = serde_json::from_str::<Value>(content) {
            return Ok(
                json!({"content":notebook_cells(&notebook),"cells":notebook["cells"].as_array().map_or(0,Vec::len)}),
            );
        }
    }
    text(content, input)
}

// Empty optional strings from model adapters are placeholders, not page ranges.
fn optional_pages(input: &Value) -> Result<Option<&str>> {
    match input.get("pages") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim()).filter(|value| !value.is_empty())),
        _ => bail!("pages must be a PDF page-range string or null"),
    }
}

fn text(content: &str, input: &Value) -> Result<Value> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    if content.is_empty() {
        return Ok(
            json!({"content": "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>", "lines": 0, "truncated": false}),
        );
    }
    // Line numbers are 1-based; 0 is accepted as the first line like the reference.
    let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = input["limit"].as_u64().unwrap_or(2000) as usize;
    anyhow::ensure!(limit > 0, "limit must be positive");
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    if offset > total_lines {
        return Ok(
            json!({"content": format!("<system-reminder>Warning: the file has {total_lines} lines; offset {offset} is past the end.</system-reminder>"), "lines": total_lines, "truncated": false}),
        );
    }
    let (selected, collapsed): (Vec<String>, usize) = {
        let collapse = input["raw"].as_bool() != Some(true);
        let mut collapsed = 0;
        let selected = lines
            .iter()
            .enumerate()
            .skip(offset - 1)
            .take(limit)
            .map(|(i, line)| {
                let line = if collapse {
                    let (line, count) = super::base64_collapse::collapse(line);
                    collapsed += count;
                    line
                } else {
                    (*line).to_owned()
                };
                format!("{:>6}\t{}", i + 1, line)
            })
            .collect();
        (selected, collapsed)
    };
    let mut rendered = selected.join("\n");
    if collapsed > 0 {
        rendered.push('\n');
        rendered.push_str(&super::base64_collapse::note(collapsed));
    }
    if rendered.len() > MAX_TEXT_BYTES && input["allow_large"].as_bool() != Some(true) {
        bail!("File content ({} KB) exceeds the {} KB read limit. Read it in parts with offset and limit, search it with Grep, or pass allow_large=true if you genuinely need all of it.", rendered.len() / 1024, MAX_TEXT_BYTES / 1024);
    }
    Ok(
        json!({"content": rendered, "lines": total_lines, "truncated": offset - 1 + selected.len() < total_lines}),
    )
}

fn image_media_type(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// The tool loop turns `image` into model image content when the model accepts
/// it. The declared type comes from the bytes; a mislabelled extension is
/// noted, and a non-image under an image extension is reported instead of
/// poisoning the stored history.
fn image(path: &Path, extension: &str, bytes: &[u8]) -> Result<Value> {
    anyhow::ensure!(
        bytes.len() <= MAX_IMAGE_BYTES,
        "Image is {} MB; the limit is {} MB",
        bytes.len() / 1024 / 1024,
        MAX_IMAGE_BYTES / 1024 / 1024
    );
    let Some(media_type) = crate::runtime::image_media_type_from_bytes(bytes) else {
        let display_path = super::format_path(path, super::uses_brush_shell());
        return Ok(json!({
            "content": format!(
                "{display_path} is named .{extension} but its bytes are not a supported PNG, JPEG, GIF, or WebP image; inspect it with Bash `file`."
            ),
            "is_error": true,
        }));
    };
    let note = if image_media_type(extension) == Some(media_type) {
        String::new()
    } else {
        format!("; the .{extension} extension does not match its bytes")
    };
    let display_path = super::format_path(path, super::uses_brush_shell());
    use base64::Engine;
    Ok(json!({
        "content": format!("Image file {display_path} ({media_type}, {} bytes{note})", bytes.len()),
        "image": {"media_type": media_type, "data": base64::engine::general_purpose::STANDARD.encode(&bytes)}
    }))
}

/// Synchronous text-only PDF reading. It shares the numbered extraction and
/// range rules with the mixed reader, never launches OCR, and names a page
/// whose text layer failed instead of returning a shorter document.
fn pdf(path: &Path, pages: Option<&str>, bytes: &[u8]) -> Result<Value> {
    let display_path = super::format_path(path, super::uses_brush_shell());
    let structure = crate::ocr::pdf::load_structure(bytes).ok_or_else(|| {
        anyhow!("Cannot read {display_path}: the PDF structure cannot be parsed")
    })?;
    let total = structure.document.get_pages().len();
    if total == 0 {
        bail!("The PDF has no pages");
    }
    let (first, last) = crate::ocr::pdf::selected_pages(pages, total)?;
    let content = (first..=last)
        .map(|page| {
            let extracted = if structure.decrypted {
                crate::ocr::pdf::extract_page(&structure.document, page as u32)
            } else {
                crate::ocr::pdf::ExtractedPage {
                    text: String::new(),
                    failed: true,
                }
            };
            if extracted.failed {
                format!(
                    "--- Page {page} (text layer unreadable) ---\n[Page {page}: the PDF text layer could not be extracted]"
                )
            } else {
                format!("--- Page {page} ---\n{}", extracted.text.trim_end())
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(json!({"content": content, "pages": total}))
}

fn source(value: &Value) -> String {
    match value {
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

fn notebook_cells(notebook: &Value) -> String {
    let mut out = Vec::new();
    for (index, cell) in notebook["cells"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let id = cell["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("cell-{index}"));
        let mut text = format!(
            "<cell id=\"{id}\" type=\"{}\">\n{}\n</cell>",
            cell["cell_type"].as_str().unwrap_or("code"),
            source(&cell["source"])
        );
        for output in cell["outputs"].as_array().into_iter().flatten() {
            let body = if output["text"].is_null() {
                source(&output["data"]["text/plain"])
            } else {
                source(&output["text"])
            };
            let body = if body.is_empty() && !output["data"].is_null() {
                "[non-text output]".to_owned()
            } else {
                body
            };
            if !body.is_empty() {
                text.push_str(&format!("\n<output>\n{}\n</output>", body.trim_end()));
            }
        }
        out.push(text);
    }
    out.join("\n\n")
}

#[cfg(test)]
static PDF_SERVICE_RESOLUTIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Test seam: pauses the blocking resolver so a test can prove the runtime is
/// free while metadata and receipt verification run.
#[cfg(test)]
mod test_hooks {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    pub(crate) struct ResolverGate {
        pub(crate) entered: tokio::sync::oneshot::Sender<()>,
        pub(crate) release: std::sync::mpsc::Receiver<()>,
    }

    static GATE: Mutex<Option<(PathBuf, ResolverGate)>> = Mutex::new(None);

    pub(crate) fn install(path: PathBuf, gate: ResolverGate) {
        *GATE.lock().unwrap() = Some((path, gate));
    }

    pub(crate) fn pause(path: &Path) {
        let gate = {
            let mut guard = GATE.lock().unwrap();
            match guard.as_ref() {
                Some((expected, _)) if expected == path => guard.take().map(|(_, gate)| gate),
                _ => None,
            }
        };
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.recv();
        }
    }
}

#[cfg(test)]
fn pause_resolution_for_test(path: &Path) {
    test_hooks::pause(path);
}

#[cfg(not(test))]
fn pause_resolution_for_test(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::{OcrError, OcrText};
    use deepseek_code_ocr_protocol::WorkerProgress;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use tokio::sync::oneshot;

    #[test]
    fn reads_ranges_notebooks_images_and_reports_limits() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let out = execute(json!({"file_path":"a.txt","offset":2,"limit":1}), cwd).unwrap();
        assert_eq!(out["content"], "     2\ttwo");
        assert_eq!(out["truncated"], true);
        assert_eq!(
            execute(json!({"file_path":"a.txt","offset":0}), cwd).unwrap()["content"],
            "     1\tone\n     2\ttwo\n     3\tthree"
        );

        std::fs::write(dir.path().join("empty.txt"), "").unwrap();
        assert!(
            execute(json!({"file_path":"empty.txt"}), cwd).unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("empty")
        );
        assert_eq!(
            execute(json!({"file_path":"."}), cwd).unwrap()["is_error"],
            true
        );

        let big = "x".repeat(1000) + "\n";
        std::fs::write(dir.path().join("big.txt"), big.repeat(400)).unwrap();
        assert!(execute(json!({"file_path":"big.txt"}), cwd)
            .unwrap_err()
            .to_string()
            .contains("allow_large"));
        assert_eq!(
            execute(json!({"file_path":"big.txt","allow_large":true}), cwd).unwrap()["lines"],
            400
        );

        std::fs::write(dir.path().join("n.ipynb"), r#"{"cells":[{"id":"c1","cell_type":"code","source":["print(1)\n"],"outputs":[{"output_type":"stream","text":["1\n"]}]}]}"#).unwrap();
        let notebook = execute(json!({"file_path":"n.ipynb"}), cwd).unwrap();
        assert!(notebook["content"].as_str().unwrap().contains(
            "<cell id=\"c1\" type=\"code\">\nprint(1)\n\n</cell>\n<output>\n1\n</output>"
        ));

        std::fs::write(dir.path().join("p.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        let image = execute(json!({"file_path":"p.png"}), cwd).unwrap();
        assert_eq!(image["image"]["media_type"], "image/png");
        assert_eq!(image["image"]["data"], "iVBORw0KGgo=");

        // The bytes, not the extension, decide the declared type.
        std::fs::write(dir.path().join("webp.png"), b"RIFF\x00\x00\x00\x00WEBP").unwrap();
        let image = execute(json!({"file_path":"webp.png"}), cwd).unwrap();
        assert_eq!(image["image"]["media_type"], "image/webp");
        assert!(image["content"]
            .as_str()
            .unwrap()
            .contains("does not match"));

        std::fs::write(dir.path().join("fake.png"), b"plain text").unwrap();
        let error = execute(json!({"file_path":"fake.png"}), cwd).unwrap();
        assert_eq!(error["is_error"], true);
        assert!(error["content"]
            .as_str()
            .unwrap()
            .contains("not a supported"));

        assert!(execute(json!({"file_path":"a.txt","pages":"1"}), cwd).is_err());
    }

    #[test]
    fn collapses_long_base64_and_keeps_line_numbering() {
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let json = format!("{{\"body\":\"{}\"}}", "x".repeat(5000));
        let blob = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
        let source = format!("before\n{blob}\nafter\n");
        std::fs::write(dir.path().join("page.html"), &source).unwrap();
        let placeholder = format!(
            "[base64 data omitted: about {} bytes decoded, looks like JSON]",
            json.len()
        );

        let out = execute(json!({"file_path":"page.html"}), cwd).unwrap();
        let content = out["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), 4);
        assert!(content.starts_with(&format!(
            "     1\tbefore\n     2\t{placeholder}\n     3\tafter"
        )));
        assert!(content
            .ends_with("(1 long base64 blocks were collapsed; read with raw: true to see them.)"));
        assert!(!content.contains(&blob[..64]));
        assert_eq!(out["lines"], 3);

        let raw = execute(json!({"file_path":"page.html","raw":true}), cwd).unwrap();
        assert_eq!(
            raw["content"],
            format!("     1\tbefore\n     2\t{blob}\n     3\tafter")
        );

        let range = execute(json!({"file_path":"page.html","offset":2,"limit":1}), cwd).unwrap();
        let range_content = range["content"].as_str().unwrap();
        assert!(range_content.starts_with(&format!("     2\t{placeholder}")));
        assert!(range_content.contains("read with raw: true"));
        assert_eq!(range["truncated"], true);
        assert_eq!(
            execute(
                json!({"file_path":"page.html","offset":2,"limit":1,"raw":true}),
                cwd
            )
            .unwrap()["content"],
            format!("     2\t{blob}")
        );
    }

    #[test]
    fn empty_page_placeholders_do_not_block_text_or_notebook_reads() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("guide.md"), "# 中文指南\n正文").unwrap();
        std::fs::write(
            dir.path().join("notebook.ipynb"),
            r#"{"cells":[{"cell_type":"markdown","source":["中文"]}]}"#,
        )
        .unwrap();
        for pages in [Value::Null, json!(""), json!(" \t\r\n")] {
            for file in ["guide.md", "notebook.ipynb"] {
                let result = execute(json!({"file_path":file,"pages":pages}), cwd).unwrap();
                assert!(result["content"].as_str().unwrap().contains("中文"));
            }
            assert_eq!(optional_pages(&json!({"pages":pages})).unwrap(), None);
        }
        assert_eq!(
            optional_pages(&json!({"pages":" 2-4 "})).unwrap(),
            Some("2-4")
        );
        assert!(execute(json!({"file_path":"guide.md","pages":"1-2"}), cwd).is_err());
        assert!(optional_pages(&json!({"pages":3})).is_err());
    }

    /// Builds a small valid PDF with one content stream per page and an image
    /// XObject on pages marked `true`.
    fn build_pdf(pages: &[(&str, bool)]) -> Vec<u8> {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0],
        ));
        let mut kids = Vec::new();
        for (text, with_image) in pages {
            let mut resources = dictionary! {
                "Font" => dictionary! { "F1" => font_id },
            };
            if *with_image {
                resources.set("XObject", dictionary! { "Im0" => image_id });
            }
            let resources_id = document.add_object(resources);
            let content_id = document.add_object(Stream::new(
                dictionary! {},
                format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET").into_bytes(),
            ));
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => resources_id,
                "Contents" => content_id,
            });
            kids.push(Object::from(page_id));
        }
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages.len() as i64,
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    fn test_service(
        worker: PathBuf,
        cache_dir: PathBuf,
        batch_pages: usize,
    ) -> Arc<crate::ocr::OcrService> {
        crate::ocr::OcrService::new(crate::ocr::OcrConfig {
            worker,
            model_dir: PathBuf::new(),
            timeout: std::time::Duration::from_secs(2),
            pdf_cache_dir: Some(cache_dir),
            pdf_dpi: 150,
            pdf_batch_pages: batch_pages,
            ..crate::ocr::OcrConfig::default()
        })
    }

    /// A process that exits immediately, so a page attempt fails with
    /// `WorkerCrashed` instead of a missing package (`Unavailable`).
    fn crashing_worker() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("cmd.exe")
        } else {
            PathBuf::from("/bin/false")
        }
    }

    async fn drain_progress(
        receiver: &mut mpsc::Receiver<EngineEvent>,
    ) -> Vec<crate::native_engine::tool_loop::OcrProgressEvent> {
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if let EngineEvent::OcrProgress(progress) = event {
                events.push(progress);
            }
        }
        events
    }

    struct PausingExchange {
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
    }

    impl crate::ocr::pdf::PageExchange for PausingExchange {
        fn exchange<'a>(
            &'a mut self,
            _path: &'a Path,
            _sha256: &'a str,
            _page: u32,
            _dpi: u16,
            _progress: &'a mut dyn FnMut(WorkerProgress),
        ) -> Pin<Box<dyn Future<Output = std::result::Result<OcrText, OcrError>> + Send + 'a>>
        {
            Box::pin(async move {
                if let Some(entered) = self.entered.take() {
                    let _ = entered.send(());
                }
                if let Some(release) = self.release.take() {
                    let _ = release.await;
                }
                Ok(OcrText {
                    text: "exchanged page".into(),
                    truncated: false,
                    dropped_low_confidence: 0,
                    width: 0,
                    height: 0,
                    lines: Vec::new(),
                    region: None,
                    scale: None,
                    backend: Some("test".into()),
                    applied_rotation: None,
                    pipeline_stages: Vec::new(),
                    layout_regions: Vec::new(),
                    seal_lines: Vec::new(),
                    tables: Vec::new(),
                    formulas: Vec::new(),
                    saved_image_path: None,
                })
            })
        }
    }

    #[tokio::test]
    async fn text_only_pdfs_keep_the_original_output_and_emit_no_ocr_progress() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        std::fs::write(
            directory.path().join("text.pdf"),
            build_pdf(&[
                (
                    "First page text that is long enough to be a text layer.",
                    false,
                ),
                (
                    "Second page also has enough text to stay a text layer.",
                    false,
                ),
            ]),
        )
        .unwrap();
        let (sender, mut receiver) = mpsc::channel(8);
        let asynchronous =
            execute_bound_async_with(json!({"file_path": "text.pdf"}), cwd, None, sender, None)
                .await
                .unwrap();
        let synchronous = execute(json!({"file_path": "text.pdf"}), cwd).unwrap();
        // Pure text PDFs must stay byte-for-byte compatible with the old path.
        assert_eq!(asynchronous, synchronous);
        assert!(asynchronous["content"]
            .as_str()
            .unwrap()
            .contains("--- Page 2 ---"));
        assert!(drain_progress(&mut receiver).await.is_empty());
    }

    #[tokio::test]
    async fn cached_scanned_pages_are_served_without_a_worker_and_report_progress() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        let bytes = build_pdf(&[("", true)]);
        let sha = crate::ocr::sha256_hex(&bytes);
        let cache_dir = directory.path().join("ocr-cache");
        crate::ocr::pdf::write_cached_page_with_options(
            &cache_dir,
            &sha,
            &crate::ocr::pdf::CachedPage {
                page: 1,
                dpi: 150,
                text: "缓存文字".into(),
                lines: Vec::new(),
                backend: Some("cpu".into()),
                applied_rotation: Some(90),
                pipeline_stages: vec!["rendering".into(), "det".into(), "rec".into()],
                truncated: false,
                dropped_low_confidence: 0,
                layout_regions: Vec::new(),
                seal_lines: Vec::new(),
                tables: Vec::new(),
                formulas: Vec::new(),
                image_path: None,
            },
            true,
            None,
            None,
            None,
        )
        .unwrap();
        std::fs::write(directory.path().join("scan.pdf"), &bytes).unwrap();
        let service = test_service(directory.path().join("missing-worker.exe"), cache_dir, 5);
        let (sender, mut receiver) = mpsc::channel(16);
        let out = execute_bound_async_with(
            json!({"file_path": "scan.pdf"}),
            cwd,
            None,
            sender,
            Some(&service),
        )
        .await
        .unwrap();
        let content = out["content"].as_str().unwrap();
        assert!(content.contains("--- Page 1 (OCR) ---"), "{content}");
        assert!(content.contains("缓存文字"), "{content}");
        assert_eq!(out["ocr_pages"], 1);
        assert!(out.get("partial").is_none());
        let events = drain_progress(&mut receiver).await;
        let stages: Vec<&str> = events.iter().map(|event| event.stage.as_str()).collect();
        assert_eq!(stages, ["starting", "cached", "done"], "{stages:?}");
        assert!(events.last().unwrap().done);
        assert_eq!(events.last().unwrap().phase, "pdf_page");
        assert_eq!(events[1].backend.as_deref(), Some("cpu"));
    }

    #[tokio::test]
    async fn text_pages_survive_a_missing_ocr_package_with_a_clear_note() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        std::fs::write(
            directory.path().join("mixed.pdf"),
            build_pdf(&[
                (
                    "This page has a real text layer with more than twenty characters.",
                    false,
                ),
                ("", true),
            ]),
        )
        .unwrap();
        let (sender, mut receiver) = mpsc::channel(8);
        let out =
            execute_bound_async_with(json!({"file_path": "mixed.pdf"}), cwd, None, sender, None)
                .await
                .unwrap();
        let content = out["content"].as_str().unwrap();
        assert!(content.contains("--- Page 1 ---"), "{content}");
        assert!(content.contains("real text layer"), "{content}");
        assert!(content.contains("--- Page 2 (OCR failed) ---"), "{content}");
        assert!(
            content.contains("OCR package is not installed"),
            "{content}"
        );
        assert_eq!(out["partial"], true);
        assert_eq!(out["failed_ocr_pages"], json!([2]));
        assert!(out["ocr_unavailable"]
            .as_str()
            .unwrap()
            .contains("OCR package"));
        assert!(drain_progress(&mut receiver).await.is_empty());
    }

    #[tokio::test]
    async fn scanned_pages_beyond_the_batch_limit_are_deferred() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        std::fs::write(
            directory.path().join("scan.pdf"),
            build_pdf(&[
                (
                    "Cover page title that is long enough to be a text layer.",
                    false,
                ),
                ("", true),
                ("", true),
                ("", true),
                ("", true),
            ]),
        )
        .unwrap();
        let service = test_service(crashing_worker(), directory.path().join("ocr-cache"), 1);
        let (sender, mut receiver) = mpsc::channel(16);
        let out = execute_bound_async_with(
            json!({"file_path": "scan.pdf", "pages": "1-5"}),
            cwd,
            None,
            sender,
            Some(&service),
        )
        .await
        .unwrap();
        let content = out["content"].as_str().unwrap();
        assert!(content.contains("--- Page 1 ---"), "{content}");
        assert!(content.contains("--- Page 2 (OCR failed) ---"), "{content}");
        assert!(
            content.contains("--- Page 3 (OCR deferred) ---"),
            "{content}"
        );
        assert!(
            content.contains("deferred by batch limit (1 pages/call)"),
            "{content}"
        );
        // Only the first scanned page was attempted; the rest are deferred.
        assert_eq!(out["deferred_ocr_pages"], json!([3, 4, 5]));
        assert_eq!(out["partial"], true);
        assert_eq!(out["failed_ocr_pages"], json!([2]));
        let events = drain_progress(&mut receiver).await;
        let stages: Vec<&str> = events.iter().map(|event| event.stage.as_str()).collect();
        assert_eq!(stages.first(), Some(&"starting"), "{stages:?}");
        assert_eq!(stages.last(), Some(&"done"), "{stages:?}");
        assert!(events.last().unwrap().done);
    }

    #[tokio::test]
    async fn the_progress_total_counts_only_pages_this_call_processes() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        std::fs::write(
            directory.path().join("scan.pdf"),
            build_pdf(&[("", true), ("", true), ("", true)]),
        )
        .unwrap();
        // One page per call: the first scanned page is attempted, the rest are
        // deferred, so the bar must end at 1/1 instead of promising 3.
        let service = test_service(crashing_worker(), directory.path().join("ocr-cache"), 1);
        let (sender, mut receiver) = mpsc::channel(32);
        let out = execute_bound_async_with(
            json!({"file_path": "scan.pdf", "pages": "1-3"}),
            cwd,
            None,
            sender,
            Some(&service),
        )
        .await
        .unwrap();
        let events = drain_progress(&mut receiver).await;
        let starting = events.first().unwrap();
        assert_eq!(starting.stage, "starting");
        assert_eq!((starting.current, starting.total), (1, 1));
        assert!(
            starting.message.contains("1 scanned PDF page"),
            "{}",
            starting.message
        );
        let done = events.last().unwrap();
        assert!(done.done);
        assert_eq!((done.current, done.total), (1, 1));
        let content = out["content"].as_str().unwrap();
        assert!(
            content.contains("--- Page 2 (OCR deferred) ---"),
            "{content}"
        );
        // A one-page deferral names a single page, not a "2-2" range.
        assert!(content.contains("pages=\"2\""), "{content}");
        assert!(!content.contains("pages=\"2-2\""), "{content}");
        assert_eq!(out["deferred_ocr_pages"], json!([2, 3]));
    }

    #[tokio::test]
    async fn page_ranges_are_validated_by_both_reader_entry_points() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        std::fs::write(
            directory.path().join("short.pdf"),
            build_pdf(&[("", true), ("", true), ("", true)]),
        )
        .unwrap();
        // Twenty requested pages are allowed and clamped to the real total.
        let (sender, _receiver) = mpsc::channel(8);
        let asynchronous = execute_bound_async_with(
            json!({"file_path": "short.pdf", "pages": "1-20"}),
            cwd,
            None,
            sender,
            None,
        )
        .await
        .unwrap();
        assert_eq!(asynchronous["pages"], 3);
        let synchronous = execute(json!({"file_path": "short.pdf", "pages": "1-20"}), cwd).unwrap();
        assert_eq!(synchronous["pages"], 3);
        for pages in ["1-21", "4-2", "0", "6"] {
            let (sender, _receiver) = mpsc::channel(8);
            assert!(
                execute_bound_async_with(
                    json!({"file_path": "short.pdf", "pages": pages}),
                    cwd,
                    None,
                    sender,
                    None,
                )
                .await
                .is_err(),
                "{pages}"
            );
            assert!(
                execute(json!({"file_path": "short.pdf", "pages": pages}), cwd).is_err(),
                "{pages}"
            );
        }
    }

    #[tokio::test]
    async fn ordinary_reads_keep_text_image_and_notebook_behavior() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        std::fs::write(directory.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(directory.path().join("p.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(
            directory.path().join("n.ipynb"),
            r#"{"cells":[{"id":"c1","cell_type":"code","source":["print(1)\n"],"outputs":[]}]}"#,
        )
        .unwrap();
        for input in [
            json!({"file_path":"a.txt"}),
            json!({"file_path":"p.png"}),
            json!({"file_path":"n.ipynb"}),
        ] {
            let (sender, _receiver) = mpsc::channel(8);
            let asynchronous = execute_bound_async(input.clone(), cwd, None, sender)
                .await
                .unwrap();
            let synchronous = execute(input, cwd).unwrap();
            assert_eq!(asynchronous, synchronous);
        }
    }

    #[tokio::test]
    async fn ordinary_reads_do_not_discover_ocr() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        std::fs::write(directory.path().join("a.txt"), "hello").unwrap();
        PDF_SERVICE_RESOLUTIONS.store(0, std::sync::atomic::Ordering::SeqCst);
        let (sender, _receiver) = mpsc::channel(8);
        let out = execute_bound_async(json!({"file_path":"a.txt"}), cwd, None, sender)
            .await
            .unwrap();
        assert_eq!(out["content"], "     1\thello");
        assert_eq!(
            PDF_SERVICE_RESOLUTIONS.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn a_generated_screenshot_is_verified_once_and_a_tampered_copy_is_rejected() {
        use base64::Engine;
        let directory = tempfile::tempdir().unwrap();
        let screenshots = tempfile::tempdir().unwrap();
        crate::tools::screenshot_file::test_hooks::set_screenshots_directory(Some(
            screenshots.path().to_path_buf(),
        ));
        crate::tools::screenshot_file::test_hooks::reset_verifications();
        let (path, _) = crate::tools::screenshot_file::save(
            screenshots.path(),
            &base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xffimage"),
        )
        .unwrap();
        let canonical = Path::new(&path).canonicalize().unwrap();
        let cwd = directory.path().to_str().unwrap();
        let (sender, _receiver) = mpsc::channel(8);
        let out = execute_bound_async(json!({"file_path": path}), cwd, None, sender)
            .await
            .unwrap();
        assert_eq!(out["image"]["media_type"], "image/jpeg");
        assert_eq!(
            crate::tools::screenshot_file::test_hooks::verification_count(&canonical),
            1
        );
        // A tampered file loses the receipt exception; it is outside the
        // workspace, so normal authorization rejects it.
        std::fs::write(&canonical, b"replacement").unwrap();
        let (sender, _receiver) = mpsc::channel(8);
        let error = execute_bound_async(json!({"file_path": path}), cwd, None, sender)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("outside allowed directories"),
            "{error}"
        );
        crate::tools::screenshot_file::test_hooks::set_screenshots_directory(None);
    }

    #[test]
    fn a_blocking_resolver_leaves_the_current_thread_runtime_free() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap().to_owned();
        std::fs::write(directory.path().join("a.txt"), "hello").unwrap();
        let resolved = PathBuf::from(&cwd).join("a.txt");
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        test_hooks::install(
            resolved,
            test_hooks::ResolverGate {
                entered: entered_tx,
                release: release_rx,
            },
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let cwd_for_task = cwd.clone();
            let (sender, _receiver) = mpsc::channel(8);
            let task = tokio::spawn(async move {
                execute_bound_async(json!({"file_path":"a.txt"}), &cwd_for_task, None, sender).await
            });
            entered_rx.await.unwrap();
            // On a current-thread runtime this task can only advance while the
            // resolver runs on a blocking thread.
            let advanced = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = Arc::clone(&advanced);
            tokio::spawn(async move {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            tokio::task::yield_now().await;
            assert!(advanced.load(std::sync::atomic::Ordering::SeqCst));
            release_tx.send(()).unwrap();
            let out = task.await.unwrap().unwrap();
            assert_eq!(out["content"], "     1\thello");
        });
    }

    fn test_session(root: &Path) -> SessionDb {
        let stores = crate::db::session_store::Stores::open(root).unwrap();
        stores
            .create("10000000-1234-4234-9234-123456789abc", Default::default())
            .unwrap()
    }

    fn not_read(session: &SessionDb, path: &Path) -> bool {
        session
            .check_file_write(path)
            .unwrap_err()
            .to_string()
            .contains("not been read yet")
    }

    #[tokio::test]
    async fn failed_pdf_reads_never_record_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap().to_owned();
        let session = test_session(directory.path());
        let path = directory.path().join("scan.pdf");
        std::fs::write(&path, build_pdf(&[("", true)])).unwrap();

        // Wrong optional-argument type: rejected before the expensive read.
        let (sender, _receiver) = mpsc::channel(8);
        let error = execute_bound_async_with(
            json!({"file_path": "scan.pdf", "pages": 3}),
            &cwd,
            Some(&session),
            sender,
            None,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("pages"), "{error}");
        assert!(not_read(&session, &path));

        // An out-of-range page.
        let (sender, _receiver) = mpsc::channel(8);
        let error = execute_bound_async_with(
            json!({"file_path": "scan.pdf", "pages": "2"}),
            &cwd,
            Some(&session),
            sender,
            None,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("The PDF has 1 pages"), "{error}");
        assert!(not_read(&session, &path));

        // A structurally invalid PDF.
        std::fs::write(&path, b"not a pdf").unwrap();
        let (sender, _receiver) = mpsc::channel(8);
        let error = execute_bound_async_with(
            json!({"file_path": "scan.pdf", "pages": "1"}),
            &cwd,
            Some(&session),
            sender,
            None,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("Cannot read"), "{error}");
        assert!(not_read(&session, &path));

        // Cancellation while a page exchange is rendering.
        std::fs::write(&path, build_pdf(&[("", true)])).unwrap();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let exchange = PausingExchange {
            entered: Some(entered_tx),
            release: Some(release_rx),
        };
        let service = test_service(crashing_worker(), directory.path().join("cache"), 5);
        let (sender, _receiver) = mpsc::channel(8);
        let session_for_task = session.clone();
        let cwd_for_task = cwd.clone();
        let handle = tokio::spawn(async move {
            let mut exchange = exchange;
            execute_bound_async_with_exchange(
                json!({"file_path": "scan.pdf", "pages": "1"}),
                &cwd_for_task,
                Some(&session_for_task),
                sender,
                Some(service.as_ref()),
                &mut exchange,
            )
            .await
        });
        entered_rx.await.unwrap();
        handle.abort();
        let _ = handle.await;
        assert!(not_read(&session, &path));
        let _ = release_tx.send(());
    }

    #[tokio::test]
    async fn successful_regular_and_partial_reads_allow_an_unchanged_file() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        let session = test_session(directory.path());
        let text_path = directory.path().join("a.txt");
        std::fs::write(&text_path, "hello").unwrap();
        let (sender, _receiver) = mpsc::channel(8);
        let out = execute_bound_async_with(
            json!({"file_path": "a.txt"}),
            cwd,
            Some(&session),
            sender,
            None,
        )
        .await
        .unwrap();
        assert_eq!(out["content"], "     1\thello");
        session.check_file_write(&text_path).unwrap();

        // A partial PDF Read that still contains the requested page results is
        // a successful Read and records the captured stamp.
        let pdf_path = directory.path().join("mixed.pdf");
        std::fs::write(
            &pdf_path,
            build_pdf(&[
                (
                    "This page has a real text layer with more than twenty characters.",
                    false,
                ),
                ("", true),
            ]),
        )
        .unwrap();
        let (sender, _receiver) = mpsc::channel(8);
        let out = execute_bound_async_with(
            json!({"file_path": "mixed.pdf"}),
            cwd,
            Some(&session),
            sender,
            None,
        )
        .await
        .unwrap();
        assert_eq!(out["partial"], true);
        assert!(out["content"].as_str().unwrap().contains("--- Page 1 ---"));
        session.check_file_write(&pdf_path).unwrap();
    }

    #[tokio::test]
    async fn a_replacement_during_analysis_is_rejected_after_a_successful_read() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap().to_owned();
        let session = test_session(directory.path());
        let path = directory.path().join("scan.pdf");
        let a = build_pdf(&[("", true)]);
        let b = build_pdf(&[("Different page text", true)]);
        assert_ne!(a, b);
        std::fs::write(&path, &a).unwrap();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let exchange = PausingExchange {
            entered: Some(entered_tx),
            release: Some(release_rx),
        };
        let service = test_service(crashing_worker(), directory.path().join("cache"), 5);
        let (sender, _receiver) = mpsc::channel(8);
        let session_for_task = session.clone();
        let path_for_task = path.clone();
        let handle = tokio::spawn(async move {
            let mut exchange = exchange;
            execute_bound_async_with_exchange(
                json!({"file_path": "scan.pdf", "pages": "1"}),
                &cwd,
                Some(&session_for_task),
                sender,
                Some(service.as_ref()),
                &mut exchange,
            )
            .await
        });
        entered_rx.await.unwrap();
        // Replace the authorized file while the page is rendering.
        std::fs::write(&path_for_task, &b).unwrap();
        release_tx.send(()).unwrap();
        let out = handle.await.unwrap().unwrap();
        assert_eq!(out["ocr_pages"], 1);
        let error = session.check_file_write(&path).unwrap_err().to_string();
        assert!(error.contains("modified since read"), "{error}");
    }

    #[tokio::test]
    async fn a_later_failure_keeps_an_earlier_stamp() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().to_str().unwrap();
        let session = test_session(directory.path());
        let path = directory.path().join("scan.pdf");
        std::fs::write(&path, build_pdf(&[("", true)])).unwrap();
        let (sender, _receiver) = mpsc::channel(8);
        execute_bound_async_with(
            json!({"file_path": "scan.pdf", "pages": "1"}),
            cwd,
            Some(&session),
            sender,
            None,
        )
        .await
        .unwrap();
        session.check_file_write(&path).unwrap();
        // A later failing Read must not remove the earlier successful stamp.
        let (sender, _receiver) = mpsc::channel(8);
        assert!(execute_bound_async_with(
            json!({"file_path": "scan.pdf", "pages": "2"}),
            cwd,
            Some(&session),
            sender,
            None,
        )
        .await
        .is_err());
        session.check_file_write(&path).unwrap();
    }

    #[test]
    fn multi_file_read_returns_sections_and_partial_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\nbeta\ngamma\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "one\ntwo\n").unwrap();

        let res = execute(
            json!({
                "files": [
                    {"file_path": "a.txt", "offset": 2, "limit": 2},
                    {"file_path": "missing.txt"},
                    {"file_path": "b.txt"}
                ]
            }),
            cwd,
        )
        .unwrap();
        assert_eq!(res["is_error"], false);
        let content = res["content"].as_str().unwrap();
        assert!(content.contains("=== a.txt ==="));
        assert!(content.contains("     2\tbeta"));
        assert!(content.contains("=== missing.txt (error) ==="));
        assert!(content.contains("=== b.txt ==="));
        assert!(content.contains("     1\tone"));
        let files = res["files"].as_array().unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(files[0]["ok"], true);
        assert_eq!(files[1]["ok"], false);
        assert_eq!(files[2]["ok"], true);
        // Each file's text appears once, in the combined content.
        assert!(files.iter().all(|file| file.get("content").is_none()));
        assert_eq!(
            serde_json::to_string(&res).unwrap().matches("beta").count(),
            1
        );

        // Reject combining file_path and files.
        assert!(execute(
            json!({"file_path": "a.txt", "files": [{"file_path": "b.txt"}]}),
            cwd
        )
        .is_err());
        // Reject empty files array.
        assert!(execute(json!({"files": []}), cwd).is_err());
    }

    #[test]
    fn upload_pdf_allowlist_only_permits_direct_pdf_files() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("uploads");
        let nested = uploads.join("sub");
        std::fs::create_dir_all(&nested).unwrap();

        let ok_pdf = uploads.join("doc-1.pdf");
        let nested_pdf = nested.join("doc-2.pdf");
        let txt_file = uploads.join("secret.txt");
        let outside_pdf = dir.path().join("outside.pdf");
        for p in [&ok_pdf, &nested_pdf, &txt_file, &outside_pdf] {
            std::fs::write(p, b"%PDF-1.7\n").unwrap();
        }

        assert!(is_direct_pdf_in_dir(&uploads, &ok_pdf));
        assert!(!is_direct_pdf_in_dir(&uploads, &nested_pdf));
        assert!(!is_direct_pdf_in_dir(&uploads, &txt_file));
        assert!(!is_direct_pdf_in_dir(&uploads, &outside_pdf));
    }

    #[test]
    fn user_selected_file_allowlist_grants_read_only_access_to_exact_file() {
        let dir = tempfile::tempdir().unwrap();
        let selected = dir.path().join("selected.pdf");
        let sibling = dir.path().join("sibling.pdf");
        std::fs::write(&selected, b"%PDF-1.7\n").unwrap();
        std::fs::write(&sibling, b"%PDF-1.7\n").unwrap();

        assert!(!is_user_selected_file(&selected));
        let canonical = allow_user_selected_file(&selected).unwrap();
        assert!(is_user_selected_file(&selected));
        assert!(is_user_selected_file(&canonical));
        assert!(!is_user_selected_file(&sibling));
        assert!(allow_user_selected_file(dir.path()).is_err());
    }
}
