//! Standalone std-only C ABI test shim matching pinned PDFium `chromium/8179`.
//!
//! Compiled at test time via `rustc --edition=2021 --crate-type=cdylib` into a
//! per-test temporary directory. Never shipped in production builds.

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::raw::{c_char, c_int, c_ulong};
use std::sync::Mutex;

#[repr(C)]
pub struct FpdfFileAccess {
    pub file_len: c_ulong,
    pub get_block: Option<unsafe extern "C" fn(*mut c_void, c_ulong, *mut u8, c_ulong) -> c_int>,
    pub param: *mut c_void,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ok,
    FillFail,
    NullPage,
    NullBitmap,
}

struct DocState {
    mode: Mode,
    log_path: Option<String>,
    page_count: c_int,
    width_pt: f32,
    height_pt: f32,
}

struct PageState {
    doc: *mut DocState,
    page_index: c_int,
}

struct BitmapState {
    doc: *mut DocState,
    width: usize,
    height: usize,
    stride: usize,
    buffer: Vec<u8>,
}

static LAST_ERROR: Mutex<c_ulong> = Mutex::new(0);
static GLOBAL_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn record(log_path: Option<&str>, entry: &str) {
    if let Ok(mut g) = GLOBAL_LOG.lock() {
        g.push(entry.to_owned());
    }
    if let Some(path) = log_path {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{entry}");
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_InitLibrary() {
    record(None, "init_library");
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_DestroyLibrary() {
    record(None, "destroy_library");
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_GetLastError() -> c_ulong {
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner())
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_LoadCustomDocument(
    file_access: *mut FpdfFileAccess,
    _password: *const c_char,
) -> *mut c_void {
    if file_access.is_null() {
        return std::ptr::null_mut();
    }
    let access = &*file_access;
    let Some(get_block) = access.get_block else {
        return std::ptr::null_mut();
    };
    let len = access.file_len as usize;
    if len < 8 {
        return std::ptr::null_mut();
    }
    // Exercise non-zero offset reads through m_GetBlock as real PDFium does.
    let mut head = [0u8; 4];
    if get_block(access.param, 0, head.as_mut_ptr(), 4) == 0 {
        return std::ptr::null_mut();
    }
    let rest_len = len - 4;
    let mut rest = vec![0u8; rest_len];
    if get_block(access.param, 4, rest.as_mut_ptr(), rest_len as c_ulong) == 0 {
        return std::ptr::null_mut();
    }
    let mut all = Vec::with_capacity(len);
    all.extend_from_slice(&head);
    all.extend_from_slice(&rest);
    let text = String::from_utf8_lossy(&all);
    if !text.starts_with("%SHIM-PDF\n") {
        *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = 3;
        return std::ptr::null_mut();
    }
    let mut mode = Mode::Ok;
    let mut log_path = None;
    let mut page_count = 3;
    let mut width_pt = 72.0_f32;
    let mut height_pt = 72.0_f32;
    for line in text.lines().skip(1) {
        if let Some(v) = line.strip_prefix("mode=") {
            mode = match v.trim() {
                "fill_fail" => Mode::FillFail,
                "null_page" => Mode::NullPage,
                "null_bitmap" => Mode::NullBitmap,
                _ => Mode::Ok,
            };
        } else if let Some(v) = line.strip_prefix("log=") {
            log_path = Some(v.trim().to_owned());
        } else if let Some(v) = line.strip_prefix("pages=") {
            if let Ok(n) = v.trim().parse::<c_int>() {
                page_count = n;
            }
        } else if let Some(v) = line.strip_prefix("width_pt=") {
            if let Ok(n) = v.trim().parse::<f32>() {
                width_pt = n;
            }
        } else if let Some(v) = line.strip_prefix("height_pt=") {
            if let Ok(n) = v.trim().parse::<f32>() {
                height_pt = n;
            }
        }
    }
    record(log_path.as_deref(), &format!("load_doc:len={len}"));
    let doc = Box::new(DocState {
        mode,
        log_path,
        page_count,
        width_pt,
        height_pt,
    });
    Box::into_raw(doc) as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_CloseDocument(document: *mut c_void) {
    if document.is_null() {
        return;
    }
    let doc = Box::from_raw(document as *mut DocState);
    record(doc.log_path.as_deref(), "close_document");
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_GetPageCount(document: *mut c_void) -> c_int {
    if document.is_null() {
        return 0;
    }
    let doc = &*(document as *const DocState);
    record(doc.log_path.as_deref(), &format!("get_page_count:{}", doc.page_count));
    doc.page_count
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_LoadPage(document: *mut c_void, page_index: c_int) -> *mut c_void {
    if document.is_null() {
        return std::ptr::null_mut();
    }
    let doc = &*(document as *const DocState);
    record(doc.log_path.as_deref(), &format!("load_page:{page_index}"));
    if doc.mode == Mode::NullPage {
        return std::ptr::null_mut();
    }
    let page = Box::new(PageState {
        doc: document as *mut DocState,
        page_index,
    });
    Box::into_raw(page) as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_ClosePage(page: *mut c_void) {
    if page.is_null() {
        return;
    }
    let page = Box::from_raw(page as *mut PageState);
    let doc = &*page.doc;
    record(doc.log_path.as_deref(), &format!("close_page:{}", page.page_index));
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_GetPageWidthF(page: *mut c_void) -> f32 {
    let page = &*(page as *const PageState);
    let doc = &*page.doc;
    doc.width_pt
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_GetPageHeightF(page: *mut c_void) -> f32 {
    let page = &*(page as *const PageState);
    let doc = &*page.doc;
    doc.height_pt
}

#[no_mangle]
pub unsafe extern "C" fn FPDFBitmap_Create(
    width: c_int,
    height: c_int,
    _alpha: c_int,
) -> *mut c_void {
    // When width/height are small test markers, encode mode via negative or
    // retrieve via page? We don't have doc handle in Create, so record on
    // FillRect/Destroy unless width == 17 (marker for NullBitmap test).
    if width <= 0 || height <= 0 || width == 17 {
        return std::ptr::null_mut();
    }
    let w = width as usize;
    let h = height as usize;
    // Deliberately add 16-byte row padding to verify stride handling.
    let stride = w * 4 + 16;
    let buffer = vec![0xAAu8; stride * h];
    let bitmap = Box::new(BitmapState {
        doc: std::ptr::null_mut(),
        width: w,
        height: h,
        stride,
        buffer,
    });
    Box::into_raw(bitmap) as *mut c_void
}

#[cfg(not(omit_fill_rect))]
#[no_mangle]
pub unsafe extern "C" fn FPDFBitmap_FillRect(
    bitmap: *mut c_void,
    left: c_int,
    top: c_int,
    width: c_int,
    height: c_int,
    color: c_ulong,
) -> c_int {
    if bitmap.is_null() {
        return 0;
    }
    let bm = &mut *(bitmap as *mut BitmapState);
    // Sentinel width 19 triggers fill failure to test cleanup without render.
    if bm.width == 19 {
        record(None, &format!("fill_rect:fail:color={color:#010x}"));
        return 0;
    }
    record(
        None,
        &format!("fill_rect:{left},{top},{width},{height},color={color:#010x}"),
    );
    let b = (color & 0xFF) as u8;
    let g = ((color >> 8) & 0xFF) as u8;
    let r = ((color >> 16) & 0xFF) as u8;
    let a = ((color >> 24) & 0xFF) as u8;
    for y in 0..bm.height {
        for x in 0..bm.width {
            let off = y * bm.stride + x * 4;
            bm.buffer[off] = b;
            bm.buffer[off + 1] = g;
            bm.buffer[off + 2] = r;
            bm.buffer[off + 3] = a;
        }
    }
    1
}

#[no_mangle]
pub unsafe extern "C" fn FPDF_RenderPageBitmap(
    bitmap: *mut c_void,
    page: *mut c_void,
    _start_x: c_int,
    _start_y: c_int,
    size_x: c_int,
    size_y: c_int,
    _rotate: c_int,
    _flags: c_int,
) {
    let bm = &mut *(bitmap as *mut BitmapState);
    let page = &*(page as *const PageState);
    let doc = &*page.doc;
    bm.doc = page.doc;
    record(
        doc.log_path.as_deref(),
        &format!("render_page:{}:{}x{}", page.page_index, size_x, size_y),
    );
    // Paint deterministic BGRX pattern: B=0x11, G=0x22, R=0x33, X=0xFF for (0,0),
    // and (x + y) derived values elsewhere so stride & BGR copy are verified.
    for y in 0..bm.height {
        for x in 0..bm.width {
            let off = y * bm.stride + x * 4;
            bm.buffer[off] = (0x10u8).wrapping_add((x & 0x0F) as u8);
            bm.buffer[off + 1] = (0x20u8).wrapping_add((y & 0x0F) as u8);
            bm.buffer[off + 2] = (0x30u8).wrapping_add((page.page_index as u8) & 0x0F);
            bm.buffer[off + 3] = 0xFF;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn FPDFBitmap_GetBuffer(bitmap: *mut c_void) -> *mut c_void {
    let bm = &mut *(bitmap as *mut BitmapState);
    bm.buffer.as_mut_ptr() as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn FPDFBitmap_GetStride(bitmap: *mut c_void) -> c_int {
    let bm = &*(bitmap as *const BitmapState);
    bm.stride as c_int
}

#[no_mangle]
pub unsafe extern "C" fn FPDFBitmap_Destroy(bitmap: *mut c_void) {
    if bitmap.is_null() {
        return;
    }
    let bm = Box::from_raw(bitmap as *mut BitmapState);
    let log_path = if !bm.doc.is_null() {
        (*bm.doc).log_path.as_deref()
    } else {
        None
    };
    record(log_path, "bitmap_destroy");
}

#[no_mangle]
pub unsafe extern "C" fn shim_take_global_log(buffer: *mut u8, capacity: usize) -> usize {
    let joined = {
        let mut g = GLOBAL_LOG.lock().unwrap_or_else(|e| e.into_inner());
        let out = g.join("\n");
        g.clear();
        out
    };
    let bytes = joined.as_bytes();
    let n = bytes.len().min(capacity);
    if !buffer.is_null() && n > 0 {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, n);
    }
    n
}
