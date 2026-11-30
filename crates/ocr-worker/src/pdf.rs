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
use std::io;
use std::os::raw::{c_char, c_int, c_ulong};
use std::path::{Path, PathBuf};

use deepseek_code_ocr_protocol::ErrorCode;
use libloading::Library;

use crate::image_input::BgrImage;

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

    fn unavailable(message: impl Into<String>) -> Self {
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
    let pixel_cap = max_det_pixels
        .saturating_mul(2)
        .clamp(1_048_576, MAX_PDF_RENDER_PIXELS) as f64;
    let pixels = width * height;
    if pixels > pixel_cap {
        let scale = (pixel_cap / pixels).sqrt();
        width *= scale;
        height *= scale;
    }
    (
        (width.round().max(1.0) as u32).max(1),
        (height.round().max(1.0) as u32).max(1),
    )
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
type BitmapFillRect = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, c_ulong);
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

/// An initialized pdfium library. Dropping it calls `FPDF_DestroyLibrary`.
pub struct Pdfium {
    api: Api,
    // Function pointers stay valid only while the library is loaded.
    _library: Library,
}

impl Pdfium {
    /// Loads and initializes pdfium once. `explicit` is the `--pdfium-dll`
    /// argument; the environment and the two default directories are searched
    /// when it is absent.
    pub fn load(explicit: Option<&Path>, runtime_dir: Option<&Path>) -> Result<Self, PdfError> {
        let path = resolve_library(explicit, runtime_dir)?;
        // SAFETY: loading an arbitrary user-supplied DLL is the documented
        // opt-in for PDF support; it is never loaded for image OCR.
        let library = unsafe { Library::new(&path) }.map_err(|error| {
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
        let result = self.render_document(document, page, dpi, max_det_pixels);
        // Close the document before returning so a cancelled request never
        // leaves the user's PDF locked.
        unsafe { (self.api.close_document)(document) };
        result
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
        document: *mut c_void,
        page: u32,
        dpi: u16,
        max_det_pixels: u64,
    ) -> Result<BgrImage, PdfError> {
        let page_count = unsafe { (self.api.get_page_count)(document) };
        let page_index = checked_page(page, page_count)?;
        let c_page = unsafe { (self.api.load_page)(document, page_index) };
        if c_page.is_null() {
            return Err(PdfError::unsupported(format!(
                "cannot load PDF page {page}"
            )));
        }
        let rendered = self.render_loaded_page(c_page, dpi, max_det_pixels);
        unsafe { (self.api.close_page)(c_page) };
        rendered
    }

    fn render_loaded_page(
        &self,
        page: *mut c_void,
        dpi: u16,
        max_det_pixels: u64,
    ) -> Result<BgrImage, PdfError> {
        let width_points = unsafe { (self.api.get_page_width_f)(page) };
        let height_points = unsafe { (self.api.get_page_height_f)(page) };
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
        // White background: transparent pixels in the page become paper white
        // instead of garbage when the alpha channel is dropped.
        unsafe {
            (self.api.bitmap_fill_rect)(bitmap, 0, 0, width as c_int, height as c_int, 0xFFFF_FFFF);
        }
        unsafe {
            (self.api.render_page_bitmap)(
                bitmap,
                page,
                0,
                0,
                width as c_int,
                height as c_int,
                0,
                RENDER_FLAGS,
            );
        }
        let copied = self.copy_bitmap(bitmap, width, height);
        unsafe { (self.api.bitmap_destroy)(bitmap) };
        copied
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
        let error = match Pdfium::load(Some(&fake), Some(directory.path())) {
            Ok(_) => panic!("a non-library file must not load"),
            Err(error) => error,
        };
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains("cannot load"), "{}", error.message);
    }
}
