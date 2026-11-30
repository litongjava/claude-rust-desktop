//! Read, aligned with the reference CLI: text with line numbers, images as
//! model image content, PDFs by page range and notebooks as cells.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::native_engine::tool_loop::EngineEvent;
use tokio::sync::mpsc;

/// Text over this size needs offset/limit or allow_large.
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_PDF_PAGES: usize = 20;
const PDF_PAGES_REQUIRED_OVER: usize = 10;

pub fn definition() -> super::ToolDefinition {
    super::ToolDefinition {
        summary: Some("Read a workspace file and return its text with 1-based line numbers".into()),
        name: "Read".into(),
        description: "Read a file and return its text with 1-based line numbers. Text reads 2000 lines from line 1 by default; offset and limit select another range, and rendered output over 256 KiB is refused unless allow_large is true. Prefer Read over shell cat/sed/head/tail, batch independent Read calls in parallel in one turn, and read whole files or 200-400-line blocks at once instead of slicing 60-100-line chunks. PNG, JPEG, GIF and WebP images up to 5 MiB return as image content when the model accepts it; PDFs return page text for the pages range, with scanned pages recognized locally by OCR (marked (OCR); a batch limit defers extra scanned pages, so continue with the next pages range); .ipynb files return cells with outputs. Long base64 runs in text are replaced with a short placeholder; pass raw=true to read them unchanged. A missing path or directory is an error, and an empty file returns only a warning.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "file_path": {"description": "Path to the file; relative paths resolve against the working directory.", "type": "string"},
                "offset": {"description": "First line to return, 1-based (0 is treated as 1); defaults to 1.", "type": "integer", "minimum": 0},
                "limit": {"description": "Maximum lines to return; defaults to 2000 and must be greater than 0.", "type": "integer", "exclusiveMinimum": 0},
                "pages": {"description": "PDF page range such as \"2\" or \"3-7\", at most 20 pages, required when the PDF has more than 10 pages. Scanned pages are recognized locally and marked (OCR).", "type": "string"},
                "allow_large": {"description": "Allow text output over the 256 KiB limit; use only when the whole file is really needed.", "type": "boolean"},
                "raw": {"description": "Return the file text without collapsing long base64 data.", "type": "boolean"}
            },
            "required": ["file_path"],
            "additionalProperties": false
        }),
    }
}

pub fn execute(input: Value, cwd: &str) -> Result<Value> {
    execute_bound(input, cwd, None)
}

/// Whether this Read call targets an existing `.pdf` file. Kept cheap: the
/// tool loop only uses it to choose the asynchronous PDF path, and every other
/// file keeps the original blocking reader.
pub(crate) fn is_pdf_request(input: &Value, cwd: &str) -> bool {
    resolved_file(input, cwd)
        .ok()
        .flatten()
        .is_some_and(|path| is_pdf(&path))
}

fn is_pdf(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

/// Resolves the input path the same way [`execute_bound`] does, without
/// reading the file. `None` when the path is a bundled skill resource.
fn resolved_file(input: &Value, cwd: &str) -> Result<Option<PathBuf>> {
    let file_path = input["file_path"]
        .as_str()
        .ok_or_else(|| anyhow!("file_path required"))?;
    if crate::skills::bundled_resources::read(Path::new(file_path)).is_some() {
        return Ok(None);
    }
    let path = if super::screenshot_file::readable(Path::new(file_path)) {
        Path::new(file_path).canonicalize()?
    } else {
        PathBuf::from(super::resolve_read_path(file_path, cwd)?)
    };
    Ok(Some(path))
}

/// Asynchronous Read entry point. Only PDFs take the mixed text/OCR path;
/// everything else is delegated to the original synchronous reader.
pub(crate) async fn execute_bound_async(
    input: Value,
    cwd: &str,
    session: Option<&crate::db::session_store::SessionDb>,
    events: mpsc::Sender<EngineEvent>,
) -> Result<Value> {
    let service = crate::ocr::service().map(|service| service.as_ref());
    execute_bound_async_with(input, cwd, session, events, service).await
}

/// Testable variant with an explicit OCR service.
pub(crate) async fn execute_bound_async_with(
    input: Value,
    cwd: &str,
    session: Option<&crate::db::session_store::SessionDb>,
    events: mpsc::Sender<EngineEvent>,
    service: Option<&crate::ocr::OcrService>,
) -> Result<Value> {
    let Some(path) = resolved_file(&input, cwd)? else {
        return execute_bound(input, cwd, session);
    };
    if !is_pdf(&path) {
        return execute_bound(input, cwd, session);
    }
    // Read the file on a blocking thread with the tool's path scope carried
    // over: a 50-100 MiB PDF must not stall a Tokio worker, and the read still
    // has to run under the same workspace permissions. The tracked read records
    // the file stamp for a later Edit, and the bytes feed text and OCR alike.
    let bytes = match session {
        Some(session) => {
            let session = session.clone();
            let path = path.clone();
            tokio::task::spawn_blocking(super::path_scope::carry(move || {
                session.render_tracked_file(&path, |bytes| Ok::<Vec<u8>, anyhow::Error>(bytes))
            }))
            .await??
        }
        None => {
            let path = path.clone();
            tokio::task::spawn_blocking(super::path_scope::carry(move || std::fs::read(&path)))
                .await??
        }
    };
    let pages = optional_pages(&input)?;
    crate::ocr::pdf::read_pdf(crate::ocr::pdf::PdfReadRequest {
        path,
        bytes,
        pages,
        service,
        sender: events,
    })
    .await
}

pub(crate) fn execute_bound(
    input: Value,
    cwd: &str,
    session: Option<&crate::db::session_store::SessionDb>,
) -> Result<Value> {
    let file_path = input["file_path"]
        .as_str()
        .ok_or_else(|| anyhow!("file_path required"))?;
    if let Some(bytes) = crate::skills::bundled_resources::read(Path::new(file_path)) {
        return text(std::str::from_utf8(&bytes)?, &input);
    }
    let path = if super::screenshot_file::readable(Path::new(file_path)) {
        Path::new(file_path)
            .canonicalize()?
            .to_string_lossy()
            .into_owned()
    } else {
        super::resolve_read_path(file_path, cwd)?
    };
    let path = Path::new(&path);
    if !path.exists() {
        return Ok(
            json!({"content": format!("File not found: {}", path.display()), "is_error": true}),
        );
    }
    if path.is_dir() {
        return Ok(
            json!({"content": format!("{} is a directory, not a file. Use Bash `ls` or Glob to list it.", path.display()), "is_error": true}),
        );
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let render = |bytes: Vec<u8>| {
        if image_media_type(&extension).is_some() {
            return image(path, &extension, &bytes);
        }
        let pages = optional_pages(&input)?;
        if extension == "pdf" {
            return pdf(path, pages, &bytes);
        }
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
        text(content, &input)
    };
    match session {
        Some(session) => session.render_tracked_file(path, render),
        None => render(std::fs::read(path)?),
    }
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
        return Ok(json!({
            "content": format!(
                "{} is named .{extension} but its bytes are not a supported PNG, JPEG, GIF, or WebP image; inspect it with Bash `file`.",
                path.display()
            ),
            "is_error": true,
        }));
    };
    let note = if image_media_type(extension) == Some(media_type) {
        String::new()
    } else {
        format!("; the .{extension} extension does not match its bytes")
    };
    use base64::Engine;
    Ok(json!({
        "content": format!("Image file {} ({media_type}, {} bytes{note})", path.display(), bytes.len()),
        "image": {"media_type": media_type, "data": base64::engine::general_purpose::STANDARD.encode(&bytes)}
    }))
}

fn pdf(path: &Path, pages: Option<&str>, bytes: &[u8]) -> Result<Value> {
    let texts = pdf_extract::extract_text_from_mem_by_pages(&bytes)
        .map_err(|error| anyhow!("Cannot extract PDF text from {}: {error}", path.display()))?;
    let total = texts.len();
    let (first, last) = match pages {
        Some(range) => parse_pages(range, total)?,
        None => {
            anyhow::ensure!(total <= PDF_PAGES_REQUIRED_OVER, "This PDF has {total} pages; pass pages (for example \"1-5\", at most {MAX_PDF_PAGES} pages per request).");
            (1, total.max(1))
        }
    };
    let content = (first..=last.min(total))
        .map(|page| format!("--- Page {page} ---\n{}", texts[page - 1].trim_end()))
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(json!({"content": content, "pages": total}))
}

fn parse_pages(range: &str, total: usize) -> Result<(usize, usize)> {
    let parse = |value: &str| {
        value
            .trim()
            .parse::<usize>()
            .map_err(|_| anyhow!("Invalid pages value: {range}"))
    };
    let (first, last) = match range.split_once('-') {
        Some((first, last)) => (parse(first)?, parse(last)?),
        None => {
            let page = parse(range)?;
            (page, page)
        }
    };
    anyhow::ensure!(first >= 1 && first <= last, "Invalid pages range: {range}");
    anyhow::ensure!(
        last - first < MAX_PDF_PAGES,
        "At most {MAX_PDF_PAGES} pages per request"
    );
    anyhow::ensure!(first <= total, "The PDF has {total} pages");
    Ok((first, last))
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
mod tests {
    use super::*;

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
        assert!(image["content"].as_str().unwrap().contains("does not match"));

        std::fs::write(dir.path().join("fake.png"), b"plain text").unwrap();
        let error = execute(json!({"file_path":"fake.png"}), cwd).unwrap();
        assert_eq!(error["is_error"], true);
        assert!(error["content"].as_str().unwrap().contains("not a supported"));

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

    #[test]
    fn page_ranges_are_bounded() {
        assert_eq!(parse_pages("3", 5).unwrap(), (3, 3));
        assert_eq!(parse_pages("2-4", 5).unwrap(), (2, 4));
        assert!(parse_pages("1-21", 30).is_err());
        assert!(parse_pages("6", 5).is_err());
        assert!(parse_pages("4-2", 5).is_err());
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
    ) -> std::sync::Arc<crate::ocr::OcrService> {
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
        crate::ocr::pdf::write_cached_page(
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
            },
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
}
