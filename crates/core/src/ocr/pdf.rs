//! Mixed PDF reading: text-layer pages are extracted directly, scanned pages
//! are rendered by the local OCR worker and cached per page on disk.
//!
//! Nothing here runs for an ordinary image or text file. A PDF with only text
//! layers produces exactly the old `--- Page N ---` output and no OCR events.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use deepseek_code_ocr_protocol::{ErrorCode, Line};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::{sha256_hex, OcrService};
use crate::native_engine::tool_loop::{ocr_stage_label, EngineEvent, OcrProgressEvent};

const MAX_PAGES: usize = 20;
const PAGES_REQUIRED_OVER: usize = 10;
const CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    /// The page has enough extractable text; no OCR is needed.
    TextLayer,
    /// The page is a scan, or is empty apart from an image.
    Scanned,
}

/// Decides whether a page needs OCR.
///
/// A page with at least 20 non-whitespace characters is a text layer. A page
/// with a full-page image or no text at all is a scan. A nearly blank page
/// without an image (a cover or section divider) keeps its few words instead
/// of being sent through OCR, which would only lose them.
pub fn classify_page(extracted_text: &str, has_image_xobject: bool) -> PageKind {
    let trimmed_chars = extracted_text
        .chars()
        .filter(|character| !character.is_whitespace())
        .count();
    if trimmed_chars >= 20 {
        return PageKind::TextLayer;
    }
    if has_image_xobject || trimmed_chars == 0 {
        return PageKind::Scanned;
    }
    PageKind::TextLayer
}

/// Whether each page (in page order) references an image XObject, directly or
/// inside a nested Form XObject. `None` when the file cannot be parsed by
/// lopdf; the caller then classifies by text alone.
pub fn pages_with_images(bytes: &[u8]) -> Option<Vec<bool>> {
    analyze_structure(bytes).map(|(_, images)| images)
}

/// Page count from the document structure, used when text extraction returns
/// fewer pages than the file declares.
pub fn page_count(bytes: &[u8]) -> Option<usize> {
    let document = lopdf::Document::load_mem(bytes).ok()?;
    Some(document.get_pages().len())
}

/// Parses the document structure once: the page count together with the
/// per-page image flags. Both answers come from the same `lopdf` parse, so a
/// large scan is not re-parsed for each one.
fn analyze_structure(bytes: &[u8]) -> Option<(usize, Vec<bool>)> {
    let document = lopdf::Document::load_mem(bytes).ok()?;
    let pages = document.get_pages();
    let images = pages
        .values()
        .map(|page_id| page_has_image(&document, *page_id))
        .collect();
    Some((pages.len(), images))
}

/// Deepest Form XObject nesting followed before giving up. Scanners and
/// Ghostscript wrap a scan in one or two forms; the limit only bounds broken
/// or hostile files.
const MAX_FORM_DEPTH: usize = 4;

fn page_has_image(document: &lopdf::Document, page_id: lopdf::ObjectId) -> bool {
    let Ok((direct, inherited)) = document.get_page_resources(page_id) else {
        return false;
    };
    let resources = direct.into_iter().chain(
        inherited
            .iter()
            .filter_map(|id| document.get_dictionary(*id).ok()),
    );
    let mut visited = HashSet::new();
    resources
        .into_iter()
        .any(|resources| resources_have_image(document, resources, &mut visited, MAX_FORM_DEPTH))
}

/// Whether a resource dictionary holds an image, following `/Subtype /Form`
/// XObjects. Office scanners and Ghostscript commonly put the scan inside a
/// Form XObject's own `Resources`, so only looking at the page's top-level
/// XObjects would miss it and let a page with a page-number text layer pass as
/// a text page.
fn resources_have_image(
    document: &lopdf::Document,
    resources: &lopdf::Dictionary,
    visited: &mut HashSet<lopdf::ObjectId>,
    depth: usize,
) -> bool {
    if depth == 0 {
        return false;
    }
    let xobjects = match resources.get(b"XObject") {
        Ok(lopdf::Object::Reference(id)) => match document.get_dictionary(*id) {
            Ok(dictionary) => dictionary,
            Err(_) => return false,
        },
        Ok(lopdf::Object::Dictionary(dictionary)) => dictionary,
        _ => return false,
    };
    for value in xobjects.iter().map(|(_, value)| value) {
        let stream = match value {
            lopdf::Object::Reference(id) => {
                if !visited.insert(*id) {
                    continue;
                }
                document
                    .get_object(*id)
                    .ok()
                    .and_then(|object| object.as_stream().ok())
            }
            lopdf::Object::Stream(stream) => Some(stream),
            _ => None,
        };
        let Some(stream) = stream else {
            continue;
        };
        match stream.dict.get(b"Subtype").and_then(lopdf::Object::as_name) {
            Ok(name) if name == b"Image" => return true,
            Ok(name) if name == b"Form" => {
                let nested = match stream.dict.get(b"Resources") {
                    Ok(lopdf::Object::Reference(id)) => document.get_dictionary(*id).ok(),
                    Ok(lopdf::Object::Dictionary(dictionary)) => Some(dictionary),
                    _ => None,
                };
                if let Some(nested) = nested {
                    if resources_have_image(document, nested, visited, depth - 1) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// One cached OCR result for a single PDF page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedPage {
    pub page: u32,
    pub dpi: u16,
    pub text: String,
    #[serde(default)]
    pub lines: Vec<Line>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_rotation: Option<u16>,
    #[serde(default)]
    pub pipeline_stages: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub dropped_low_confidence: usize,
}

/// `<cache_dir>/<pdf_sha256>/p0001_dpi150_v1.json`.
pub fn cache_path(directory: &Path, pdf_sha256: &str, page: u32, dpi: u16) -> PathBuf {
    directory
        .join(pdf_sha256)
        .join(format!("p{page:04}_dpi{dpi}_v{CACHE_VERSION}.json"))
}

/// Reads one cached page. Invalid JSON, a version mismatch, or a page/DPI
/// mismatch is a miss; the page is recognized again instead of failing.
pub fn read_cached_page(
    directory: &Path,
    pdf_sha256: &str,
    page: u32,
    dpi: u16,
) -> Option<CachedPage> {
    let bytes = std::fs::read(cache_path(directory, pdf_sha256, page, dpi)).ok()?;
    let cached: CachedPage = serde_json::from_slice(&bytes).ok()?;
    (cached.page == page && cached.dpi == dpi).then_some(cached)
}

/// Writes one page cache entry atomically, so a cancelled request never
/// leaves a half-written JSON file behind. The write happens immediately
/// after each page, so a later timeout still keeps the finished pages.
pub fn write_cached_page(
    directory: &Path,
    pdf_sha256: &str,
    cached: &CachedPage,
) -> std::io::Result<()> {
    let target = cache_path(directory, pdf_sha256, cached.page, cached.dpi);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static TEMPORARY_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temporary = target.with_file_name(format!(
        ".{}.{}.{}.tmp",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("page"),
        std::process::id(),
        TEMPORARY_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let bytes = serde_json::to_vec(cached)?;
    std::fs::write(&temporary, bytes).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        error
    })?;
    if std::fs::rename(&temporary, &target).is_err() {
        // Another writer may already have produced the same page. That is a
        // success; only clean up our temporary file.
        let _ = std::fs::remove_file(&temporary);
        if !target.is_file() {
            return Err(std::io::Error::other("PDF page cache rename failed"));
        }
    }
    Ok(())
}

/// Hardware-derived PDF limits plus the cache location.
#[derive(Debug, Clone)]
pub struct PdfSettings {
    pub dpi: u16,
    pub batch_pages: usize,
    pub cache_dir: Option<PathBuf>,
}

impl PdfSettings {
    pub fn from_service(service: Option<&OcrService>) -> Self {
        match service {
            Some(service) => {
                let config = service.config();
                Self {
                    dpi: config.pdf_dpi.clamp(72, 300) as u16,
                    batch_pages: config.pdf_batch_pages.max(1),
                    cache_dir: config.pdf_cache_dir.clone(),
                }
            }
            None => Self {
                dpi: 150,
                batch_pages: 5,
                cache_dir: None,
            },
        }
    }
}

pub struct PdfReadRequest<'a> {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub pages: Option<&'a str>,
    pub service: Option<&'a OcrService>,
    pub sender: mpsc::Sender<EngineEvent>,
}

/// Parses one PDF off the async runtime thread: text layers, image XObject
/// flags, and the content hash used by the page cache. A damaged text layer
/// falls back to empty pages when the page structure itself is readable, so a
/// scanned page can still be rendered.
fn analyze_pdf(bytes: &[u8]) -> Result<(Vec<String>, Vec<bool>, String)> {
    // One `lopdf` parse answers both "how many pages" and "which pages have
    // images"; re-parsing a large scan takes hundreds of milliseconds.
    let structure = analyze_structure(bytes);
    let texts = match pdf_extract::extract_text_from_mem_by_pages(bytes) {
        Ok(texts) => texts,
        Err(error) => match structure.as_ref() {
            Some((count, _)) if *count > 0 => vec![String::new(); *count],
            _ => return Err(anyhow!("Cannot extract PDF text: {error}")),
        },
    };
    let total = texts
        .len()
        .max(structure.as_ref().map_or(0, |(count, _)| *count));
    if total == 0 {
        bail!("The PDF has no pages");
    }
    let mut texts = texts;
    texts.resize(total, String::new());
    let images = structure.map(|(_, images)| images).unwrap_or_default();
    Ok((texts, images, sha256_hex(bytes)))
}

/// Reads the requested page range, filling scanned pages from the page cache
/// or the OCR worker. Finished pages are written to disk immediately; a
/// failure keeps every page that already succeeded and marks the result
/// `partial`.
pub async fn read_pdf(request: PdfReadRequest<'_>) -> Result<serde_json::Value> {
    let path_display = request.path.display().to_string();
    let bytes = request.bytes;
    // Text extraction and lopdf parsing can take a while on a large scan and
    // must not stall the turn's event loop.
    let (texts, images, pdf_sha) = tokio::task::spawn_blocking(move || analyze_pdf(&bytes))
        .await
        .map_err(|error| anyhow!("PDF analysis was cancelled: {error}"))?
        .map_err(|error| anyhow!("Cannot read {}: {error}", path_display))?;
    let total = texts.len();
    let (first, last) = match request.pages {
        Some(range) => parse_pages(range, total)?,
        None => {
            anyhow::ensure!(
                total <= PAGES_REQUIRED_OVER,
                "This PDF has {total} pages; pass pages (for example \"1-5\", at most {MAX_PAGES} pages per request)."
            );
            (1, total)
        }
    };
    let kind = |page: usize| {
        classify_page(
            texts.get(page - 1).map(String::as_str).unwrap_or_default(),
            images.get(page - 1).copied().unwrap_or(false),
        )
    };
    let scanned: Vec<u32> = (first..=last.min(total))
        .filter(|page| kind(*page) == PageKind::Scanned)
        .map(|page| page as u32)
        .collect();
    let settings = PdfSettings::from_service(request.service);
    let cache_sha = settings.cache_dir.as_ref().map(|_| pdf_sha);
    // Read every cached scanned page once, up front: the same entries do the
    // real work and set the progress total, so the bar can reach N/N instead
    // of jumping from cached+1 to done.
    let mut cached_pages: BTreeMap<u32, CachedPage> = BTreeMap::new();
    if let (Some(directory), Some(sha)) = (settings.cache_dir.as_deref(), cache_sha.as_deref()) {
        for page in &scanned {
            if let Some(cached) = read_cached_page(directory, sha, *page, settings.dpi) {
                cached_pages.insert(*page, cached);
            }
        }
    }
    // Uncached scanned pages beyond the batch budget are only deferred; they
    // must not inflate the total the progress bar promises.
    let planned_pages = planned_page_count(
        scanned.len(),
        cached_pages.len(),
        settings.batch_pages,
        request.service.is_some(),
    );
    let mut progress = PageProgress::new(&request.sender, planned_pages);

    let mut blocks: BTreeMap<u32, String> = BTreeMap::new();
    let mut deferred: Vec<u32> = Vec::new();
    let mut failed: Vec<u32> = Vec::new();
    let mut ocr_pages = 0usize;
    let mut ocr_available = request.service.is_some();
    let mut ocr_error: Option<String> =
        (!ocr_available).then(|| "the optional OCR package is not installed".to_owned());
    let mut batch_budget = settings.batch_pages;
    let scanned_set: HashSet<u32> = scanned.iter().copied().collect();

    for page in first..=last.min(total) {
        let page = page as u32;
        if !scanned_set.contains(&page) {
            blocks.insert(
                page,
                format!(
                    "--- Page {page} ---\n{}",
                    texts[(page - 1) as usize].trim_end()
                ),
            );
            continue;
        }
        // A cached page is free: it neither counts against the batch budget
        // nor starts a worker. The entry was read before the loop started.
        if let Some(cached) = cached_pages.remove(&page) {
            progress.start(page);
            progress.page(
                page,
                "cached",
                "using a cached OCR result",
                cached.backend.clone(),
            );
            blocks.insert(page, ocr_block(page, &cached.text));
            ocr_pages += 1;
            progress.page_done();
            continue;
        }
        if !ocr_available || ocr_error.is_some() {
            let message = ocr_error
                .clone()
                .unwrap_or_else(|| "the optional OCR package is not installed".to_owned());
            blocks.insert(page, failed_block(page, &message));
            failed.push(page);
            continue;
        }
        if batch_budget == 0 {
            deferred.push(page);
            let end = (page + settings.batch_pages.saturating_sub(1) as u32).min(last as u32);
            blocks.insert(page, deferred_block(page, end, settings.batch_pages));
            continue;
        }
        batch_budget -= 1;
        let Some(service) = request.service else {
            unreachable!("ocr_available implies a service");
        };
        progress.start(page);
        let result = {
            let mut on_worker = |frame: deepseek_code_ocr_protocol::WorkerProgress| {
                progress.page(
                    page,
                    &frame.stage,
                    ocr_stage_label(&frame.stage),
                    frame.backend.clone(),
                );
            };
            service
                .ocr_pdf_page_with_progress(
                    &request.path,
                    cache_sha.as_deref().unwrap_or_default(),
                    page,
                    settings.dpi,
                    super::OcrOptions::default(),
                    &mut on_worker,
                )
                .await
        };
        match result {
            Ok(text) => {
                ocr_pages += 1;
                blocks.insert(page, ocr_block(page, &text.text));
                write_page_cache(
                    &settings,
                    cache_sha.as_deref(),
                    CachedPage {
                        page,
                        dpi: settings.dpi,
                        text: text.text,
                        lines: text.lines,
                        backend: text.backend,
                        applied_rotation: text.applied_rotation,
                        pipeline_stages: text.pipeline_stages,
                        truncated: text.truncated,
                        dropped_low_confidence: text.dropped_low_confidence,
                    },
                );
                progress.page_done();
            }
            Err(error) if error.code == ErrorCode::NoText => {
                // An empty scanned page is a valid result, not a failure; it
                // is cached so a repeated read does not rerun OCR.
                ocr_pages += 1;
                blocks.insert(page, ocr_block(page, ""));
                write_page_cache(
                    &settings,
                    cache_sha.as_deref(),
                    CachedPage {
                        page,
                        dpi: settings.dpi,
                        text: String::new(),
                        lines: Vec::new(),
                        backend: None,
                        applied_rotation: None,
                        pipeline_stages: Vec::new(),
                        truncated: false,
                        dropped_low_confidence: 0,
                    },
                );
                progress.page_done();
            }
            Err(error) => {
                if error.code == ErrorCode::Unavailable {
                    ocr_available = false;
                    ocr_error = Some(error.message.clone());
                }
                blocks.insert(page, failed_block(page, &error.message));
                failed.push(page);
                progress.page_done();
            }
        }
    }
    progress.finish();

    let content = (first..=last.min(total))
        .map(|page| {
            blocks
                .remove(&(page as u32))
                .unwrap_or_else(|| format!("--- Page {page} ---\n"))
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut result = serde_json::json!({
        "content": content,
        "pages": total,
    });
    if ocr_pages > 0 {
        result["ocr_pages"] = serde_json::json!(ocr_pages);
    }
    if !deferred.is_empty() {
        result["deferred_ocr_pages"] = serde_json::json!(deferred);
    }
    if !failed.is_empty() {
        result["partial"] = serde_json::json!(true);
        result["failed_ocr_pages"] = serde_json::json!(failed);
        if let Some(error) = ocr_error {
            result["ocr_unavailable"] = serde_json::json!(error);
        }
    }
    Ok(result)
}

fn write_page_cache(settings: &PdfSettings, sha: Option<&str>, cached: CachedPage) {
    let (Some(directory), Some(sha)) = (&settings.cache_dir, sha) else {
        return;
    };
    // A cache failure never fails the read; the page is simply recognized
    // again next time.
    if let Err(error) = write_cached_page(directory, sha, &cached) {
        tracing::warn!(
            module = "Ocr",
            "cannot cache PDF page {}: {error}",
            cached.page
        );
    }
}

fn ocr_block(page: u32, text: &str) -> String {
    let text = text.trim_end();
    if text.is_empty() {
        format!("--- Page {page} (OCR) ---\n[Page {page}: no text detected on this scanned page]")
    } else {
        format!("--- Page {page} (OCR) ---\n{text}")
    }
}

fn failed_block(page: u32, message: &str) -> String {
    format!("--- Page {page} (OCR failed) ---\n[Page {page}: local OCR failed: {message}]")
}

fn deferred_block(page: u32, end: u32, batch_pages: usize) -> String {
    // A one-page budget defers exactly this page; "6-6" would read as a range.
    let range = if page == end {
        page.to_string()
    } else {
        format!("{page}-{end}")
    };
    format!(
        "--- Page {page} (OCR deferred) ---\n[Page {page}: scanned page deferred by batch limit \
({batch_pages} pages/call); call Read with pages=\"{range}\" to continue]"
    )
}

/// Scanned pages this call will actually process: the cached ones plus as
/// many uncached pages as the batch budget allows. Without an OCR service only
/// cached pages run, so deferred pages must not inflate the total.
fn planned_page_count(scanned: usize, cached: usize, batch_pages: usize, ocr: bool) -> usize {
    if ocr {
        cached + scanned.saturating_sub(cached).min(batch_pages)
    } else {
        cached
    }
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
        last - first < MAX_PAGES,
        "At most {MAX_PAGES} pages per request"
    );
    anyhow::ensure!(first <= total, "The PDF has {total} pages");
    let last = last.min(total);
    Ok((first, last))
}

/// Emits one `pdf_page` progress event per stage and always a terminal frame,
/// including when the read future is cancelled.
struct PageProgress<'a> {
    sender: &'a mpsc::Sender<EngineEvent>,
    total: usize,
    current: usize,
    started: bool,
    finished: bool,
}

impl<'a> PageProgress<'a> {
    fn new(sender: &'a mpsc::Sender<EngineEvent>, total: usize) -> Self {
        Self {
            sender,
            total,
            current: 0,
            started: false,
            finished: false,
        }
    }

    fn send(&self, event: OcrProgressEvent) {
        let _ = self.sender.try_send(EngineEvent::OcrProgress(event));
    }

    fn start(&mut self, page: u32) {
        if self.started || self.total == 0 {
            return;
        }
        self.started = true;
        self.current = 1;
        let message = if self.total == 1 {
            "Running local OCR on 1 scanned PDF page...".to_owned()
        } else {
            format!("Running local OCR on {} scanned PDF pages...", self.total)
        };
        self.send(
            OcrProgressEvent::new("pdf_page", "starting", message)
                .with_page(Some(page as usize))
                .with_counts(1, self.total),
        );
    }

    fn page(&self, page: u32, stage: &str, label: &str, backend: Option<String>) {
        self.send(
            OcrProgressEvent::new("pdf_page", stage, format!("PDF page {page}: {label}"))
                .with_page(Some(page as usize))
                .with_counts(self.current.max(1), self.total)
                .with_backend(backend),
        );
    }

    fn page_done(&mut self) {
        self.current = (self.current + 1).min(self.total.max(1));
    }

    fn finish(&mut self) {
        if !self.started || self.finished {
            return;
        }
        self.finished = true;
        self.send(OcrProgressEvent {
            phase: "pdf_page".into(),
            stage: "done".into(),
            current: self.current.min(self.total),
            total: self.total,
            page: None,
            backend: None,
            message: "Local PDF OCR finished".into(),
            done: true,
        });
    }
}

impl Drop for PageProgress<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};

    #[test]
    fn page_classification_prefers_real_text_over_images() {
        assert_eq!(
            classify_page("This page has a real text layer with enough words.", true),
            PageKind::TextLayer
        );
        assert_eq!(classify_page("", false), PageKind::Scanned);
        assert_eq!(classify_page("   \n\t ", false), PageKind::Scanned);
        // A scan usually has a tiny page number recognized in its text layer.
        assert_eq!(classify_page("- 12 -", true), PageKind::Scanned);
        // A nearly blank cover without an image keeps its few words.
        assert_eq!(classify_page("目录", false), PageKind::TextLayer);
        // Nineteen characters is below the threshold.
        assert_eq!(classify_page(&"a".repeat(19), true), PageKind::Scanned);
        assert_eq!(classify_page(&"a".repeat(20), false), PageKind::TextLayer);
    }

    fn single_page_pdf(build_resources: impl FnOnce(&mut Document) -> Object) -> Vec<u8> {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let resources = build_resources(&mut document);
        let resources_id = document.add_object(resources);
        let content_id = document.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf 72 720 Td (Hello) Tj ET".to_vec(),
        ));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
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

    fn sample_pdf(with_image: bool) -> Vec<u8> {
        single_page_pdf(|document| {
            let mut resources = dictionary! {};
            if with_image {
                let image = Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Image",
                        "Width" => 1,
                        "Height" => 1,
                        "ColorSpace" => "DeviceGray",
                        "BitsPerComponent" => 8,
                        "Filter" => "FlateDecode",
                    },
                    vec![0x78, 0x9c, 0x63, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01],
                );
                let image_id = document.add_object(image);
                resources.set("XObject", dictionary! { "Im0" => image_id });
            }
            resources.into()
        })
    }

    /// A scan wrapped in a Form XObject, like Ghostscript and office scanners
    /// produce: `Resources -> XObject -> Fm0 (/Form) -> Resources -> Im0`.
    fn sample_pdf_with_form_image() -> Vec<u8> {
        single_page_pdf(|document| {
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
            let form_resources = document.add_object(dictionary! {
                "XObject" => dictionary! { "Im0" => image_id },
            });
            let form_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                    "Resources" => form_resources,
                },
                b"q 595 0 0 842 0 0 cm /Im0 Do Q".to_vec(),
            ));
            dictionary! { "XObject" => dictionary! { "Fm0" => form_id } }.into()
        })
    }

    /// Two Form XObjects whose resources refer to each other.
    fn sample_pdf_with_form_cycle() -> Vec<u8> {
        single_page_pdf(|document| {
            let form_a = document.new_object_id();
            let form_b = document.new_object_id();
            let resources_a = document.add_object(dictionary! {
                "XObject" => dictionary! { "FmB" => form_b },
            });
            let resources_b = document.add_object(dictionary! {
                "XObject" => dictionary! { "FmA" => form_a },
            });
            let form = |resources| {
                Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Form",
                        "BBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                        "Resources" => resources,
                    },
                    Vec::new(),
                )
            };
            document
                .objects
                .insert(form_a, Object::Stream(form(resources_a)));
            document
                .objects
                .insert(form_b, Object::Stream(form(resources_b)));
            dictionary! { "XObject" => dictionary! { "Fm0" => form_a } }.into()
        })
    }

    #[test]
    fn image_xobjects_are_detected_per_page() {
        let scanned = sample_pdf(true);
        assert_eq!(pages_with_images(&scanned), Some(vec![true]));
        assert_eq!(page_count(&scanned), Some(1));
        let text = sample_pdf(false);
        assert_eq!(pages_with_images(&text), Some(vec![false]));
        assert_eq!(pages_with_images(b"not a pdf"), None);
    }

    #[test]
    fn images_wrapped_in_form_xobjects_are_detected_without_following_cycles() {
        assert_eq!(
            pages_with_images(&sample_pdf_with_form_image()),
            Some(vec![true])
        );
        // Two forms referring to each other must terminate, not recurse.
        assert_eq!(
            pages_with_images(&sample_pdf_with_form_cycle()),
            Some(vec![false])
        );
    }

    #[test]
    fn progress_total_excludes_pages_deferred_by_the_batch_limit() {
        assert_eq!(planned_page_count(20, 0, 5, true), 5);
        assert_eq!(planned_page_count(20, 3, 5, true), 8);
        // Everything cached: the batch limit is irrelevant.
        assert_eq!(planned_page_count(20, 20, 5, true), 20);
        // Without an OCR service only cached pages can be served.
        assert_eq!(planned_page_count(20, 3, 5, false), 3);
        assert_eq!(planned_page_count(20, 0, 5, false), 0);
        assert_eq!(planned_page_count(0, 0, 5, true), 0);
    }

    #[test]
    fn a_deferred_single_page_is_named_once() {
        assert!(deferred_block(6, 6, 1).contains("pages=\"6\""));
        assert!(!deferred_block(6, 6, 1).contains("pages=\"6-6\""));
        assert!(deferred_block(6, 10, 5).contains("pages=\"6-10\""));
    }

    #[test]
    fn page_cache_round_trips_and_ignores_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let cached = CachedPage {
            page: 3,
            dpi: 150,
            text: "第 3 页".into(),
            lines: Vec::new(),
            backend: Some("cpu".into()),
            applied_rotation: Some(90),
            pipeline_stages: vec!["rendering".into(), "det".into(), "rec".into()],
            truncated: false,
            dropped_low_confidence: 1,
        };
        write_cached_page(directory.path(), "abc", &cached).unwrap();
        let path = cache_path(directory.path(), "abc", 3, 150);
        assert!(path.is_file(), "{}", path.display());
        let read = read_cached_page(directory.path(), "abc", 3, 150).unwrap();
        assert_eq!(read.text, "第 3 页");
        assert_eq!(read.backend.as_deref(), Some("cpu"));

        // A different DPI or page is a distinct entry.
        assert!(read_cached_page(directory.path(), "abc", 3, 200).is_none());
        assert!(read_cached_page(directory.path(), "abc", 4, 150).is_none());

        // A truncated cache file is a miss, not an error.
        std::fs::write(&path, b"{\"page\":3,").unwrap();
        assert!(read_cached_page(directory.path(), "abc", 3, 150).is_none());

        // No temporary file is left behind by an interrupted or completed write.
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn page_ranges_match_the_sync_reader_limits() {
        assert_eq!(parse_pages("3", 5).unwrap(), (3, 3));
        assert_eq!(parse_pages("2-4", 5).unwrap(), (2, 4));
        assert!(parse_pages("1-21", 30).is_err());
        assert!(parse_pages("6", 5).is_err());
        assert!(parse_pages("4-2", 5).is_err());
    }
}
