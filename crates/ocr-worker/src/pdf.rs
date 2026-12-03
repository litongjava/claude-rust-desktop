//! Optional PDF page rendering through a dynamically loaded `pdfium`.
//!
//! Nothing is linked or loaded until the first `ocr_pdf_page` request. A
//! missing library only disables PDF OCR; ordinary image OCR never touches
//! this module's loader. The document is opened with `FPDF_LoadCustomDocument`
//! over a `std::fs::File`, so Windows uses the native UTF-16 file API for
//! Chinese paths and the file is read on demand instead of being copied into
//! memory. Each page is closed, and then the document, before returning, so the
//! user's file is not held open on Windows.

use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Cursor, Read};
use std::marker::PhantomData;
use std::os::raw::{c_char, c_int, c_ulong};
use std::path::{Path, PathBuf};

use deepseek_code_ocr_protocol::ErrorCode;
use flate2::read::GzDecoder;
use libloading::Library;
use sha2::{Digest, Sha256};

use crate::image_input::BgrImage;

/// Product-owned allowlist entry for an upstream non-V8 `bblanchon/pdfium-binaries`
/// release archive. The archive SHA-256 is verified offline before inspecting
/// its unique library member; unpinned targets fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PinnedArtifact {
    target: &'static str,
    tag: &'static str,
    archive_name: &'static str,
    archive_sha256: &'static str,
    library_name: &'static str,
}

const PINNED_WIN_X64: PinnedArtifact = PinnedArtifact {
    target: "x86_64-pc-windows-msvc",
    tag: "chromium/8179",
    archive_name: "pdfium-win-x64.tgz",
    archive_sha256: "836a77c9053f624839c66010cddea7b675628a36b8831d2330178bb169d241b6",
    library_name: "pdfium.dll",
};

fn current_pinned_artifact() -> Option<PinnedArtifact> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(PINNED_WIN_X64)
    }
    #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
    {
        None
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Verifies `library_path` offline against the matching release archive seated
/// beside it. Reads the archive once into memory, authenticates its SHA-256
/// against `pin`, locates the unique regular library member without extracting
/// to disk, and verifies that `library_path`'s bytes match that member.
fn verify_library_against_pin(library_path: &Path, pin: PinnedArtifact) -> Result<(), PdfError> {
    let parent = library_path.parent().ok_or_else(|| {
        PdfError::unavailable(format!(
            "PDFium library path {} has no parent directory for proof archive {}",
            library_path.display(),
            pin.archive_name
        ))
    })?;
    let archive_path = parent.join(pin.archive_name);
    if !archive_path.is_file() {
        return Err(PdfError::unavailable(format!(
            "PDFium proof archive {} ({}) is missing beside {}; place the verified non-V8 {} release archive next to {}",
            pin.archive_name,
            pin.tag,
            library_path.display(),
            pin.tag,
            pin.library_name
        )));
    }
    let archive_bytes = std::fs::read(&archive_path).map_err(|error| {
        PdfError::unavailable(format!(
            "cannot read PDFium proof archive {}: {error}",
            archive_path.display()
        ))
    })?;
    let actual_archive_sha = sha256_hex(&archive_bytes);
    if actual_archive_sha != pin.archive_sha256 {
        return Err(PdfError::unavailable(format!(
            "PDFium proof archive {} SHA-256 mismatch (expected {}, got {})",
            archive_path.display(),
            pin.archive_sha256,
            actual_archive_sha
        )));
    }
    let member_sha = extract_unique_library_member_sha256(&archive_bytes, pin.library_name)?;
    let candidate_bytes = std::fs::read(library_path).map_err(|error| {
        PdfError::unavailable(format!(
            "cannot read PDFium library {}: {error}",
            library_path.display()
        ))
    })?;
    let candidate_sha = sha256_hex(&candidate_bytes);
    if candidate_sha != member_sha {
        return Err(PdfError::unavailable(format!(
            "PDFium library {} does not match authenticated {} member {} (expected {}, got {})",
            library_path.display(),
            pin.archive_name,
            pin.library_name,
            member_sha,
            candidate_sha
        )));
    }
    Ok(())
}

fn extract_unique_library_member_sha256(
    archive_bytes: &[u8],
    library_name: &str,
) -> Result<String, PdfError> {
    let decoder = GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);
    let entries = archive.entries().map_err(|error| {
        PdfError::unavailable(format!("corrupt PDFium proof archive: {error}"))
    })?;
    let mut matched_sha: Option<String> = None;
    for entry in entries {
        let mut entry = entry.map_err(|error| {
            PdfError::unavailable(format!("corrupt PDFium proof archive entry: {error}"))
        })?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|error| {
            PdfError::unavailable(format!("invalid PDFium proof archive path: {error}"))
        })?;
        let is_match = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(library_name));
        if !is_match {
            continue;
        }
        if matched_sha.is_some() {
            return Err(PdfError::unavailable(format!(
                "PDFium proof archive contains duplicate {library_name} members"
            )));
        }
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry.read(&mut buf).map_err(|error| {
                PdfError::unavailable(format!(
                    "failed reading {library_name} from PDFium proof archive: {error}"
                ))
            })?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        matched_sha = Some(hex);
    }
    matched_sha.ok_or_else(|| {
        PdfError::unavailable(format!(
            "PDFium proof archive does not contain regular member {library_name}"
        ))
    })
}

/// Largest rendered side. An A0 engineering sheet or a scan at 300 DPI must
/// not allocate a gigapixel bitmap just because the PDF says so.
pub const MAX_PDF_RENDER_SIDE: u32 = 3200;
/// Hard ceiling for one rendered page, independent of the hardware budget.
pub const MAX_PDF_RENDER_PIXELS: u64 = 8 * 1024 * 1024;
const DEFAULT_DPI: u16 = 150;
const RENDER_FLAGS: c_int = 0x01 | 0x800; // FPDF_ANNOT | FPDF_PRINTING

#[derive(Debug)]
pub struct PdfError {
    pub code: ErrorCode,
    pub message: String,
}

impl PdfError {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unavailable, message)
    }

    fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnsupportedInput, message)
    }
}

impl std::fmt::Display for PdfError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

fn library_file_name() -> &'static str {
    if cfg!(windows) {
        "pdfium.dll"
    } else if cfg!(target_os = "macos") {
        "libpdfium.dylib"
    } else {
        "libpdfium.so"
    }
}

/// Finds the shared library without loading it. The explicit path (CLI
/// argument or `DC_OCR_PDFIUM_DLL`) wins, then the OCR runtime directory, then
/// the worker's own directory.
pub fn resolve_library(
    explicit: Option<&Path>,
    runtime_dir: Option<&Path>,
) -> Result<PathBuf, PdfError> {
    let explicit = explicit
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("DC_OCR_PDFIUM_DLL").map(PathBuf::from));
    search_library(explicit.as_deref(), runtime_dir)
}

fn search_library(
    explicit: Option<&Path>,
    runtime_dir: Option<&Path>,
) -> Result<PathBuf, PdfError> {
    let name = library_file_name();
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(PdfError::unavailable(format!(
            "{} was requested but does not exist; place {name} in the OCR runtime directory",
            path.display()
        )));
    }
    let mut searched = Vec::new();
    if let Some(directory) = runtime_dir {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
        searched.push(candidate);
    }
    if let Some(directory) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
        searched.push(candidate);
    }
    let searched = searched
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(PdfError::unavailable(format!(
        "PDF OCR needs {name}; copy it into the OCR runtime directory (looked in: {searched})"
    )))
}

/// The rendered pixel size for one page, after the DPI clamp and the
/// anti-OOM limits.
///
/// `max_det_pixels` is the pipeline's aligned detection budget; a page may
/// use up to twice that, but never more than [`MAX_PDF_RENDER_PIXELS`] or
/// [`MAX_PDF_RENDER_SIDE`]. The aspect ratio is preserved.
pub fn render_size(
    width_points: f32,
    height_points: f32,
    dpi: u16,
    max_det_pixels: u64,
) -> (u32, u32) {
    let dpi = dpi.clamp(72, 300) as f64;
    let to_pixels = |points: f32| {
        if points.is_finite() {
            (f64::from(points) * dpi / 72.0).max(1.0)
        } else {
            1.0
        }
    };
    let mut width = to_pixels(width_points);
    let mut height = to_pixels(height_points);
    let side_cap = f64::from(MAX_PDF_RENDER_SIDE);
    if width > side_cap || height > side_cap {
        let scale = (side_cap / width).min(side_cap / height);
        width *= scale;
        height *= scale;
    }
    let pixel_cap_u64 = max_det_pixels
        .saturating_mul(2)
        .clamp(1_048_576, MAX_PDF_RENDER_PIXELS);
    let pixel_cap = pixel_cap_u64 as f64;
    let pixels = width * height;
    if pixels > pixel_cap {
        let scale = (pixel_cap / pixels).sqrt();
        width *= scale;
        height *= scale;
    }
    let mut final_width = (width.round().max(1.0) as u32).clamp(1, MAX_PDF_RENDER_SIDE);
    let mut final_height = (height.round().max(1.0) as u32).clamp(1, MAX_PDF_RENDER_SIDE);
    // Rounding both axes up can push the integer product slightly past the
    // pixel budget (e.g. 2290x2290 > 5_242_880). Trim the larger axis in
    // integer arithmetic so both the side cap and pixel cap always hold.
    if u64::from(final_width) * u64::from(final_height) > pixel_cap_u64 {
        if final_width >= final_height {
            final_width = ((pixel_cap_u64 / u64::from(final_height)).max(1) as u32)
                .min(MAX_PDF_RENDER_SIDE);
        } else {
            final_height = ((pixel_cap_u64 / u64::from(final_width)).max(1) as u32)
                .min(MAX_PDF_RENDER_SIDE);
        }
    }
    debug_assert!(final_width <= MAX_PDF_RENDER_SIDE && final_height <= MAX_PDF_RENDER_SIDE);
    debug_assert!(u64::from(final_width) * u64::from(final_height) <= pixel_cap_u64);
    (final_width, final_height)
}

/// One C ABI callback table entry. pdfium reads the whole file through this
/// callback, so the document is never copied into a single contiguous buffer.
#[repr(C)]
struct FpdfFileAccess {
    file_len: c_ulong,
    get_block: Option<unsafe extern "C" fn(*mut c_void, c_ulong, *mut u8, c_ulong) -> c_int>,
    param: *mut c_void,
}

struct FileAccess<'a> {
    file: &'a File,
    length: u64,
}

fn read_at(file: &File, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        file.seek_read(buffer, offset)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::FileExt;
        file.read_at(buffer, offset)
    }
}

/// Fills `buffer` from `offset` across as many reads as the platform needs.
/// `seek_read`/`read_at` may return a short count, and a signal
/// (`Interrupted`) may abort a call, so pdfium's one-shot block read must loop
/// instead of treating any short result as a corrupt file.
fn read_exact_at_with(
    offset: u64,
    buffer: &mut [u8],
    mut read: impl FnMut(u64, &mut [u8]) -> io::Result<usize>,
) -> io::Result<()> {
    let mut filled = 0;
    while filled < buffer.len() {
        match read(offset + filled as u64, &mut buffer[filled..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the PDF ended before the requested block",
                ))
            }
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn read_exact_at(file: &File, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
    read_exact_at_with(offset, buffer, |offset, buffer| {
        read_at(file, offset, buffer)
    })
}

unsafe extern "C" fn get_block(
    param: *mut c_void,
    position: c_ulong,
    buffer: *mut u8,
    size: c_ulong,
) -> c_int {
    if param.is_null() || buffer.is_null() {
        return 0;
    }
    // SAFETY: `param` points to the `FileAccess` that outlives the document,
    // and pdfium hands us a writable buffer of `size` bytes.
    let access = unsafe { &*(param as *const FileAccess<'_>) };
    let position = position as u64;
    let size = size as usize;
    if position.saturating_add(size as u64) > access.length {
        return 0;
    }
    let buffer = unsafe { std::slice::from_raw_parts_mut(buffer, size) };
    match read_exact_at(access.file, position, buffer) {
        Ok(()) => 1,
        Err(_) => 0,
    }
}

/// Opens a render snapshot for reading. On Windows the handle shares delete
/// so the host can unlink the snapshot on cancellation without waiting for
/// this worker to exit.
fn open_snapshot(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const FILE_SHARE_DELETE: u32 = 0x0000_0004;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    options.open(path)
}

type InitLibrary = unsafe extern "C" fn();
type DestroyLibrary = unsafe extern "C" fn();
type LoadCustomDocument = unsafe extern "C" fn(*mut FpdfFileAccess, *const c_char) -> *mut c_void;
type CloseDocument = unsafe extern "C" fn(*mut c_void);
type GetPageCount = unsafe extern "C" fn(*mut c_void) -> c_int;
type LoadPage = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void;
type ClosePage = unsafe extern "C" fn(*mut c_void);
type GetPageWidthF = unsafe extern "C" fn(*mut c_void) -> f32;
type GetPageHeightF = unsafe extern "C" fn(*mut c_void) -> f32;
type BitmapCreate = unsafe extern "C" fn(c_int, c_int, c_int) -> *mut c_void;
type BitmapFillRect =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, c_ulong) -> c_int;
type RenderPageBitmap =
    unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, c_int, c_int, c_int, c_int, c_int);
type BitmapGetBuffer = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type BitmapGetStride = unsafe extern "C" fn(*mut c_void) -> c_int;
type BitmapDestroy = unsafe extern "C" fn(*mut c_void);
type GetLastError = unsafe extern "C" fn() -> c_ulong;

struct Api {
    init_library: InitLibrary,
    destroy_library: DestroyLibrary,
    load_custom_document: LoadCustomDocument,
    close_document: CloseDocument,
    get_page_count: GetPageCount,
    load_page: LoadPage,
    close_page: ClosePage,
    get_page_width_f: GetPageWidthF,
    get_page_height_f: GetPageHeightF,
    bitmap_create: BitmapCreate,
    bitmap_fill_rect: BitmapFillRect,
    render_page_bitmap: RenderPageBitmap,
    bitmap_get_buffer: BitmapGetBuffer,
    bitmap_get_stride: BitmapGetStride,
    bitmap_destroy: BitmapDestroy,
    get_last_error: GetLastError,
}

impl Api {
    unsafe fn load(library: &Library) -> Result<Self, PdfError> {
        macro_rules! symbol {
            ($name:literal, $t:ty) => {{
                let loaded: libloading::Symbol<'_, $t> =
                    unsafe { library.get($name) }.map_err(|error| {
                        PdfError::unavailable(format!(
                            "the loaded pdfium does not export {}: {error}",
                            String::from_utf8_lossy(&$name[..$name.len() - 1])
                        ))
                    })?;
                *loaded
            }};
        }
        Ok(Self {
            init_library: symbol!(b"FPDF_InitLibrary\0", InitLibrary),
            destroy_library: symbol!(b"FPDF_DestroyLibrary\0", DestroyLibrary),
            load_custom_document: symbol!(b"FPDF_LoadCustomDocument\0", LoadCustomDocument),
            close_document: symbol!(b"FPDF_CloseDocument\0", CloseDocument),
            get_page_count: symbol!(b"FPDF_GetPageCount\0", GetPageCount),
            load_page: symbol!(b"FPDF_LoadPage\0", LoadPage),
            close_page: symbol!(b"FPDF_ClosePage\0", ClosePage),
            get_page_width_f: symbol!(b"FPDF_GetPageWidthF\0", GetPageWidthF),
            get_page_height_f: symbol!(b"FPDF_GetPageHeightF\0", GetPageHeightF),
            bitmap_create: symbol!(b"FPDFBitmap_Create\0", BitmapCreate),
            bitmap_fill_rect: symbol!(b"FPDFBitmap_FillRect\0", BitmapFillRect),
            render_page_bitmap: symbol!(b"FPDF_RenderPageBitmap\0", RenderPageBitmap),
            bitmap_get_buffer: symbol!(b"FPDFBitmap_GetBuffer\0", BitmapGetBuffer),
            bitmap_get_stride: symbol!(b"FPDFBitmap_GetStride\0", BitmapGetStride),
            bitmap_destroy: symbol!(b"FPDFBitmap_Destroy\0", BitmapDestroy),
            get_last_error: symbol!(b"FPDF_GetLastError\0", GetLastError),
        })
    }
}

struct DocumentGuard<'a> {
    handle: *mut c_void,
    close: CloseDocument,
    _file: PhantomData<&'a File>,
}

impl Drop for DocumentGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.close)(self.handle) };
    }
}

struct PageGuard<'a> {
    handle: *mut c_void,
    close: ClosePage,
    _doc: PhantomData<&'a DocumentGuard<'a>>,
}

impl Drop for PageGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.close)(self.handle) };
    }
}

struct BitmapGuard {
    handle: *mut c_void,
    destroy: BitmapDestroy,
}

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.handle) };
    }
}

/// An initialized pdfium library. Dropping it calls `FPDF_DestroyLibrary`.
pub struct Pdfium {
    api: Api,
    // Function pointers stay valid only while the library is loaded.
    // Rust drops fields in declaration order, and `Drop::drop` runs before any
    // field is dropped, so `FPDF_DestroyLibrary` always runs before `_library`
    // is unloaded.
    _library: Library,
}

impl Pdfium {
    /// Loads and initializes pdfium once. `explicit` is the `--pdfium-dll`
    /// argument; the environment and the two default directories are searched
    /// when it is absent.
    pub fn load(explicit: Option<&Path>, runtime_dir: Option<&Path>) -> Result<Self, PdfError> {
        Self::load_with_pin(current_pinned_artifact(), explicit, runtime_dir, |path| {
            Self::load_verified_path(path)
        })
    }

    fn load_with_pin<T, F>(
        pin: Option<PinnedArtifact>,
        explicit: Option<&Path>,
        runtime_dir: Option<&Path>,
        loader: F,
    ) -> Result<T, PdfError>
    where
        F: FnOnce(&Path) -> Result<T, PdfError>,
    {
        let pin = pin.ok_or_else(|| {
            PdfError::unavailable(
                "PDF OCR is only supported on pinned 64-bit desktop targets (32-bit and unpinned targets are disabled)",
            )
        })?;
        let path = resolve_library(explicit, runtime_dir)?;
        verify_library_against_pin(&path, pin)?;
        loader(&path)
    }

    /// Loads a library path that has already been verified against the pinned
    /// archive proof (or an in-module test ABI shim).
    fn load_verified_path(path: &Path) -> Result<Self, PdfError> {
        // SAFETY: production callers verify the archive proof before reaching
        // this function; in-module tests pass a freshly compiled ABI shim.
        let library = unsafe { Library::new(path) }.map_err(|error| {
            PdfError::unavailable(format!("cannot load {}: {error}", path.display()))
        })?;
        // SAFETY: every symbol below is a pdfium C export with the declared
        // signature; the library outlives the copied function pointers.
        let api = unsafe { Api::load(&library) }?;
        // FPDF_InitLibrary is not thread-safe, and this worker is single
        // threaded, so it runs here exactly once per process.
        unsafe { (api.init_library)() };
        Ok(Self {
            api,
            _library: library,
        })
    }

    /// Renders one 1-based page as BGR. pdfium applies the page's own
    /// `/Rotate`, so the result is already upright.
    pub fn render_page(
        &self,
        path: &Path,
        page: u32,
        dpi: u16,
        max_det_pixels: u64,
    ) -> Result<BgrImage, PdfError> {
        self.render_page_with_hook(path, page, dpi, max_det_pixels, || {})
    }

    fn render_page_with_hook(
        &self,
        path: &Path,
        page: u32,
        dpi: u16,
        max_det_pixels: u64,
        after_bitmap: impl FnOnce(),
    ) -> Result<BgrImage, PdfError> {
        if page == 0 {
            return Err(PdfError::unsupported("page must be 1 or greater"));
        }
        let file = open_snapshot(path).map_err(|error| {
            PdfError::unsupported(format!("cannot open PDF {}: {error}", path.display()))
        })?;
        let length = file
            .metadata()
            .map_err(|error| PdfError::unsupported(format!("cannot read PDF metadata: {error}")))?
            .len();
        if length == 0 {
            return Err(PdfError::unsupported("the PDF file is empty"));
        }
        if length > u64::from(c_ulong::MAX) {
            return Err(PdfError::new(
                ErrorCode::LimitExceeded,
                "the PDF is larger than this platform's file access API supports",
            ));
        }
        let mut access = FileAccess {
            file: &file,
            length,
        };
        let mut file_access = FpdfFileAccess {
            file_len: length as c_ulong,
            get_block: Some(get_block),
            param: &mut access as *mut FileAccess<'_> as *mut c_void,
        };
        let document =
            unsafe { (self.api.load_custom_document)(&mut file_access, std::ptr::null()) };
        if document.is_null() {
            return Err(self.document_error());
        }
        let document_guard = DocumentGuard {
            handle: document,
            close: self.api.close_document,
            _file: PhantomData,
        };
        self.render_document(&document_guard, page, dpi, max_det_pixels, after_bitmap)
    }

    fn document_error(&self) -> PdfError {
        let code = unsafe { (self.api.get_last_error)() };
        // FPDF_ERR_PASSWORD == 4.
        if code == 4 {
            return PdfError::unsupported(
                "the PDF is password protected; remove the password before OCR",
            );
        }
        PdfError::unsupported(format!("cannot parse the PDF (pdfium error {code})"))
    }

    fn render_document(
        &self,
        document: &DocumentGuard<'_>,
        page: u32,
        dpi: u16,
        max_det_pixels: u64,
        after_bitmap: impl FnOnce(),
    ) -> Result<BgrImage, PdfError> {
        let page_count = unsafe { (self.api.get_page_count)(document.handle) };
        let page_index = checked_page(page, page_count)?;
        let c_page = unsafe { (self.api.load_page)(document.handle, page_index) };
        if c_page.is_null() {
            return Err(PdfError::unsupported(format!(
                "cannot load PDF page {page}"
            )));
        }
        let page_guard = PageGuard {
            handle: c_page,
            close: self.api.close_page,
            _doc: PhantomData,
        };
        self.render_loaded_page(&page_guard, dpi, max_det_pixels, after_bitmap)
    }

    fn render_loaded_page(
        &self,
        page: &PageGuard<'_>,
        dpi: u16,
        max_det_pixels: u64,
        after_bitmap: impl FnOnce(),
    ) -> Result<BgrImage, PdfError> {
        let width_points = unsafe { (self.api.get_page_width_f)(page.handle) };
        let height_points = unsafe { (self.api.get_page_height_f)(page.handle) };
        if !(width_points > 0.0) || !(height_points > 0.0) {
            return Err(PdfError::unsupported("the PDF page has no size"));
        }
        let dpi = if dpi == 0 { DEFAULT_DPI } else { dpi };
        let (width, height) = render_size(width_points, height_points, dpi, max_det_pixels);
        let bitmap = unsafe { (self.api.bitmap_create)(width as c_int, height as c_int, 0) };
        if bitmap.is_null() {
            return Err(PdfError::new(
                ErrorCode::LimitExceeded,
                format!("cannot allocate a {width}x{height} PDF page bitmap"),
            ));
        }
        let bitmap_guard = BitmapGuard {
            handle: bitmap,
            destroy: self.api.bitmap_destroy,
        };
        after_bitmap();
        // White background: transparent pixels in the page become paper white
        // instead of garbage when the alpha channel is dropped.
        let fill_ok = unsafe {
            (self.api.bitmap_fill_rect)(
                bitmap_guard.handle,
                0,
                0,
                width as c_int,
                height as c_int,
                0xFFFF_FFFF,
            )
        };
        if fill_ok == 0 {
            return Err(PdfError::new(
                ErrorCode::Internal,
                "pdfium failed to fill the page bitmap background",
            ));
        }
        unsafe {
            (self.api.render_page_bitmap)(
                bitmap_guard.handle,
                page.handle,
                0,
                0,
                width as c_int,
                height as c_int,
                0,
                RENDER_FLAGS,
            );
        }
        self.copy_bitmap(bitmap_guard.handle, width, height)
    }

    fn copy_bitmap(
        &self,
        bitmap: *mut c_void,
        width: u32,
        height: u32,
    ) -> Result<BgrImage, PdfError> {
        let stride = unsafe { (self.api.bitmap_get_stride)(bitmap) };
        let buffer = unsafe { (self.api.bitmap_get_buffer)(bitmap) };
        if buffer.is_null() || stride < 0 || (stride as usize) < width as usize * 4 {
            return Err(PdfError::new(
                ErrorCode::Internal,
                "pdfium returned an unusable bitmap",
            ));
        }
        let width = width as usize;
        let height = height as usize;
        let stride = stride as usize;
        let mut pixels = vec![0u8; width * height * 3];
        for y in 0..height {
            // SAFETY: pdfium guarantees `stride * height` readable bytes for
            // the bitmap it just filled.
            let row = unsafe {
                std::slice::from_raw_parts((buffer as *const u8).add(y * stride), width * 4)
            };
            let destination = &mut pixels[y * width * 3..(y + 1) * width * 3];
            for (x, pixel) in destination.chunks_exact_mut(3).enumerate() {
                let source = &row[x * 4..x * 4 + 3];
                pixel.copy_from_slice(source);
            }
        }
        Ok(BgrImage {
            width,
            height,
            pixels,
        })
    }
}

impl Drop for Pdfium {
    fn drop(&mut self) {
        unsafe { (self.api.destroy_library)() };
    }
}

/// Validates a 1-based page against the document and returns pdfium's 0-based
/// index. Exposed for tests so the range rules do not need a real library.
fn checked_page(page: u32, page_count: c_int) -> Result<c_int, PdfError> {
    if page_count <= 0 {
        return Err(PdfError::unsupported("the PDF has no pages"));
    }
    if page == 0 || i64::from(page) > i64::from(page_count) {
        return Err(PdfError::unsupported(format!(
            "page {page} is outside this PDF's 1-{page_count} pages"
        )));
    }
    Ok(page as c_int - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_numbers_are_one_based_and_bounded() {
        assert_eq!(checked_page(1, 3).unwrap(), 0);
        assert_eq!(checked_page(3, 3).unwrap(), 2);
        for page in [0u32, 4, 100] {
            let error = checked_page(page, 3).unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsupportedInput, "{page}");
            assert!(error.message.contains("1-3"), "{}", error.message);
        }
        assert!(checked_page(1, 0).is_err());
    }

    #[test]
    fn a4_at_150_dpi_renders_the_expected_pixel_size() {
        // 595 x 842 points is A4.
        assert_eq!(render_size(595.0, 842.0, 150, 4_194_304), (1240, 1754));
        assert_eq!(render_size(595.0, 842.0, 120, 4_194_304), (992, 1403));
    }

    #[test]
    fn the_dpi_is_clamped_to_the_supported_range() {
        assert_eq!(
            render_size(595.0, 842.0, 10, 4_194_304),
            render_size(595.0, 842.0, 72, 4_194_304)
        );
        assert_eq!(
            render_size(595.0, 842.0, 9_999, 4_194_304),
            render_size(595.0, 842.0, 300, 4_194_304)
        );
    }

    #[test]
    fn oversized_pages_are_scaled_down_within_both_caps() {
        // A0 at 300 DPI would be about 9933 x 14042 pixels (~139 MP).
        let (width, height) = render_size(2384.0, 3370.0, 300, 4_194_304);
        assert!(width <= MAX_PDF_RENDER_SIDE, "{width}");
        assert!(height <= MAX_PDF_RENDER_SIDE, "{height}");
        assert!(
            u64::from(width) * u64::from(height) <= MAX_PDF_RENDER_PIXELS,
            "{width}x{height}"
        );
        // The aspect ratio is preserved within rounding.
        let ratio = f64::from(height) / f64::from(width);
        let expected = 3370.0 / 2384.0;
        assert!((ratio - expected).abs() < 0.01, "{ratio}");
    }

    #[test]
    fn an_extreme_strip_still_stays_within_the_side_limit() {
        let (width, height) = render_size(20_000.0, 30.0, 300, 2_621_440);
        assert!(width <= MAX_PDF_RENDER_SIDE, "{width}");
        assert!(height >= 1);
        // A low-tier budget also caps the total pixels.
        let (width, height) = render_size(2384.0, 3370.0, 300, 2_621_440);
        assert!(
            u64::from(width) * u64::from(height) <= 2_621_440 * 2,
            "{width}x{height}"
        );
    }

    #[test]
    fn invalid_page_geometry_never_panics() {
        for (width, height) in [(0.0, 0.0), (f32::NAN, 10.0), (-5.0, 10.0)] {
            let (width, height) = render_size(width, height, 150, 4_194_304);
            assert!(width >= 1 && height >= 1, "{width}x{height}");
        }
    }

    #[test]
    fn the_custom_file_access_reads_seeked_blocks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("文档.pdf");
        std::fs::write(&path, b"0123456789").unwrap();
        let file = File::open(&path).unwrap();
        let mut access = FileAccess {
            file: &file,
            length: 10,
        };
        let mut buffer = [0u8; 4];
        let read = unsafe {
            get_block(
                &mut access as *mut FileAccess<'_> as *mut c_void,
                3,
                buffer.as_mut_ptr(),
                4,
            )
        };
        assert_eq!(read, 1);
        assert_eq!(&buffer, b"3456");
        // A block crossing the end is refused, as pdfium expects.
        let read = unsafe {
            get_block(
                &mut access as *mut FileAccess<'_> as *mut c_void,
                8,
                buffer.as_mut_ptr(),
                4,
            )
        };
        assert_eq!(read, 0);
        // A null parameter is a programming error, not a crash.
        let read = unsafe { get_block(std::ptr::null_mut(), 0, buffer.as_mut_ptr(), 1) };
        assert_eq!(read, 0);
    }

    #[test]
    fn short_reads_and_interrupts_are_completed_block_by_block() {
        let data = b"0123456789";
        let mut buffer = [0u8; 8];
        let mut offsets = Vec::new();
        read_exact_at_with(1, &mut buffer, |offset, chunk| {
            offsets.push(offset);
            let start = offset as usize;
            let count = (data.len() - start).min(chunk.len()).min(3);
            chunk[..count].copy_from_slice(&data[start..start + count]);
            Ok(count)
        })
        .unwrap();
        assert_eq!(&buffer, b"12345678");
        // Every call resumes where the previous short read stopped.
        assert_eq!(offsets, vec![1, 4, 7]);

        // An interrupted system call is retried, not reported as a failure.
        let mut buffer = [0u8; 4];
        let mut calls = 0;
        read_exact_at_with(0, &mut buffer, |_, chunk| {
            calls += 1;
            if calls == 1 {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "signal"));
            }
            chunk.fill(b'x');
            Ok(chunk.len())
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(buffer, [b'x'; 4]);
    }

    #[test]
    fn a_premature_end_of_file_is_an_error_not_a_short_block() {
        let data = b"01";
        let mut buffer = [0u8; 4];
        let error = read_exact_at_with(0, &mut buffer, |offset, chunk| {
            let start = offset as usize;
            if start >= data.len() {
                return Ok(0);
            }
            let count = (data.len() - start).min(chunk.len());
            chunk[..count].copy_from_slice(&data[start..start + count]);
            Ok(count)
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_render_snapshot_can_be_deleted_while_open() {
        use std::io::Read;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshot.pdf");
        std::fs::write(&path, b"%PDF-1.7\n0123456789").unwrap();
        let mut file = open_snapshot(&path).unwrap();
        // The host owns the temporary path and may unlink it as soon as the
        // request is cancelled; an open handle must not block that.
        std::fs::remove_file(&path).unwrap();
        assert!(!path.exists());
        let mut buffer = [0u8; 4];
        file.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"%PDF");
    }

    #[test]
    fn a_missing_library_reports_a_clear_unavailable_error() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join(library_file_name());
        let error = resolve_library(Some(&missing), Some(directory.path())).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(
            error.message.contains(library_file_name()),
            "{}",
            error.message
        );
        // The runtime directory is searched when no explicit path is given.
        std::fs::write(&missing, b"not a library").unwrap();
        assert_eq!(
            search_library(None, Some(directory.path())).unwrap(),
            missing
        );
    }

    #[test]
    fn a_non_library_file_fails_to_load_without_panicking() {
        let directory = tempfile::tempdir().unwrap();
        let fake = directory.path().join(library_file_name());
        std::fs::write(&fake, b"not a pdfium").unwrap();
        let error = match Pdfium::load_verified_path(&fake) {
            Ok(_) => panic!("a non-library file must not load"),
            Err(error) => error,
        };
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains("cannot load"), "{}", error.message);
    }

    #[test]
    fn render_size_enforces_exact_integer_pixel_budget_after_rounding() {
        // 2290 x 2290 = 5_244_100 > 5_242_880 (2 * 2_621_440).
        let (w, h) = render_size(2290.0, 2290.0, 72, 2_621_440);
        assert!(u64::from(w) * u64::from(h) <= 5_242_880, "{w}x{h}");
        assert!(w <= MAX_PDF_RENDER_SIDE && h <= MAX_PDF_RENDER_SIDE);

        // Transpose cases (wide vs tall).
        let (w1, h1) = render_size(3000.0, 2000.0, 72, 2_621_440);
        let (w2, h2) = render_size(2000.0, 3000.0, 72, 2_621_440);
        assert!(u64::from(w1) * u64::from(h1) <= 5_242_880, "{w1}x{h1}");
        assert!(u64::from(w2) * u64::from(h2) <= 5_242_880, "{w2}x{h2}");
        assert_eq!((w1, h1), (h2, w2));

        // Thin extreme rectangles stay within side cap and pixel budget.
        let (tw, th) = render_size(50_000.0, 2.0, 300, 2_621_440);
        assert!(tw <= MAX_PDF_RENDER_SIDE && th >= 1);
        assert!(u64::from(tw) * u64::from(th) <= 5_242_880);
    }

    #[test]
    fn unsupported_target_fails_closed_before_loader_runs() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join(library_file_name());
        std::fs::write(&fake, b"stub").unwrap();
        let mut loader_calls = 0usize;
        let err = Pdfium::load_with_pin(None, Some(&fake), Some(dir.path()), |_| {
            loader_calls += 1;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);
        assert_eq!(loader_calls, 0);
    }

    fn build_tgz(members: &[(&str, &[u8])]) -> Vec<u8> {
        use flate2::{write::GzEncoder, Compression};
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            for (path, data) in members {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, *path, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        encoder.finish().unwrap()
    }

    #[test]
    fn archive_proof_verifies_member_and_rejects_corrupt_different_or_duplicate() {
        let lib_bytes = b"synthetic-pdfium-binary-v1";
        let tgz = build_tgz(&[("bin/pdfium.dll", lib_bytes)]);
        let tgz_sha: &'static str = Box::leak(sha256_hex(&tgz).into_boxed_str());
        let pin = PinnedArtifact {
            target: "test",
            tag: "chromium/test",
            archive_name: "pdfium-test.tgz",
            archive_sha256: tgz_sha,
            library_name: "pdfium.dll",
        };

        // Valid pair succeeds.
        let dir = tempfile::tempdir().unwrap();
        let dll = dir.path().join("pdfium.dll");
        let archive = dir.path().join("pdfium-test.tgz");
        std::fs::write(&dll, lib_bytes).unwrap();
        std::fs::write(&archive, &tgz).unwrap();
        verify_library_against_pin(&dll, pin).unwrap();

        // Different library bytes fail.
        std::fs::write(&dll, b"tampered-binary").unwrap();
        let err = verify_library_against_pin(&dll, pin).unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);
        assert!(err.message.contains("does not match"), "{}", err.message);
        std::fs::write(&dll, lib_bytes).unwrap();

        // Corrupt archive fails SHA check before parsing.
        std::fs::write(&archive, b"corrupt-tgz").unwrap();
        let err = verify_library_against_pin(&dll, pin).unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);
        assert!(err.message.contains("SHA-256 mismatch"), "{}", err.message);

        // Duplicate library member in archive fails even when archive SHA matches.
        let dup_tgz = build_tgz(&[("bin/pdfium.dll", lib_bytes), ("lib/pdfium.dll", lib_bytes)]);
        let dup_sha: &'static str = Box::leak(sha256_hex(&dup_tgz).into_boxed_str());
        let dup_pin = PinnedArtifact {
            archive_sha256: dup_sha,
            ..pin
        };
        std::fs::write(&archive, &dup_tgz).unwrap();
        let err = verify_library_against_pin(&dll, dup_pin).unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);
        assert!(err.message.contains("duplicate"), "{}", err.message);
    }

    fn compile_abi_shim(out_dir: &Path, extra_args: &[&str]) -> PathBuf {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("pdfium_shim.rs");
        let ext = if cfg!(windows) {
            "dll"
        } else if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let out = out_dir.join(format!("pdfium_shim.{ext}"));
        let status = std::process::Command::new("rustc")
            .arg("--edition=2021")
            .arg("--crate-type=cdylib")
            .arg(&src)
            .arg("-o")
            .arg(&out)
            .args(extra_args)
            .status()
            .expect("invoke rustc for ABI shim");
        assert!(status.success(), "rustc failed building pdfium_shim");
        out
    }

    fn take_shim_log(pdfium: &Pdfium) -> Vec<String> {
        type TakeLog = unsafe extern "C" fn(*mut u8, usize) -> usize;
        let func: libloading::Symbol<'_, TakeLog> =
            unsafe { pdfium._library.get(b"shim_take_global_log\0") }.unwrap();
        let mut buf = vec![0u8; 8192];
        let n = unsafe { func(buf.as_mut_ptr(), buf.len()) };
        String::from_utf8_lossy(&buf[..n])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn abi_shim_verifies_unicode_callbacks_stride_bgr_fill_failure_nulls_and_unwind() {
        let dir = tempfile::tempdir().unwrap();
        let shim_path = compile_abi_shim(dir.path(), &[]);

        // Production loader must reject the unpinned shim.
        let prod_err = match Pdfium::load(Some(&shim_path), Some(dir.path())) {
            Ok(_) => panic!("production loader must reject unpinned shim"),
            Err(err) => err,
        };
        assert_eq!(prod_err.code, ErrorCode::Unavailable);

        // Load through private verified loader and exercise full render path.
        let pdfium = Pdfium::load_verified_path(&shim_path).expect("load ABI shim");
        let log_after_init = take_shim_log(&pdfium);
        assert_eq!(log_after_init, vec!["init_library"]);

        // 1. Happy path: Unicode path, 1-based page 2 -> 0-based 1, padded stride, BGR copy.
        let unicode_pdf = dir.path().join("河南省测试文档.pdf");
        std::fs::write(&unicode_pdf, b"%SHIM-PDF\nmode=ok\npages=3\nwidth_pt=12\nheight_pt=8\n")
            .unwrap();
        let bgr = pdfium.render_page(&unicode_pdf, 2, 72, 4_194_304).unwrap();
        assert_eq!((bgr.width, bgr.height), (12, 8));
        // Pixel (0,0) for page_index=1: B=0x10, G=0x20, R=0x31
        assert_eq!(&bgr.pixels[0..3], &[0x10, 0x20, 0x31]);
        // Pixel (3,2) for page_index=1: B=0x13, G=0x22, R=0x31
        let idx = (2 * 12 + 3) * 3;
        assert_eq!(&bgr.pixels[idx..idx + 3], &[0x13, 0x22, 0x31]);
        let log = take_shim_log(&pdfium);
        assert!(log.iter().any(|l| l == "load_page:1"), "{log:?}");
        assert!(
            log.iter().any(|l| l == "fill_rect:0,0,12,8,color=0xffffffff"),
            "{log:?}"
        );
        assert!(log.iter().any(|l| l == "render_page:1:12x8"), "{log:?}");
        let destroy_pos = log.iter().position(|l| l == "bitmap_destroy").unwrap();
        let close_page_pos = log.iter().position(|l| l == "close_page:1").unwrap();
        let close_doc_pos = log.iter().position(|l| l == "close_document").unwrap();
        assert!(destroy_pos < close_page_pos && close_page_pos < close_doc_pos, "{log:?}");

        // 2. Fill failure (sentinel width_pt=19): zero render calls, exact cleanup order.
        let fill_fail_pdf = dir.path().join("fill-fail.pdf");
        std::fs::write(
            &fill_fail_pdf,
            b"%SHIM-PDF\nmode=ok\npages=2\nwidth_pt=19\nheight_pt=8\n",
        )
        .unwrap();
        let err = pdfium.render_page(&fill_fail_pdf, 1, 72, 4_194_304).unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        let log = take_shim_log(&pdfium);
        assert!(!log.iter().any(|l| l.starts_with("render_page:")), "{log:?}");
        let destroy_pos = log.iter().position(|l| l == "bitmap_destroy").unwrap();
        let close_page_pos = log.iter().position(|l| l == "close_page:0").unwrap();
        let close_doc_pos = log.iter().position(|l| l == "close_document").unwrap();
        assert!(destroy_pos < close_page_pos && close_page_pos < close_doc_pos, "{log:?}");

        // 3. Null page: document closed, no close_page.
        let null_page_pdf = dir.path().join("null-page.pdf");
        std::fs::write(&null_page_pdf, b"%SHIM-PDF\nmode=null_page\npages=2\n").unwrap();
        let err = pdfium.render_page(&null_page_pdf, 1, 72, 4_194_304).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedInput);
        let log = take_shim_log(&pdfium);
        assert!(!log.iter().any(|l| l.starts_with("close_page:")), "{log:?}");
        assert!(log.iter().any(|l| l == "close_document"), "{log:?}");

        // 4. Null bitmap (sentinel width_pt=17): page and doc closed, no bitmap_destroy.
        let null_bm_pdf = dir.path().join("null-bm.pdf");
        std::fs::write(
            &null_bm_pdf,
            b"%SHIM-PDF\nmode=ok\npages=2\nwidth_pt=17\nheight_pt=8\n",
        )
        .unwrap();
        let err = pdfium.render_page(&null_bm_pdf, 1, 72, 4_194_304).unwrap_err();
        assert_eq!(err.code, ErrorCode::LimitExceeded);
        let log = take_shim_log(&pdfium);
        assert!(!log.iter().any(|l| l == "bitmap_destroy"), "{log:?}");
        let close_page_pos = log.iter().position(|l| l == "close_page:0").unwrap();
        let close_doc_pos = log.iter().position(|l| l == "close_document").unwrap();
        assert!(close_page_pos < close_doc_pos, "{log:?}");

        // 5. Rust-side unwind after bitmap acquisition drops bitmap -> page -> doc.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pdfium.render_page_with_hook(&unicode_pdf, 1, 72, 4_194_304, || {
                panic!("simulated rust unwind after bitmap creation");
            });
        }));
        assert!(unwound.is_err());
        let log = take_shim_log(&pdfium);
        let destroy_pos = log.iter().position(|l| l == "bitmap_destroy").unwrap();
        let close_page_pos = log.iter().position(|l| l == "close_page:0").unwrap();
        let close_doc_pos = log.iter().position(|l| l == "close_document").unwrap();
        assert!(destroy_pos < close_page_pos && close_page_pos < close_doc_pos, "{log:?}");

        // 6. Missing required export fails before FPDF_InitLibrary runs.
        let missing_dir = tempfile::tempdir().unwrap();
        let missing_shim = compile_abi_shim(missing_dir.path(), &["--cfg", "omit_fill_rect"]);
        let err = match Pdfium::load_verified_path(&missing_shim) {
            Ok(_) => panic!("missing export must fail"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::Unavailable);
        assert!(err.message.contains("FPDFBitmap_FillRect"), "{}", err.message);
    }
}
