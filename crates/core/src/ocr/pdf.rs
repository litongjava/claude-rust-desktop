//! Mixed PDF reading: text-layer pages are extracted directly, scanned pages
//! are rendered by the local OCR worker and cached per page on disk.
//!
//! Nothing here runs for an ordinary image or text file. A PDF with only text
//! layers produces exactly the old `--- Page N ---` output and no OCR events.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use deepseek_code_ocr_protocol::{
    ErrorCode, FormulaResult, LayoutRegion, Line, SealLine, TableResult, WorkerProgress,
};
use serde::{Deserialize, Serialize};
use tempfile::TempPath;
use tokio::sync::mpsc;

#[cfg(test)]
use super::{OcrError, OcrText};
use super::{sha256_hex, OcrService};
use crate::native_engine::tool_loop::{ocr_stage_label, EngineEvent, OcrProgressEvent};

const MAX_PAGES: usize = 20;
const PAGES_REQUIRED_OVER: usize = 10;
/// Bumped from 3 to 4: v4 saves upright rendered page PNGs (`image_path`) and
/// auto-runs seal/table/formula recognition on regions detected by `use_layout`.
const CACHE_VERSION: u32 = 4;
/// Deepest Form XObject nesting followed before giving up. Scanners and
/// Ghostscript wrap a scan in one or two forms; the limit only bounds broken
/// or hostile files.
const MAX_FORM_DEPTH: usize = 4;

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

/// Fast, OCR-free structural summary of a PDF document (page map, rotations,
/// oversized sheets, and optional P1–P2 text-layer preview).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfManifest {
    pub total_pages: usize,
    pub file_size: u64,
    pub text_layer_pages: Vec<u32>,
    pub scanned_pages: Vec<u32>,
    pub rotated_pages: Vec<u32>,
    pub large_pages: Vec<u32>,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_text: Option<String>,
}

/// Scans a PDF in-memory once (zero OCR / zero worker spawn) and classifies
/// every page into text-layer vs scanned, plus `/Rotate` and oversized sheets.
pub fn scan_manifest(bytes: &[u8]) -> Result<PdfManifest> {
    if !bytes.starts_with(b"%PDF-") {
        bail!("Input is not a valid PDF");
    }
    let structure = load_structure(bytes).ok_or_else(|| anyhow!("Cannot parse PDF structure"))?;
    let pages = structure.document.get_pages();
    let total_pages = pages.len();
    if total_pages == 0 {
        bail!("PDF has no pages");
    }
    let mut text_layer_pages = Vec::new();
    let mut scanned_pages = Vec::new();
    let mut rotated_pages = Vec::new();
    let mut large_pages = Vec::new();
    let mut preview_parts = Vec::new();
    let mut preview_bytes = 0usize;
    const MAX_PREVIEW_BYTES: usize = 4096;

    for (&page_num, &page_id) in &pages {
        if page_rotation_degrees(&structure.document, page_id) != 0 {
            rotated_pages.push(page_num);
        }
        if page_is_large(&structure.document, page_id) {
            large_pages.push(page_num);
        }
        let has_image = page_has_image(&structure.document, page_id);
        let extracted = if structure.decrypted {
            extract_page(&structure.document, page_num)
        } else {
            ExtractedPage {
                text: String::new(),
                failed: true,
            }
        };
        let kind = if extracted.failed {
            PageKind::Scanned
        } else {
            classify_page(&extracted.text, has_image)
        };
        match kind {
            PageKind::TextLayer => {
                text_layer_pages.push(page_num);
                if page_num <= 2 && preview_bytes < MAX_PREVIEW_BYTES {
                    let trimmed = extracted.text.trim();
                    if !trimmed.is_empty() {
                        let remaining = MAX_PREVIEW_BYTES - preview_bytes;
                        let snippet = truncate_utf8(trimmed, remaining);
                        preview_bytes += snippet.len();
                        preview_parts.push(format!("--- Page {page_num} ---\n{snippet}"));
                    }
                }
            }
            PageKind::Scanned => scanned_pages.push(page_num),
        }
    }

    let preview_text = if preview_parts.is_empty() {
        None
    } else {
        Some(preview_parts.join("\n\n"))
    };

    Ok(PdfManifest {
        total_pages,
        file_size: bytes.len() as u64,
        text_layer_pages,
        scanned_pages,
        rotated_pages,
        large_pages,
        sha256: sha256_hex(bytes),
        preview_text,
    })
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn page_rotation_degrees(document: &lopdf::Document, page_id: lopdf::ObjectId) -> i64 {
    let mut node_id = Some(page_id);
    let mut seen = HashSet::new();
    while let Some(id) = node_id {
        if !seen.insert(id) {
            return 0;
        }
        let Ok(node) = document.get_dictionary(id) else {
            return 0;
        };
        if let Ok(value) = node.get(b"Rotate") {
            let resolved = match value {
                lopdf::Object::Reference(r) => document.get_object(*r).ok(),
                other => Some(other),
            };
            if let Some(lopdf::Object::Integer(deg)) = resolved {
                return deg.rem_euclid(360);
            }
        }
        node_id = node
            .get(b"Parent")
            .ok()
            .and_then(|v| v.as_reference().ok());
    }
    0
}

fn page_is_large(document: &lopdf::Document, page_id: lopdf::ObjectId) -> bool {
    let mut node_id = Some(page_id);
    let mut seen = HashSet::new();
    while let Some(id) = node_id {
        if !seen.insert(id) {
            return false;
        }
        let Ok(node) = document.get_dictionary(id) else {
            return false;
        };
        for key in [b"CropBox".as_slice(), b"MediaBox".as_slice()] {
            if let Ok(value) = node.get(key) {
                let resolved = match value {
                    lopdf::Object::Reference(r) => document.get_object(*r).ok(),
                    other => Some(other),
                };
                if let Some(lopdf::Object::Array(coords)) = resolved {
                    if coords.len() == 4 {
                        let num = |obj: &lopdf::Object| match obj {
                            lopdf::Object::Real(v) => Some(f64::from(*v)),
                            lopdf::Object::Integer(v) => Some(*v as f64),
                            _ => None,
                        };
                        if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                            num(&coords[0]),
                            num(&coords[1]),
                            num(&coords[2]),
                            num(&coords[3]),
                        ) {
                            let w = (x1 - x0).abs();
                            let h = (y1 - y0).abs();
                            // Larger than A4/Letter (e.g. A3 is 842x1191 pt).
                            return w > 900.0 || h > 900.0;
                        }
                    }
                }
            }
        }
        node_id = node
            .get(b"Parent")
            .ok()
            .and_then(|v| v.as_reference().ok());
    }
    false
}

/// Formats sorted 1-based page numbers into compact ranges like `"1-3, 5, 7-8"`.
pub fn format_page_ranges(pages: &[u32]) -> String {
    if pages.is_empty() {
        return "none".to_owned();
    }
    let mut parts = Vec::new();
    let mut start = pages[0];
    let mut prev = pages[0];
    for &p in &pages[1..] {
        if p == prev + 1 {
            prev = p;
        } else {
            if start == prev {
                parts.push(start.to_string());
            } else {
                parts.push(format!("{start}-{prev}"));
            }
            start = p;
            prev = p;
        }
    }
    if start == prev {
        parts.push(start.to_string());
    } else {
        parts.push(format!("{start}-{prev}"));
    }
    parts.join(", ")
}

/// Renders a compact, model-friendly Document Manifest for an uploaded or
/// attached PDF, pointing the model at `Read(file_path, pages=...)` when a
/// readable local path is available.
pub fn format_manifest(
    file_name: &str,
    readable_path: Option<&str>,
    manifest: &PdfManifest,
) -> String {
    let size_label = if manifest.file_size >= 1024 * 1024 {
        format!("{:.2} MiB", manifest.file_size as f64 / (1024.0 * 1024.0))
    } else if manifest.file_size >= 1024 {
        format!("{:.1} KiB", manifest.file_size as f64 / 1024.0)
    } else {
        format!("{} B", manifest.file_size)
    };
    let mut lines = vec![
        format!("Attached PDF manifest: {file_name} ({size_label}, {} pages)", manifest.total_pages),
        format!(
            "- Text-layer pages ({}): {}",
            manifest.text_layer_pages.len(),
            format_page_ranges(&manifest.text_layer_pages)
        ),
        format!(
            "- Scanned pages needing OCR ({}): {}",
            manifest.scanned_pages.len(),
            format_page_ranges(&manifest.scanned_pages)
        ),
    ];
    if !manifest.rotated_pages.is_empty() {
        lines.push(format!(
            "- Rotated pages ({}): {}",
            manifest.rotated_pages.len(),
            format_page_ranges(&manifest.rotated_pages)
        ));
    }
    if !manifest.large_pages.is_empty() {
        lines.push(format!(
            "- Oversized/wide pages ({}): {}",
            manifest.large_pages.len(),
            format_page_ranges(&manifest.large_pages)
        ));
    }
    if let Some(path) = readable_path {
        let suggested = if manifest.total_pages > 10 {
            "1-5"
        } else {
            "1-10"
        };
        lines.push(format!("- Read path: {path}"));
        lines.push(format!(
            "- Use Read(file_path=\"{path}\", pages=\"{suggested}\") to read specific pages on demand; scanned pages are recognized locally by OCR and cached per page."
        ));
    }
    if let Some(preview) = &manifest.preview_text {
        lines.push(String::new());
        lines.push("Preview (text-layer pages 1-2):".to_owned());
        lines.push(preview.clone());
    }
    lines.join("\n")
}

/// Fixture convenience: whether each page references an image XObject.
#[cfg(test)]
pub fn pages_with_images(bytes: &[u8]) -> Option<Vec<bool>> {
    let structure = load_structure(bytes)?;
    let pages = structure.document.get_pages();
    Some(
        pages
            .values()
            .map(|page_id| page_has_image(&structure.document, *page_id))
            .collect(),
    )
}

/// Fixture convenience: the real page count from the document structure.
#[cfg(test)]
pub fn page_count(bytes: &[u8]) -> Option<usize> {
    Some(load_structure(bytes)?.document.get_pages().len())
}

/// A parsed PDF plus whether its text may be read. An encrypted document is
/// decrypted with the empty password once; if that fails its page tree and
/// resources remain usable for OCR, but ciphertext is never extracted as text.
pub(crate) struct PdfStructure {
    pub(crate) document: lopdf::Document,
    pub(crate) decrypted: bool,
}

pub(crate) fn load_structure(bytes: &[u8]) -> Option<PdfStructure> {
    let mut document = lopdf::Document::load_mem(bytes).ok()?;
    let decrypted = if document.is_encrypted() {
        document.decrypt("").is_ok()
    } else {
        true
    };
    Some(PdfStructure {
        document,
        decrypted,
    })
}

/// The first effective `/Resources` found by walking from the page to its
/// parents. The nearest non-null entry wins in its entirety: an empty local
/// dictionary hides an ancestor's image instead of merging with it. A present
/// value that is neither a dictionary, a reference nor null is malformed and
/// also stops the walk, and a parent cycle terminates without resources.
fn effective_resources<'a>(
    document: &'a lopdf::Document,
    page_id: lopdf::ObjectId,
) -> Option<&'a lopdf::Dictionary> {
    let mut node_id = Some(page_id);
    let mut seen = HashSet::new();
    while let Some(id) = node_id {
        if !seen.insert(id) {
            return None;
        }
        let node = document.get_dictionary(id).ok()?;
        match node.get(b"Resources") {
            Ok(lopdf::Object::Reference(resource_id)) => {
                return document.get_dictionary(*resource_id).ok()
            }
            Ok(lopdf::Object::Dictionary(dictionary)) => return Some(dictionary),
            // An absent or null entry inherits from the parent.
            Ok(lopdf::Object::Null) | Err(_) => {}
            Ok(_) => return None,
        }
        node_id = node
            .get(b"Parent")
            .ok()
            .and_then(|value| value.as_reference().ok());
    }
    None
}

fn page_has_image(document: &lopdf::Document, page_id: lopdf::ObjectId) -> bool {
    let Some(resources) = effective_resources(document, page_id) else {
        return false;
    };
    let mut explored = HashMap::new();
    resources_have_image(document, resources, &mut explored, MAX_FORM_DEPTH)
}

/// Whether a resource dictionary holds an image, following `/Subtype /Form`
/// XObjects. Office scanners and Ghostscript commonly put the scan inside a
/// Form XObject's own `Resources`, so only looking at the page's top-level
/// XObjects would miss it and let a page with a page-number text layer pass as
/// a text page.
///
/// `explored` records the greatest remaining depth at which each referenced
/// Form was expanded. A Form first met deep in the recursion is expanded again
/// when a shallower path can still reach its image; a Form already expanded at
/// the same or a greater depth is skipped. Only Forms are recorded, because a
/// referenced stream's subtype is unknown until it is loaded.
fn resources_have_image(
    document: &lopdf::Document,
    resources: &lopdf::Dictionary,
    explored: &mut HashMap<lopdf::ObjectId, usize>,
    depth: usize,
) -> bool {
    if depth == 0 {
        return false;
    }
    let Ok(xobjects) = document.get_dict_in_dict(resources, b"XObject") else {
        return false;
    };
    for value in xobjects.iter().map(|(_, value)| value) {
        let (stream, reference) = match value {
            lopdf::Object::Reference(id) => (
                document
                    .get_object(*id)
                    .ok()
                    .and_then(|object| object.as_stream().ok()),
                Some(*id),
            ),
            lopdf::Object::Stream(stream) => (Some(stream), None),
            _ => (None, None),
        };
        let Some(stream) = stream else {
            continue;
        };
        match stream.dict.get(b"Subtype").and_then(lopdf::Object::as_name) {
            Ok(name) if name == b"Image" => return true,
            Ok(name) if name == b"Form" => {
                if let Some(id) = reference {
                    if explored.get(&id).is_some_and(|recorded| *recorded >= depth) {
                        continue;
                    }
                    explored.insert(id, depth);
                }
                let Ok(nested) = document.get_dict_in_dict(&stream.dict, b"Resources") else {
                    continue;
                };
                if resources_have_image(document, nested, explored, depth - 1) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// One page's text-layer outcome. `failed` means the dependency returned an
/// error or unwound; `text` is then empty and the page falls back to OCR.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExtractedPage {
    pub(crate) text: String,
    pub(crate) failed: bool,
}

pub(crate) fn extract_page(document: &lopdf::Document, page: u32) -> ExtractedPage {
    extract_page_with(document, page, |document, text, page| {
        let mut output = pdf_extract::PlainTextOutput::new(text);
        pdf_extract::output_doc_page(document, &mut output, page)
    })
}

/// Extracts every page in `first..=last` with the same formatter. A page's
/// failure never truncates the rest of the document.
pub(crate) fn extract_pages_with(
    document: &lopdf::Document,
    first: usize,
    last: usize,
    mut render: impl FnMut(
        &lopdf::Document,
        &mut String,
        u32,
    ) -> std::result::Result<(), pdf_extract::OutputError>,
) -> Vec<ExtractedPage> {
    (first..=last)
        .map(|page| extract_page_with(document, page as u32, &mut render))
        .collect()
}

/// Runs one page's formatter with the unwind isolated to that page. A
/// malformed content stream makes the locked formatter assert; the partial
/// buffer is discarded and only this numbered page is marked for fallback.
fn extract_page_with(
    document: &lopdf::Document,
    page: u32,
    render: impl FnOnce(
        &lopdf::Document,
        &mut String,
        u32,
    ) -> std::result::Result<(), pdf_extract::OutputError>,
) -> ExtractedPage {
    let mut text = String::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        render(document, &mut text, page)
    }));
    match result {
        Ok(Ok(())) => ExtractedPage {
            text,
            failed: false,
        },
        _ => ExtractedPage {
            text: String::new(),
            failed: true,
        },
    }
}

/// Parses and validates a `pages` value against the real page count. The
/// user-supplied span is validated before the end is clamped, so "1-20" on a
/// three-page PDF still counts as twenty requested pages.
pub(crate) fn parse_pages(range: &str, total: usize) -> Result<(usize, usize)> {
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
    Ok((first, last.min(total)))
}

/// The selected range, defaulting to the whole document only when it is short
/// enough to read without an explicit range.
pub(crate) fn selected_pages(pages: Option<&str>, total: usize) -> Result<(usize, usize)> {
    match pages {
        Some(range) => parse_pages(range, total),
        None => {
            anyhow::ensure!(
                total <= PAGES_REQUIRED_OVER,
                "This PDF has {total} pages; pass pages (for example \"1-5\", at most {MAX_PAGES} pages per request)."
            );
            Ok((1, total))
        }
    }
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout_regions: Vec<LayoutRegion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seal_lines: Vec<SealLine>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<TableResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formulas: Vec<FormulaResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
}

/// `<cache_dir>/<pdf_sha256>/p0001_dpi150_v4.json` (plus optional `_layout` /
/// `_seal` / `_table` / `_formula` suffixes when those optional stages are enabled).
pub fn cache_path(directory: &Path, pdf_sha256: &str, page: u32, dpi: u16) -> PathBuf {
    cache_path_with_options(directory, pdf_sha256, page, dpi, false, None, None, None)
}

#[allow(clippy::too_many_arguments)]
pub fn cache_path_with_options(
    directory: &Path,
    pdf_sha256: &str,
    page: u32,
    dpi: u16,
    use_layout: bool,
    use_seal: Option<bool>,
    use_table: Option<bool>,
    use_formula: Option<bool>,
) -> PathBuf {
    let mut suffix = String::new();
    if use_layout {
        suffix.push_str("_layout");
    }
    match use_seal {
        Some(true) => suffix.push_str("_seal"),
        Some(false) => suffix.push_str("_noseal"),
        None => {}
    }
    match use_table {
        Some(true) => suffix.push_str("_table"),
        Some(false) => suffix.push_str("_notable"),
        None => {}
    }
    match use_formula {
        Some(true) => suffix.push_str("_formula"),
        Some(false) => suffix.push_str("_noformula"),
        None => {}
    }
    directory
        .join(pdf_sha256)
        .join(format!("p{page:04}_dpi{dpi}{suffix}_v{CACHE_VERSION}.json"))
}

/// Reads one cached page. Invalid JSON, a version mismatch, or a page/DPI
/// mismatch is a miss; the page is recognized again instead of failing.
pub fn read_cached_page(
    directory: &Path,
    pdf_sha256: &str,
    page: u32,
    dpi: u16,
) -> Option<CachedPage> {
    read_cached_page_with_options(directory, pdf_sha256, page, dpi, false, None, None, None)
}

#[allow(clippy::too_many_arguments)]
pub fn read_cached_page_with_options(
    directory: &Path,
    pdf_sha256: &str,
    page: u32,
    dpi: u16,
    use_layout: bool,
    use_seal: Option<bool>,
    use_table: Option<bool>,
    use_formula: Option<bool>,
) -> Option<CachedPage> {
    let bytes = std::fs::read(cache_path_with_options(
        directory,
        pdf_sha256,
        page,
        dpi,
        use_layout,
        use_seal,
        use_table,
        use_formula,
    ))
    .ok()?;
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
    write_cached_page_with_options(directory, pdf_sha256, cached, false, None, None, None)
}

#[allow(clippy::too_many_arguments)]
pub fn write_cached_page_with_options(
    directory: &Path,
    pdf_sha256: &str,
    cached: &CachedPage,
    use_layout: bool,
    use_seal: Option<bool>,
    use_table: Option<bool>,
    use_formula: Option<bool>,
) -> std::io::Result<()> {
    write_cached_page_with_target(
        directory,
        pdf_sha256,
        cached,
        use_layout,
        use_seal,
        use_table,
        use_formula,
        |from, to| std::fs::rename(from, to),
    )
}

#[cfg(test)]
fn write_cached_page_with(
    directory: &Path,
    pdf_sha256: &str,
    cached: &CachedPage,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    write_cached_page_with_target(
        directory,
        pdf_sha256,
        cached,
        false,
        None,
        None,
        None,
        rename,
    )
}

/// The rename is injectable so a test can force the lost-race branch. A lost
/// rename is a success only when the winning target validates; otherwise the
/// original rename error is returned and only this writer's temporary file is
/// removed.
#[allow(clippy::too_many_arguments)]
fn write_cached_page_with_target(
    directory: &Path,
    pdf_sha256: &str,
    cached: &CachedPage,
    use_layout: bool,
    use_seal: Option<bool>,
    use_table: Option<bool>,
    use_formula: Option<bool>,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let target = cache_path_with_options(
        directory,
        pdf_sha256,
        cached.page,
        cached.dpi,
        use_layout,
        use_seal,
        use_table,
        use_formula,
    );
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
    if let Err(rename_error) = rename(&temporary, &target) {
        let _ = std::fs::remove_file(&temporary);
        if read_cached_page_with_options(
            directory,
            pdf_sha256,
            cached.page,
            cached.dpi,
            use_layout,
            use_seal,
            use_table,
            use_formula,
        )
        .is_none()
        {
            return Err(rename_error);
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
    pub use_layout: bool,
    pub use_seal: Option<bool>,
    pub use_table: Option<bool>,
    pub use_formula: Option<bool>,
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
                    use_layout: false,
                    use_seal: None,
                    use_table: None,
                    use_formula: None,
                }
            }
            None => Self {
                dpi: 150,
                batch_pages: 5,
                cache_dir: None,
                use_layout: false,
                use_seal: None,
                use_table: None,
                use_formula: None,
            },
        }
    }
}

/// Test seam for a synchronized page exchange. The production path always
/// goes through `OcrService`.
#[cfg(test)]
pub(crate) trait PageExchange: Send {
    fn exchange<'a>(
        &'a mut self,
        path: &'a Path,
        sha256: &'a str,
        page: u32,
        dpi: u16,
        progress: &'a mut dyn FnMut(WorkerProgress),
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::result::Result<OcrText, OcrError>> + Send + 'a>,
    >;
}

/// Test seam: reports that the terminal slot is about to be awaited.
#[cfg(test)]
pub(crate) trait AdmissionObserver: Send {
    fn waiting_for_admission(&mut self);
}

pub struct PdfReadRequest<'a> {
    /// The original path, only for user-facing messages; never rendered.
    pub display_path: PathBuf,
    /// The exact bytes the Read authorized. Moved into blocking analysis.
    pub bytes: Vec<u8>,
    pub pages: Option<&'a str>,
    pub use_layout: bool,
    pub use_seal: Option<bool>,
    pub use_table: Option<bool>,
    pub use_formula: Option<bool>,
    pub service: Option<&'a OcrService>,
    pub sender: mpsc::Sender<EngineEvent>,
    /// SHA-256 captured by a tracked Read; computed in analysis when absent.
    pub digest: Option<String>,
    #[cfg(test)]
    pub exchange: Option<&'a mut dyn PageExchange>,
    #[cfg(test)]
    pub admission: Option<&'a mut dyn AdmissionObserver>,
}

/// Writes the authorized bytes once to a securely created temporary file
/// outside the workspace and the persistent cache. The writer is closed before
/// the worker opens the path; the returned guard unlinks it on drop.
fn write_snapshot(bytes: &[u8]) -> std::io::Result<TempPath> {
    use std::io::Write;
    let mut file = tempfile::Builder::new()
        .prefix("dc-ocr-pdf-")
        .suffix(".pdf")
        .tempfile()?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(file.into_temp_path())
}

pub(crate) struct PdfPreparation {
    pub(crate) total: usize,
    pub(crate) first: u32,
    pub(crate) last: u32,
    /// Text-layer result for every selected page, indexed from `first`.
    pub(crate) texts: Vec<ExtractedPage>,
    pub(crate) sha256: String,
    pub(crate) cached: BTreeMap<u32, CachedPage>,
    pub(crate) scanned: Vec<u32>,
    pub(crate) planned: usize,
    pub(crate) snapshot: Option<TempPath>,
    pub(crate) snapshot_error: Option<String>,
}

/// One document parse, the selected page range, per-page text, image flags,
/// cache hits, and the optional render snapshot. Runs on a blocking thread.
fn prepare_pdf(
    bytes: &[u8],
    pages: Option<&str>,
    settings: &PdfSettings,
    ocr: bool,
    digest: Option<&str>,
) -> Result<PdfPreparation> {
    let structure =
        load_structure(bytes).ok_or_else(|| anyhow!("the PDF structure cannot be parsed"))?;
    let page_ids = structure.document.get_pages();
    let total = page_ids.len();
    if total == 0 {
        bail!("The PDF has no pages");
    }
    // Validate the range against the real count before extracting anything.
    let (first, last) = selected_pages(pages, total)?;
    let images: Vec<bool> = (first..=last)
        .map(|page| {
            page_ids
                .get(&(page as u32))
                .is_some_and(|page_id| page_has_image(&structure.document, *page_id))
        })
        .collect();
    let texts = if structure.decrypted {
        extract_pages_with(&structure.document, first, last, |document, text, page| {
            let mut output = pdf_extract::PlainTextOutput::new(text);
            pdf_extract::output_doc_page(document, &mut output, page)
        })
    } else {
        (first..=last)
            .map(|_| ExtractedPage {
                text: String::new(),
                failed: true,
            })
            .collect()
    };
    let scanned: Vec<u32> = (first..=last)
        .filter(|page| {
            classify_page(
                &texts[page - first].text,
                images.get(page - first).copied().unwrap_or(false),
            ) == PageKind::Scanned
        })
        .map(|page| page as u32)
        .collect();
    let sha256 = digest
        .map(str::to_owned)
        .unwrap_or_else(|| sha256_hex(bytes));
    let mut cached = BTreeMap::new();
    if let Some(directory) = &settings.cache_dir {
        for page in &scanned {
            if let Some(entry) = read_cached_page_with_options(
                directory,
                &sha256,
                *page,
                settings.dpi,
                settings.use_layout,
                settings.use_seal,
                settings.use_table,
                settings.use_formula,
            ) {
                cached.insert(*page, entry);
            }
        }
    }
    let admitted_uncached = if ocr {
        scanned
            .len()
            .saturating_sub(cached.len())
            .min(settings.batch_pages)
    } else {
        0
    };
    let (snapshot, snapshot_error) = if admitted_uncached > 0 {
        match write_snapshot(bytes) {
            Ok(path) => (Some(path), None),
            Err(error) => (
                None,
                Some(format!("cannot prepare the PDF for rendering: {error}")),
            ),
        }
    } else {
        (None, None)
    };
    let planned = if snapshot_error.is_some() {
        cached.len()
    } else {
        planned_page_count(scanned.len(), cached.len(), settings.batch_pages, ocr)
    };
    Ok(PdfPreparation {
        total,
        first: first as u32,
        last: last as u32,
        texts,
        sha256,
        cached,
        scanned,
        planned,
        snapshot,
        snapshot_error,
    })
}

/// Reads the requested page range, filling scanned pages from the page cache
/// or the OCR worker. Finished pages are written to disk immediately; a
/// failure keeps every page that already succeeded and marks the result
/// `partial`.
pub async fn read_pdf(request: PdfReadRequest<'_>) -> Result<serde_json::Value> {
    let path_display = request.display_path.display().to_string();
    let mut settings = PdfSettings::from_service(request.service);
    settings.use_layout = request.use_layout;
    settings.use_seal = request.use_seal;
    settings.use_table = request.use_table;
    settings.use_formula = request.use_formula;
    let pages = request.pages.map(str::to_owned);
    let digest = request.digest.clone();
    let service = request.service;
    let sender = request.sender;
    #[cfg(test)]
    let mut exchange = request.exchange;
    #[cfg(test)]
    let mut admission = request.admission;
    let bytes = request.bytes;
    // Analysis, cache probing and the render snapshot stay off the executor.
    // The input vector and the parsed document are released here, before any
    // page exchange starts.
    let preparation_settings = settings.clone();
    let ocr = service.is_some();
    let preparation = tokio::task::spawn_blocking(move || {
        prepare_pdf(
            &bytes,
            pages.as_deref(),
            &preparation_settings,
            ocr,
            digest.as_deref(),
        )
    })
    .await
    .map_err(|error| anyhow!("PDF analysis was cancelled: {error}"))?
    .map_err(|error| anyhow!("Cannot read {path_display}: {error}"))?;
    let PdfPreparation {
        total,
        first,
        last,
        texts,
        sha256: pdf_sha,
        mut cached,
        scanned,
        planned,
        snapshot,
        snapshot_error,
    } = preparation;
    let scanned_set: HashSet<u32> = scanned.iter().copied().collect();

    // Reserve the terminal slot before publishing any activity, so a
    // saturated channel can never lose the frame that clears the indicator.
    let mut progress = PageProgress::new(&sender, planned);
    if planned > 0 {
        #[cfg(test)]
        if let Some(observer) = admission.as_deref_mut() {
            observer.waiting_for_admission();
        }
        match sender.clone().reserve_owned().await {
            Ok(permit) => progress.admit(permit),
            Err(_) => progress.disable(),
        }
    }

    let mut blocks: BTreeMap<u32, String> = BTreeMap::new();
    let mut deferred: Vec<u32> = Vec::new();
    let mut failed: Vec<u32> = Vec::new();
    let mut ocr_pages = 0usize;
    let mut ocr_available = service.is_some();
    let mut ocr_error: Option<String> = snapshot_error.clone().or_else(|| {
        (!ocr_available).then(|| "the optional OCR package is not installed".to_owned())
    });
    let mut batch_budget = settings.batch_pages;
    let render_path = snapshot.as_deref();

    for page in first..=last {
        if !scanned_set.contains(&page) {
            blocks.insert(
                page,
                format!(
                    "--- Page {page} ---\n{}",
                    texts[(page - first) as usize].text.trim_end()
                ),
            );
            continue;
        }
        // A cached page is free: it neither counts against the batch budget
        // nor starts a worker. The entry was read before the loop started.
        if let Some(cached) = cached.remove(&page) {
            progress.start(page);
            progress.page(
                page,
                "cached",
                "using a cached OCR result",
                cached.backend.clone(),
            );
            blocks.insert(
                page,
                ocr_block_full(
                    page,
                    &cached.text,
                    cached.image_path.as_deref(),
                    &cached.seal_lines,
                    &cached.tables,
                    &cached.formulas,
                ),
            );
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
            let end = (page + settings.batch_pages.saturating_sub(1) as u32).min(last);
            blocks.insert(page, deferred_block(page, end, settings.batch_pages));
            continue;
        }
        let Some(render_path) = render_path else {
            blocks.insert(
                page,
                failed_block(page, "the PDF render snapshot is unavailable"),
            );
            failed.push(page);
            continue;
        };
        batch_budget -= 1;
        progress.start(page);
        let result = {
            let mut on_worker = |frame: WorkerProgress| {
                progress.page(
                    page,
                    &frame.stage,
                    ocr_stage_label(&frame.stage),
                    frame.backend.clone(),
                );
            };
            // Enable whole-page orientation correction for scanned PDF pages so
            // sideways/upside-down scans (with PDF `/Rotate 0`) are rotated
            // before detection when `PP-LCNet_x1_0_doc_ori.onnx` is installed.
            // When the optional model is absent, the worker skips this stage.
            let page_options = super::OcrOptions {
                use_doc_ori: Some(true),
                use_layout: settings.use_layout.then_some(true),
                use_seal: settings.use_seal,
                use_table: settings.use_table,
                use_formula: settings.use_formula,
                ..super::OcrOptions::default()
            };
            let page_image_path = settings.cache_dir.as_ref().map(|dir| {
                dir.join(&pdf_sha)
                    .join(format!("p{page:04}_dpi{}.png", settings.dpi))
            });
            #[cfg(test)]
            {
                if let Some(exchange) = exchange.as_mut() {
                    (**exchange)
                        .exchange(render_path, &pdf_sha, page, settings.dpi, &mut on_worker)
                        .await
                } else {
                    let service = service.expect("an available OCR service");
                    service
                        .ocr_pdf_page_with_progress(
                            render_path,
                            &pdf_sha,
                            page,
                            settings.dpi,
                            page_image_path.as_deref(),
                            page_options,
                            &mut on_worker,
                        )
                        .await
                }
            }
            #[cfg(not(test))]
            {
                let service = service.expect("an available OCR service");
                service
                    .ocr_pdf_page_with_progress(
                        render_path,
                        &pdf_sha,
                        page,
                        settings.dpi,
                        page_image_path.as_deref(),
                        page_options,
                        &mut on_worker,
                    )
                    .await
            }
        };
        match result {
            Ok(text) => {
                ocr_pages += 1;
                blocks.insert(
                    page,
                    ocr_block_full(
                        page,
                        &text.text,
                        text.saved_image_path.as_deref(),
                        &text.seal_lines,
                        &text.tables,
                        &text.formulas,
                    ),
                );
                write_page_cache(
                    &settings,
                    &pdf_sha,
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
                        layout_regions: text.layout_regions,
                        seal_lines: text.seal_lines,
                        tables: text.tables,
                        formulas: text.formulas,
                        image_path: text.saved_image_path,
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
                    &pdf_sha,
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
                        layout_regions: Vec::new(),
                        seal_lines: Vec::new(),
                        tables: Vec::new(),
                        formulas: Vec::new(),
                        image_path: None,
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
    drop(snapshot);

    let content = (first..=last)
        .map(|page| {
            blocks
                .remove(&page)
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

fn write_page_cache(settings: &PdfSettings, sha: &str, cached: CachedPage) {
    let Some(directory) = &settings.cache_dir else {
        return;
    };
    // A cache failure never fails the read; the page is simply recognized
    // again next time.
    if let Err(error) = write_cached_page_with_options(
        directory,
        sha,
        &cached,
        settings.use_layout,
        settings.use_seal,
        settings.use_table,
        settings.use_formula,
    ) {
        tracing::warn!(
            module = "Ocr",
            "cannot cache PDF page {}: {error}",
            cached.page
        );
    }
}

fn ocr_block(page: u32, text: &str) -> String {
    ocr_block_full(page, text, None, &[], &[], &[])
}

fn ocr_block_full(
    page: u32,
    text: &str,
    image_path: Option<&str>,
    seal_lines: &[SealLine],
    tables: &[TableResult],
    formulas: &[FormulaResult],
) -> String {
    let text = text.trim_end();
    let header = match image_path.map(str::trim).filter(|p| !p.is_empty()) {
        Some(path) => format!("--- Page {page} (OCR from {path}) ---"),
        None => format!("--- Page {page} (OCR) ---"),
    };
    let has_extra = !seal_lines.is_empty() || !tables.is_empty() || !formulas.is_empty();
    let mut out = if text.is_empty() && !has_extra {
        format!("{header}\n[Page {page}: no text detected on this scanned page]")
    } else if text.is_empty() {
        header
    } else {
        format!("{header}\n{text}")
    };
    if !tables.is_empty() {
        for table in tables {
            let trimmed = table.html.trim();
            if !trimmed.is_empty() {
                out.push_str("\n[Table]\n");
                out.push_str(trimmed);
            }
        }
    }
    if !formulas.is_empty() {
        out.push_str("\n[Formula]");
        for formula in formulas {
            let trimmed = formula.latex.trim();
            if !trimmed.is_empty() {
                out.push('\n');
                out.push_str(trimmed);
            }
        }
    }
    if !seal_lines.is_empty() {
        out.push_str("\n[Seal]");
        for line in seal_lines {
            let trimmed = line.text.trim();
            if !trimmed.is_empty() {
                out.push('\n');
                out.push_str(trimmed);
            }
        }
    }
    out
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

/// Emits one `pdf_page` progress event per stage and always a terminal frame
/// for an admitted activity. The terminal slot is reserved before `starting`,
/// so `done` is enqueued even when every unreserved slot is full.
struct PageProgress<'a> {
    sender: &'a mpsc::Sender<EngineEvent>,
    total: usize,
    current: usize,
    started: bool,
    enabled: bool,
    permit: Option<mpsc::OwnedPermit<EngineEvent>>,
}

impl<'a> PageProgress<'a> {
    fn new(sender: &'a mpsc::Sender<EngineEvent>, total: usize) -> Self {
        Self {
            sender,
            total,
            current: 0,
            started: false,
            enabled: total > 0,
            permit: None,
        }
    }

    fn admit(&mut self, permit: mpsc::OwnedPermit<EngineEvent>) {
        self.permit = Some(permit);
    }

    /// The receiver closed while the terminal slot was being reserved: no
    /// consumer exists, so progress is disabled and the Read result is kept.
    fn disable(&mut self) {
        self.enabled = false;
        self.total = 0;
        self.permit = None;
    }

    fn send(&self, event: OcrProgressEvent) {
        if self.enabled {
            let _ = self.sender.try_send(EngineEvent::OcrProgress(event));
        }
    }

    fn start(&mut self, page: u32) {
        if !self.enabled || self.started || self.total == 0 {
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
        if !self.enabled {
            return;
        }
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

    /// Takes the reserved slot exactly once. The permit is the state, so a
    /// failed `try_send` of an earlier frame cannot suppress the terminal one.
    fn finish(&mut self) {
        let Some(permit) = self.permit.take() else {
            return;
        };
        permit.send(EngineEvent::OcrProgress(OcrProgressEvent {
            phase: "pdf_page".into(),
            stage: "done".into(),
            current: self.current.min(self.total),
            total: self.total,
            page: None,
            backend: None,
            message: "Local PDF OCR finished".into(),
            done: true,
        }));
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
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::oneshot;

    const TEXT_ONE: &str = "BT /F1 12 Tf 72 720 Td (First page sentence.) Tj ET";
    const TEXT_TWO: &str = "BT /F1 12 Tf 72 700 Td (Second page sentence.) Tj ET";
    const TEXT_THREE: &str = "BT /F1 12 Tf 72 680 Td (Third page sentence.) Tj ET";

    fn image_xobject(document: &mut Document) -> lopdf::ObjectId {
        document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0],
        ))
    }

    fn form_xobject(document: &mut Document, resources: Object) -> lopdf::ObjectId {
        document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => resources,
            },
            Vec::new(),
        ))
    }

    fn build_pdf(pages: &[(&str, bool)]) -> Vec<u8> {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let image_id = image_xobject(&mut document);
        let mut kids = Vec::new();
        for (content, with_image) in pages {
            let mut resources = dictionary! { "Font" => dictionary! { "F1" => font_id } };
            if *with_image {
                resources.set("XObject", dictionary! { "Im0" => image_id });
            }
            let resources_id = document.add_object(resources);
            let content_id =
                document.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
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

    fn cached_page(page: u32, dpi: u16, text: &str) -> CachedPage {
        CachedPage {
            page,
            dpi,
            text: text.into(),
            lines: Vec::new(),
            backend: Some("cpu".into()),
            applied_rotation: None,
            pipeline_stages: Vec::new(),
            truncated: false,
            dropped_low_confidence: 0,
            layout_regions: Vec::new(),
            seal_lines: Vec::new(),
            tables: Vec::new(),
            formulas: Vec::new(),
            image_path: None,
        }
    }

    fn test_ocr_text(text: &str) -> OcrText {
        OcrText {
            text: text.into(),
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
        }
    }

    fn service_with_cache(cache_dir: PathBuf, batch_pages: usize) -> Arc<OcrService> {
        OcrService::new(super::super::OcrConfig {
            worker: PathBuf::new(),
            model_dir: PathBuf::new(),
            pdf_cache_dir: Some(cache_dir),
            pdf_dpi: 150,
            pdf_batch_pages: batch_pages,
            ..super::super::OcrConfig::default()
        })
    }

    fn crashing_worker() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("cmd.exe")
        } else {
            PathBuf::from("/bin/false")
        }
    }

    fn crashing_service(cache_dir: PathBuf, batch_pages: usize) -> Arc<OcrService> {
        OcrService::new(super::super::OcrConfig {
            worker: crashing_worker(),
            model_dir: PathBuf::new(),
            pdf_cache_dir: Some(cache_dir),
            pdf_dpi: 150,
            pdf_batch_pages: batch_pages,
            timeout: Duration::from_secs(2),
            ..super::super::OcrConfig::default()
        })
    }

    fn request<'a>(
        display_path: PathBuf,
        bytes: Vec<u8>,
        pages: Option<&'a str>,
        service: Option<&'a OcrService>,
        sender: mpsc::Sender<EngineEvent>,
    ) -> PdfReadRequest<'a> {
        PdfReadRequest {
            display_path,
            bytes,
            pages,
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service,
            sender,
            digest: None,
            exchange: None,
            admission: None,
        }
    }

    async fn drain_progress(receiver: &mut mpsc::Receiver<EngineEvent>) -> Vec<OcrProgressEvent> {
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if let EngineEvent::OcrProgress(progress) = event {
                events.push(progress);
            }
        }
        events
    }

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

    #[test]
    fn image_xobjects_are_detected_per_page() {
        let scanned = build_pdf(&[(TEXT_ONE, true)]);
        assert_eq!(pages_with_images(&scanned), Some(vec![true]));
        assert_eq!(page_count(&scanned), Some(1));
        let text = build_pdf(&[(TEXT_ONE, false)]);
        assert_eq!(pages_with_images(&text), Some(vec![false]));
        assert_eq!(pages_with_images(b"not a pdf"), None);
    }

    #[test]
    fn effective_resources_take_the_nearest_non_null_dictionary() {
        // Inline resources on the page-tree ancestor.
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let image_id = image_xobject(&mut document);
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image_id } },
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(page_has_image(&document, page_id));

        // The same resources reached through a reference.
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let image_id = image_xobject(&mut document);
        let resources_id =
            document.add_object(dictionary! { "XObject" => dictionary! { "Im0" => image_id } });
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
            "Resources" => resources_id,
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(page_has_image(&document, page_id));

        // An empty local dictionary hides the ancestor image entirely.
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let image_id = image_xobject(&mut document);
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => dictionary! {},
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image_id } },
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(!page_has_image(&document, page_id));

        // A present non-dictionary value is malformed, not an ancestor merge.
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let image_id = image_xobject(&mut document);
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => Object::Integer(1),
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image_id } },
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(!page_has_image(&document, page_id));

        // A parent cycle terminates instead of recursing forever.
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
            "Parent" => page_id,
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(!page_has_image(&document, page_id));
    }

    #[test]
    fn images_wrapped_in_form_xobjects_are_detected_without_following_cycles() {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let image_id = image_xobject(&mut document);
        let form_resources =
            document.add_object(dictionary! { "XObject" => dictionary! { "Im0" => image_id } });
        let form_id = form_xobject(&mut document, Object::Reference(form_resources));
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => dictionary! { "XObject" => dictionary! { "Fm0" => form_id } },
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(page_has_image(&document, page_id));

        // Two forms referring to each other terminate.
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let form_a = document.new_object_id();
        let form_b = document.new_object_id();
        let resources_a =
            document.add_object(dictionary! { "XObject" => dictionary! { "FmB" => form_b } });
        let resources_b =
            document.add_object(dictionary! { "XObject" => dictionary! { "FmA" => form_a } });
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
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => dictionary! { "XObject" => dictionary! { "Fm0" => form_a } },
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(!page_has_image(&document, page_id));
    }

    #[test]
    fn a_form_first_reached_too_deep_is_reopened_shallow_enough() {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let image_id = image_xobject(&mut document);
        let holder = form_xobject(
            &mut document,
            dictionary! { "XObject" => dictionary! { "Im0" => image_id } }.into(),
        );
        let target = form_xobject(
            &mut document,
            dictionary! { "XObject" => dictionary! { "FmHolder" => holder } }.into(),
        );
        let deep3 = form_xobject(
            &mut document,
            dictionary! { "XObject" => dictionary! { "FmTarget" => target } }.into(),
        );
        let deep2 = form_xobject(
            &mut document,
            dictionary! { "XObject" => dictionary! { "FmDeep3" => deep3 } }.into(),
        );
        let deep1 = form_xobject(
            &mut document,
            dictionary! { "XObject" => dictionary! { "FmDeep2" => deep2 } }.into(),
        );
        let shallow = form_xobject(
            &mut document,
            dictionary! { "XObject" => dictionary! { "FmTarget" => target } }.into(),
        );
        let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => dictionary! {
                "XObject" => dictionary! { "FmA" => deep1, "FmB" => shallow },
            },
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::from(page_id)],
            "Count" => 1,
        };
        document.objects.insert(pages_id, Object::Dictionary(pages));
        assert!(page_has_image(&document, page_id));
    }

    #[tokio::test]
    async fn damaged_page_text_falls_back_without_truncating_the_document() {
        let bytes = build_pdf(&[(TEXT_ONE, false), ("1 2 3 cm", false), (TEXT_THREE, false)]);
        let (sender, mut receiver) = mpsc::channel(8);
        let out = read_pdf(request(
            PathBuf::from("damaged.pdf"),
            bytes,
            Some("1-3"),
            None,
            sender,
        ))
        .await
        .unwrap();
        assert_eq!(out["pages"], 3);
        let content = out["content"].as_str().unwrap();
        assert!(content.contains("--- Page 1 ---"), "{content}");
        assert!(content.contains("First page sentence."), "{content}");
        assert!(content.contains("--- Page 2 (OCR failed) ---"), "{content}");
        assert!(content.contains("--- Page 3 ---"), "{content}");
        assert!(content.contains("Third page sentence."), "{content}");
        assert_eq!(out["partial"], true);
        assert_eq!(out["failed_ocr_pages"], serde_json::json!([2]));
        assert!(drain_progress(&mut receiver).await.is_empty());
    }

    #[test]
    fn an_ordinary_formatter_error_discards_only_its_page() {
        let bytes = build_pdf(&[(TEXT_ONE, false), (TEXT_TWO, false), (TEXT_THREE, false)]);
        let structure = load_structure(&bytes).unwrap();
        let pages = extract_pages_with(&structure.document, 1, 3, |document, text, page| {
            if page == 2 {
                text.push_str("partial prefix");
                return Err(pdf_extract::OutputError::PdfError(
                    lopdf::Error::PageNumberNotFound(99),
                ));
            }
            let mut output = pdf_extract::PlainTextOutput::new(text);
            pdf_extract::output_doc_page(document, &mut output, page)
        });
        assert!(pages[0].text.contains("First page sentence."));
        assert!(pages[1].failed);
        assert!(pages[1].text.is_empty());
        assert!(pages[2].text.contains("Third page sentence."));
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
    fn page_ranges_match_the_shared_reader_limits() {
        assert_eq!(parse_pages("3", 5).unwrap(), (3, 3));
        assert_eq!(parse_pages("2-4", 5).unwrap(), (2, 4));
        // Twenty requested pages are allowed and clamped to the real total.
        assert_eq!(parse_pages("1-20", 3).unwrap(), (1, 3));
        assert!(parse_pages("1-21", 30).is_err());
        assert!(parse_pages("6", 5).is_err());
        assert!(parse_pages("4-2", 5).is_err());
        assert!(parse_pages("0", 5).is_err());
        assert_eq!(selected_pages(None, 10).unwrap(), (1, 10));
        assert!(selected_pages(None, 11).is_err());
    }

    #[test]
    fn page_cache_round_trips_and_ignores_v1_and_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let cached = cached_page(3, 150, "第 3 页");
        write_cached_page(directory.path(), "abc", &cached).unwrap();
        let path = cache_path(directory.path(), "abc", 3, 150);
        assert!(path.is_file(), "{}", path.display());
        assert!(path.to_string_lossy().ends_with("_v4.json"));
        let read = read_cached_page(directory.path(), "abc", 3, 150).unwrap();
        assert_eq!(read.text, "第 3 页");
        assert_eq!(read.backend.as_deref(), Some("cpu"));

        // A different DPI or page is a distinct entry.
        assert!(read_cached_page(directory.path(), "abc", 3, 200).is_none());
        assert!(read_cached_page(directory.path(), "abc", 4, 150).is_none());

        // A poisoned v1 entry is in a different namespace and is never read.
        let v1 = directory.path().join("abc").join("p0003_dpi150_v1.json");
        std::fs::write(
            &v1,
            serde_json::to_vec(&cached_page(3, 150, "POISON")).unwrap(),
        )
        .unwrap();
        assert!(read_cached_page(directory.path(), "abc", 3, 150).is_some());
        assert_ne!(
            read_cached_page(directory.path(), "abc", 3, 150)
                .unwrap()
                .text,
            "POISON"
        );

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
    fn a_lost_rename_is_a_success_only_for_a_valid_winner() {
        let directory = tempfile::tempdir().unwrap();
        let sha = "abc";
        let injected = || std::io::Error::new(std::io::ErrorKind::Other, "injected rename failure");
        let target = cache_path(directory.path(), sha, 2, 150);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();

        // A valid winner is success, and this writer's temporary file is gone.
        let winner = cached_page(2, 150, "winner");
        std::fs::write(&target, serde_json::to_vec(&winner).unwrap()).unwrap();
        assert!(write_cached_page_with(
            directory.path(),
            sha,
            &cached_page(2, 150, "new"),
            |_, _| Err(injected()),
        )
        .is_ok());

        // A corrupt winner keeps the original rename error.
        std::fs::write(&target, b"{corrupt").unwrap();
        let error = write_cached_page_with(
            directory.path(),
            sha,
            &cached_page(2, 150, "new"),
            |_, _| Err(injected()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("injected"), "{error}");

        // A valid entry for another page or DPI is not this target.
        std::fs::write(
            &target,
            serde_json::to_vec(&cached_page(3, 150, "wrong")).unwrap(),
        )
        .unwrap();
        assert!(write_cached_page_with(
            directory.path(),
            sha,
            &cached_page(2, 150, "new"),
            |_, _| Err(injected()),
        )
        .is_err());

        // A missing target keeps the original rename error.
        std::fs::remove_file(&target).unwrap();
        assert!(write_cached_page_with(
            directory.path(),
            sha,
            &cached_page(2, 150, "new"),
            |_, _| Err(injected()),
        )
        .is_err());

        let leftovers: Vec<_> = std::fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    struct RecordingExchange {
        texts: BTreeMap<u32, String>,
        errors: BTreeMap<u32, ErrorCode>,
        pages: Vec<u32>,
        paths: Vec<PathBuf>,
        digests: Vec<String>,
    }

    impl RecordingExchange {
        fn new() -> Self {
            Self {
                texts: BTreeMap::new(),
                errors: BTreeMap::new(),
                pages: Vec::new(),
                paths: Vec::new(),
                digests: Vec::new(),
            }
        }
    }

    impl PageExchange for RecordingExchange {
        fn exchange<'a>(
            &'a mut self,
            path: &'a Path,
            sha256: &'a str,
            page: u32,
            _dpi: u16,
            _progress: &'a mut dyn FnMut(WorkerProgress),
        ) -> Pin<Box<dyn Future<Output = std::result::Result<OcrText, OcrError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.pages.push(page);
                self.paths.push(path.to_path_buf());
                self.digests.push(sha256.to_owned());
                if let Some(code) = self.errors.get(&page).copied() {
                    return Err(OcrError {
                        code,
                        message: format!("page {page} failed"),
                    });
                }
                let text = self.texts.get(&page).cloned().unwrap_or_default();
                Ok(test_ocr_text(&text))
            })
        }
    }

    struct SnapshotExchange {
        expected: Vec<u8>,
        label: &'static str,
        replace: Option<(PathBuf, Vec<u8>)>,
        paths: Vec<PathBuf>,
        digests: Vec<String>,
    }

    impl PageExchange for SnapshotExchange {
        fn exchange<'a>(
            &'a mut self,
            path: &'a Path,
            sha256: &'a str,
            page: u32,
            _dpi: u16,
            _progress: &'a mut dyn FnMut(WorkerProgress),
        ) -> Pin<Box<dyn Future<Output = std::result::Result<OcrText, OcrError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.paths.push(path.to_path_buf());
                self.digests.push(sha256.to_owned());
                // The original may change after analysis; the exchange reads
                // only the path the host actually supplied.
                if let Some((original, replacement)) = &self.replace {
                    std::fs::write(original, replacement).unwrap();
                }
                let bytes = std::fs::read(path).unwrap();
                let label = if bytes == self.expected {
                    self.label
                } else {
                    "wrong-bytes"
                };
                Ok(test_ocr_text(&format!("{label}-page-{page}")))
            })
        }
    }

    struct PausingExchange {
        paths: Arc<Mutex<Vec<PathBuf>>>,
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
    }

    impl PageExchange for PausingExchange {
        fn exchange<'a>(
            &'a mut self,
            path: &'a Path,
            _sha256: &'a str,
            _page: u32,
            _dpi: u16,
            _progress: &'a mut dyn FnMut(WorkerProgress),
        ) -> Pin<Box<dyn Future<Output = std::result::Result<OcrText, OcrError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.paths.lock().unwrap().push(path.to_path_buf());
                if let Some(entered) = self.entered.take() {
                    let _ = entered.send(());
                }
                if let Some(release) = self.release.take() {
                    let _ = release.await;
                }
                Ok(test_ocr_text("paused-page"))
            })
        }
    }

    #[tokio::test]
    async fn a_render_snapshot_uses_the_authorized_bytes_after_the_original_changes() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("扫描文档.pdf");
        let a = build_pdf(&[(TEXT_ONE, false), ("", true), ("", true)]);
        let b = build_pdf(&[(TEXT_TWO, false), ("", true), ("", true)]);
        std::fs::write(&original, &a).unwrap();
        let cache_dir = directory.path().join("cache");
        let service = service_with_cache(cache_dir.clone(), 5);
        let sha_a = sha256_hex(&a);
        let sha_b = sha256_hex(&b);
        let mut exchange = SnapshotExchange {
            expected: a.clone(),
            label: "A",
            replace: Some((original.clone(), b.clone())),
            paths: Vec::new(),
            digests: Vec::new(),
        };
        let (sender, mut receiver) = mpsc::channel(32);
        let out = read_pdf(PdfReadRequest {
            display_path: original.clone(),
            bytes: a.clone(),
            pages: Some("1-3"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
            sender,
            digest: None,
            exchange: Some(&mut exchange),
            admission: None,
        })
        .await
        .unwrap();
        let content = out["content"].as_str().unwrap();
        assert!(content.contains("A-page-2"), "{content}");
        assert!(content.contains("A-page-3"), "{content}");
        assert!(!content.contains("B-page"), "{content}");
        assert_eq!(exchange.paths.len(), 2);
        assert_eq!(exchange.paths[0], exchange.paths[1]);
        assert_ne!(exchange.paths[0], original);
        assert!(!exchange.paths[0].starts_with(directory.path()));
        assert!(!exchange.paths[0].starts_with(&cache_dir));
        assert!(exchange.digests.iter().all(|digest| digest == &sha_a));
        // The original really did change, and A's result is still cached.
        assert_eq!(std::fs::read(&original).unwrap(), b);
        assert!(read_cached_page(&cache_dir, &sha_a, 2, 150).is_some());
        assert!(read_cached_page(&cache_dir, &sha_a, 3, 150).is_some());
        assert!(read_cached_page(&cache_dir, &sha_b, 2, 150).is_none());
        assert!(!exchange.paths[0].exists());
        let events = drain_progress(&mut receiver).await;
        let done = events.last().unwrap();
        assert!(done.done);
        assert_eq!((done.current, done.total), (2, 2));

        // Restore A and use a deliberately unusable worker: both scanned pages
        // must come from A's v2 cache without starting it.
        std::fs::write(&original, &a).unwrap();
        let crashing = crashing_service(cache_dir.clone(), 5);
        let (sender, mut receiver) = mpsc::channel(32);
        let out = read_pdf(PdfReadRequest {
            display_path: original,
            bytes: a,
            pages: Some("1-3"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(crashing.as_ref()),
            sender,
            digest: Some(sha_a),
            exchange: None,
            admission: None,
        })
        .await
        .unwrap();
        let content = out["content"].as_str().unwrap();
        assert!(content.contains("A-page-2"), "{content}");
        assert!(content.contains("A-page-3"), "{content}");
        assert_eq!(out["ocr_pages"], 2);
        assert!(out.get("partial").is_none(), "{out}");
        assert!(!crashing.is_worker_running().await);
        let events = drain_progress(&mut receiver).await;
        assert_eq!(events.last().unwrap().stage, "done");
    }

    #[tokio::test]
    async fn a_v1_cache_entry_is_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("scan.pdf");
        let bytes = build_pdf(&[(TEXT_ONE, false), ("", true), ("", true)]);
        std::fs::write(&original, &bytes).unwrap();
        let sha = sha256_hex(&bytes);
        let cache = directory.path().join("cache");
        let v1 = cache.join(&sha).join("p0002_dpi150_v1.json");
        std::fs::create_dir_all(v1.parent().unwrap()).unwrap();
        std::fs::write(
            &v1,
            serde_json::to_vec(&cached_page(2, 150, "POISON")).unwrap(),
        )
        .unwrap();
        let service = crashing_service(cache.clone(), 5);
        let (sender, _receiver) = mpsc::channel(32);
        let out = read_pdf(PdfReadRequest {
            display_path: original,
            bytes,
            pages: Some("1-3"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
            sender,
            digest: None,
            exchange: None,
            admission: None,
        })
        .await
        .unwrap();
        let content = out["content"].as_str().unwrap();
        assert!(!content.contains("POISON"), "{content}");
        assert_eq!(out["partial"], true);
        assert_eq!(out["failed_ocr_pages"], serde_json::json!([2, 3]));
        assert!(read_cached_page(&cache, &sha, 2, 150).is_none());
    }

    #[tokio::test]
    async fn a_snapshot_is_removed_after_a_page_failure() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("scan.pdf");
        let bytes = build_pdf(&[(TEXT_ONE, false), ("", true), ("", true)]);
        std::fs::write(&original, &bytes).unwrap();
        let service = service_with_cache(directory.path().join("cache"), 5);
        let mut exchange = RecordingExchange::new();
        exchange.errors.insert(2, ErrorCode::UnsupportedInput);
        exchange.texts.insert(3, "page three".into());
        let (sender, _receiver) = mpsc::channel(32);
        let out = read_pdf(PdfReadRequest {
            display_path: original,
            bytes,
            pages: Some("1-3"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
            sender,
            digest: None,
            exchange: Some(&mut exchange),
            admission: None,
        })
        .await
        .unwrap();
        assert_eq!(out["failed_ocr_pages"], serde_json::json!([2]));
        assert!(out["content"].as_str().unwrap().contains("page three"));
        assert_eq!(exchange.paths.len(), 2);
        assert!(exchange.paths.iter().all(|path| !path.exists()));
    }

    #[tokio::test]
    async fn a_snapshot_is_removed_when_the_read_is_cancelled() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("scan.pdf");
        let bytes = build_pdf(&[(TEXT_ONE, false), ("", true)]);
        std::fs::write(&original, &bytes).unwrap();
        let service = service_with_cache(directory.path().join("cache"), 5);
        let paths = Arc::new(Mutex::new(Vec::new()));
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let exchange = PausingExchange {
            paths: Arc::clone(&paths),
            entered: Some(entered_tx),
            release: Some(release_rx),
        };
        let handle = tokio::spawn(async move {
            let mut exchange = exchange;
            let (sender, _receiver) = mpsc::channel(8);
            read_pdf(PdfReadRequest {
                display_path: original,
                bytes,
                pages: Some("1-2"),
                use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
                sender,
                digest: None,
                exchange: Some(&mut exchange),
                admission: None,
            })
            .await
        });
        entered_rx.await.unwrap();
        let snapshot = paths.lock().unwrap()[0].clone();
        assert!(snapshot.exists());
        handle.abort();
        let _ = handle.await;
        assert!(!snapshot.exists());
        let _ = release_tx.send(());
    }

    struct WaitingObserver {
        entered: Option<oneshot::Sender<()>>,
    }

    impl AdmissionObserver for WaitingObserver {
        fn waiting_for_admission(&mut self) {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
            }
        }
    }

    #[tokio::test]
    async fn a_saturated_channel_still_delivers_one_terminal_frame() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = build_pdf(&[("", true)]);
        let service = service_with_cache(directory.path().join("cache"), 5);
        let paths = Arc::new(Mutex::new(Vec::new()));
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let exchange = PausingExchange {
            paths,
            entered: Some(entered_tx),
            release: Some(release_rx),
        };
        let (sender, mut receiver) = mpsc::channel(2);
        let handle = tokio::spawn(async move {
            let mut exchange = exchange;
            read_pdf(PdfReadRequest {
                display_path: PathBuf::from("scan.pdf"),
                bytes,
                pages: Some("1"),
                use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
                sender,
                digest: None,
                exchange: Some(&mut exchange),
                admission: None,
            })
            .await
        });
        entered_rx.await.unwrap();
        handle.abort();
        let _ = handle.await;
        let events = drain_progress(&mut receiver).await;
        assert_eq!(
            events.iter().filter(|event| event.done).count(),
            1,
            "{events:?}"
        );
        assert!(
            events.iter().any(|event| event.stage == "starting"),
            "{events:?}"
        );
        let _ = release_tx.send(());
    }

    #[tokio::test]
    async fn capacity_one_delivers_the_terminal_frame_without_starting() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = build_pdf(&[("", true)]);
        let service = service_with_cache(directory.path().join("cache"), 5);
        let mut exchange = RecordingExchange::new();
        exchange.texts.insert(1, "one".into());
        let (sender, mut receiver) = mpsc::channel(1);
        let out = read_pdf(PdfReadRequest {
            display_path: PathBuf::from("scan.pdf"),
            bytes,
            pages: Some("1"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
            sender,
            digest: None,
            exchange: Some(&mut exchange),
            admission: None,
        })
        .await
        .unwrap();
        assert!(out["content"].as_str().unwrap().contains("one"));
        let events = drain_progress(&mut receiver).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].done);
        assert_eq!((events[0].current, events[0].total), (1, 1));
    }

    #[tokio::test]
    async fn a_full_channel_waits_for_admission_before_starting() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = build_pdf(&[("", true)]);
        let service = service_with_cache(directory.path().join("cache"), 5);
        let mut exchange = RecordingExchange::new();
        exchange.texts.insert(1, "one".into());
        let (sender, mut receiver) = mpsc::channel(1);
        sender
            .send(EngineEvent::CompactionNotice("dummy".into()))
            .await
            .unwrap();
        let (entered_tx, entered_rx) = oneshot::channel();
        let observer = WaitingObserver {
            entered: Some(entered_tx),
        };
        let handle = tokio::spawn(async move {
            let mut exchange = exchange;
            let mut observer = observer;
            read_pdf(PdfReadRequest {
                display_path: PathBuf::from("scan.pdf"),
                bytes,
                pages: Some("1"),
                use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
                sender,
                digest: None,
                exchange: Some(&mut exchange),
                admission: Some(&mut observer),
            })
            .await
        });
        entered_rx.await.unwrap();
        // Only the dummy is queued: no starting frame was published while the
        // terminal slot was still unavailable.
        assert!(matches!(
            receiver.try_recv(),
            Ok(EngineEvent::CompactionNotice(_))
        ));
        assert!(receiver.try_recv().is_err());
        let out = handle.await.unwrap().unwrap();
        assert!(out["content"].as_str().unwrap().contains("one"));
        let events = drain_progress(&mut receiver).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].done);
    }

    #[tokio::test]
    async fn cancellation_while_waiting_for_admission_emits_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = build_pdf(&[("", true)]);
        let service = service_with_cache(directory.path().join("cache"), 5);
        let mut exchange = RecordingExchange::new();
        exchange.texts.insert(1, "one".into());
        let (sender, mut receiver) = mpsc::channel(1);
        sender
            .send(EngineEvent::CompactionNotice("dummy".into()))
            .await
            .unwrap();
        let (entered_tx, entered_rx) = oneshot::channel();
        let observer = WaitingObserver {
            entered: Some(entered_tx),
        };
        let handle = tokio::spawn(async move {
            let mut exchange = exchange;
            let mut observer = observer;
            read_pdf(PdfReadRequest {
                display_path: PathBuf::from("scan.pdf"),
                bytes,
                pages: Some("1"),
                use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
                sender,
                digest: None,
                exchange: Some(&mut exchange),
                admission: Some(&mut observer),
            })
            .await
        });
        entered_rx.await.unwrap();
        handle.abort();
        let _ = handle.await;
        // The dummy is not an OCR frame; no activity was admitted.
        assert!(drain_progress(&mut receiver).await.is_empty());
    }

    #[tokio::test]
    async fn a_closed_receiver_keeps_the_read_result() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = build_pdf(&[("", true)]);
        let cache = directory.path().join("cache");
        let sha = sha256_hex(&bytes);
        write_cached_page(&cache, &sha, &cached_page(1, 150, "cached one")).unwrap();
        let service = crashing_service(cache, 5);
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        let out = read_pdf(PdfReadRequest {
            display_path: PathBuf::from("scan.pdf"),
            bytes,
            pages: Some("1"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
            sender,
            digest: Some(sha),
            exchange: None,
            admission: None,
        })
        .await
        .unwrap();
        assert!(out["content"].as_str().unwrap().contains("cached one"));
        assert_eq!(out["ocr_pages"], 1);
        assert!(out.get("partial").is_none(), "{out}");
    }

    #[tokio::test]
    async fn text_only_pdfs_emit_no_progress() {
        let bytes = build_pdf(&[(TEXT_ONE, false)]);
        let (sender, mut receiver) = mpsc::channel(8);
        let out = read_pdf(request(
            PathBuf::from("text.pdf"),
            bytes,
            None,
            None,
            sender,
        ))
        .await
        .unwrap();
        assert!(out["content"]
            .as_str()
            .unwrap()
            .contains("First page sentence."));
        assert!(drain_progress(&mut receiver).await.is_empty());
    }

    #[tokio::test]
    async fn cached_and_admitted_pages_share_the_terminal_total() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = build_pdf(&[("", true), ("", true), ("", true), ("", true)]);
        let cache = directory.path().join("cache");
        let sha = sha256_hex(&bytes);
        write_cached_page(&cache, &sha, &cached_page(2, 150, "cached page 2")).unwrap();
        let service = service_with_cache(cache, 1);
        let mut exchange = RecordingExchange::new();
        exchange.texts.insert(1, "ocr page 1".into());
        let (sender, mut receiver) = mpsc::channel(16);
        let out = read_pdf(PdfReadRequest {
            display_path: PathBuf::from("scan.pdf"),
            bytes,
            pages: Some("1-4"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
            sender,
            digest: Some(sha),
            exchange: Some(&mut exchange),
            admission: None,
        })
        .await
        .unwrap();
        let content = out["content"].as_str().unwrap();
        let one = content.find("--- Page 1 (OCR) ---").unwrap();
        let two = content.find("--- Page 2 (OCR) ---").unwrap();
        let three = content.find("--- Page 3 (OCR deferred) ---").unwrap();
        let four = content.find("--- Page 4 (OCR deferred) ---").unwrap();
        assert!(one < two && two < three && three < four, "{content}");
        assert!(content.contains("ocr page 1"), "{content}");
        assert!(content.contains("cached page 2"), "{content}");
        assert_eq!(out["deferred_ocr_pages"], serde_json::json!([3, 4]));
        assert_eq!(exchange.pages, vec![1]);
        let events = drain_progress(&mut receiver).await;
        let done = events.last().unwrap();
        assert!(done.done);
        assert_eq!((done.current, done.total), (2, 2));
    }

    #[tokio::test]
    async fn a_page_specific_failure_does_not_hide_later_successes() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = build_pdf(&[("", true), ("", true), ("", true)]);
        let cache = directory.path().join("cache");
        let sha = sha256_hex(&bytes);
        let service = service_with_cache(cache.clone(), 5);
        let mut exchange = RecordingExchange::new();
        exchange.texts.insert(1, "page one".into());
        exchange.errors.insert(2, ErrorCode::UnsupportedInput);
        exchange.texts.insert(3, "page three".into());
        let (sender, _receiver) = mpsc::channel(32);
        let out = read_pdf(PdfReadRequest {
            display_path: PathBuf::from("scan.pdf"),
            bytes,
            pages: Some("1-3"),
            use_layout: false,
            use_seal: None,
            use_table: None,
            use_formula: None,
            service: Some(service.as_ref()),
            sender,
            digest: Some(sha.clone()),
            exchange: Some(&mut exchange),
            admission: None,
        })
        .await
        .unwrap();
        let content = out["content"].as_str().unwrap();
        let one = content.find("--- Page 1 (OCR) ---").unwrap();
        let two = content.find("--- Page 2 (OCR failed) ---").unwrap();
        let three = content.find("--- Page 3 (OCR) ---").unwrap();
        assert!(one < two && two < three, "{content}");
        assert_eq!(out["failed_ocr_pages"], serde_json::json!([2]));
        assert_eq!(out["partial"], true);
        assert!(read_cached_page(&cache, &sha, 1, 150).is_some());
        assert!(read_cached_page(&cache, &sha, 2, 150).is_none());
        assert!(read_cached_page(&cache, &sha, 3, 150).is_some());
    }

    #[test]
    fn format_page_ranges_compacts_contiguous_runs() {
        assert_eq!(format_page_ranges(&[]), "none");
        assert_eq!(format_page_ranges(&[1]), "1");
        assert_eq!(format_page_ranges(&[1, 2, 3, 5, 7, 8, 10]), "1-3, 5, 7-8, 10");
    }

    #[test]
    fn scan_manifest_classifies_mixed_pdf_and_builds_readable_summary() {
        let bytes = build_pdf(&[
            (
                "BT /F1 12 Tf 72 720 Td (Page one has plenty of extractable text for the preview section.) Tj ET",
                false,
            ),
            ("", true),
            ("", true),
            (
                "BT /F1 12 Tf 72 720 Td (Page four also has enough text to be classified as text layer.) Tj ET",
                false,
            ),
        ]);
        let manifest = scan_manifest(&bytes).unwrap();
        assert_eq!(manifest.total_pages, 4);
        assert_eq!(manifest.file_size, bytes.len() as u64);
        assert_eq!(manifest.text_layer_pages, vec![1, 4]);
        assert_eq!(manifest.scanned_pages, vec![2, 3]);
        assert!(manifest
            .preview_text
            .as_deref()
            .is_some_and(|p| p.contains("Page one has plenty")));

        let formatted = format_manifest("report.pdf", Some("C:/uploads/abc.pdf"), &manifest);
        assert!(formatted.contains("Attached PDF manifest: report.pdf"), "{formatted}");
        assert!(formatted.contains("Text-layer pages (2): 1, 4"), "{formatted}");
        assert!(formatted.contains("Scanned pages needing OCR (2): 2-3"), "{formatted}");
        assert!(formatted.contains("Read(file_path=\"C:/uploads/abc.pdf\""), "{formatted}");
    }
}
