//! Pure Rust Windows Computer Use backend using Win32, COM IUIAutomation,
//! PrintWindow(PW_RENDERFULLCONTENT), and UIPI integrity checks.

use crate::contract::{
    encode_bgra_to_png, parse_key_chord, render_ax_tree, sha256_hex, validate_png_dimensions,
    ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult,
    DesktopCloseOutcome, DesktopInfo, DragRequest, ElementIdentity, ElementNode, LaunchedProcess,
    MouseButton, ObserveRequest, PlatformBackend, PressKeyRequest, Rect, ScreenshotPayload,
    ScrollDirection, ScrollRequest, SecondaryActionRequest, SetValueRequest, TypeTextRequest,
    WindowSummary,
};
use crate::platform::windows_desktop::IsolatedDesktop;
use async_trait::async_trait;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use windows::core::{BSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, ScreenToClient,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::{
    SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement, ScrollAmount_NoAmount,
    UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_ScrollPatternId,
    UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardState, MapVirtualKeyW, SetKeyboardState, MAPVK_VK_TO_VSC, VK_BACK, VK_CAPITAL,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F2,
    VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_OEM_1, VK_OEM_2, VK_OEM_3,
    VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD,
    VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPointEx, EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindow,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, PostMessageW, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, GW_OWNER,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_CHAR,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

const PW_RENDERFULLCONTENT_FLAG: u32 = 0x0000_0002;
const WHEEL_DELTA: i32 = 120;
const MK_LBUTTON_FLAG: usize = 0x0001;
const MK_RBUTTON_FLAG: usize = 0x0002;
const MK_MBUTTON_FLAG: usize = 0x0010;

pub struct WindowsBackend {
    desktop: tokio::sync::Mutex<Option<Arc<IsolatedDesktop>>>,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            desktop: tokio::sync::Mutex::new(None),
        }
    }

    async fn run_on_desktop<F, T>(&self, f: F) -> CuaResult<T>
    where
        F: FnOnce() -> CuaResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let isolated = self.desktop.lock().await.clone();
        if let Some(desk) = isolated {
            desk.run(f).await
        } else {
            tokio::task::spawn_blocking(f)
                .await
                .map_err(|e| CuaError::Platform(format!("windows backend task failed: {e}")))?
        }
    }
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn enter() -> CuaResult<Self> {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_ok() {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr.0 == -2147417850i32 {
                // RPC_E_CHANGED_MODE: COM already initialized on this thread in STA.
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(CuaError::Platform(format!(
                    "CoInitializeEx failed: 0x{:08x}",
                    hr.0 as u32
                )))
            }
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[derive(Debug, Clone)]
struct RawWindow {
    hwnd: isize,
    pid: u32,
    process_name: String,
    title: String,
    bounds: Rect,
    focused: bool,
}

fn ensure_dpi_awareness() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn virtual_screen_rect() -> Rect {
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

fn process_name_for_pid(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return format!("pid:{pid}");
        };
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return format!("pid:{pid}");
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        std::path::Path::new(&full)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&full)
            .to_string()
    }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked: u32 = 0;
        let ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
        .is_ok();
        ok && cloaked != 0
    }
}

fn enumerate_capturable_windows() -> Vec<RawWindow> {
    ensure_dpi_awareness();
    let vscreen = virtual_screen_rect();
    let fg = unsafe { GetForegroundWindow() };

    struct Ctx {
        vscreen: Rect,
        fg: HWND,
        out: Vec<RawWindow>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if !owner.0.is_null() {
                return BOOL(1);
            }
        }
        if is_window_cloaked(hwnd) {
            return BOOL(1);
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return BOOL(1);
        }
        let bounds = Rect {
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
        };
        if !bounds.meets_screenshot_threshold() || !rects_intersect(bounds, ctx.vscreen) {
            return BOOL(1);
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return BOOL(1);
        }
        let title = window_text(hwnd);
        let process_name = process_name_for_pid(pid);
        ctx.out.push(RawWindow {
            hwnd: hwnd.0 as isize,
            pid,
            process_name,
            title,
            bounds,
            focused: hwnd == ctx.fg,
        });
        BOOL(1)
    }

    let mut ctx = Ctx {
        vscreen,
        fg,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

fn parse_window_id(id: &str) -> Option<isize> {
    let trimmed = id.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        isize::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<isize>().ok()
    }
}

fn resolve_target_window(app: &str, window_id: Option<&str>) -> CuaResult<RawWindow> {
    let windows = enumerate_capturable_windows();
    if let Some(wid) = window_id {
        let hwnd_val = parse_window_id(wid)
            .ok_or_else(|| CuaError::InvalidArgument(format!("invalid window_id '{wid}'")))?;
        return windows
            .into_iter()
            .find(|w| w.hwnd == hwnd_val)
            .ok_or_else(|| CuaError::NotFound(format!("window_id '{wid}' not found or not visible")));
    }

    let query = app.trim();
    if let Ok(pid) = query.parse::<u32>() {
        return windows
            .into_iter()
            .find(|w| w.pid == pid)
            .ok_or_else(|| CuaError::NotFound(format!("no visible window for PID {pid}")));
    }

    let q_lower = query.to_ascii_lowercase();
    let q_stem = q_lower.strip_suffix(".exe").unwrap_or(&q_lower);

    // 1. Exact process name match
    if let Some(w) = windows
        .iter()
        .find(|w| w.process_name.to_ascii_lowercase() == q_stem)
    {
        return Ok(w.clone());
    }
    // 2. Exact window title match
    if let Some(w) = windows
        .iter()
        .find(|w| w.title.to_ascii_lowercase() == q_lower)
    {
        return Ok(w.clone());
    }
    // 3. Process name substring match
    if let Some(w) = windows
        .iter()
        .find(|w| w.process_name.to_ascii_lowercase().contains(q_stem))
    {
        return Ok(w.clone());
    }
    // 4. Title substring match
    if let Some(w) = windows
        .iter()
        .find(|w| w.title.to_ascii_lowercase().contains(&q_lower))
    {
        return Ok(w.clone());
    }

    Err(CuaError::NotFound(format!(
        "no visible capturable window matching '{app}'"
    )))
}

fn process_integrity_level(handle: HANDLE) -> Option<u32> {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(handle, TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let tml = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = tml.Label.Sid;
        let count_ptr = GetSidSubAuthorityCount(sid);
        if count_ptr.is_null() || *count_ptr == 0 {
            return None;
        }
        let last = (*count_ptr - 1) as u32;
        let rid_ptr = GetSidSubAuthority(sid, last);
        if rid_ptr.is_null() {
            None
        } else {
            Some(*rid_ptr)
        }
    }
}

fn check_uipi_integrity(target_pid: u32) -> CuaResult<()> {
    unsafe {
        let current_level = process_integrity_level(GetCurrentProcess()).ok_or_else(|| {
            CuaError::PermissionDenied("unable to read current process integrity level".into())
        })?;
        let target_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, target_pid)
            .map_err(|_| {
                CuaError::PermissionDenied(format!(
                    "cannot inspect integrity level of PID {target_pid} (likely elevated/UIPI-protected)"
                ))
            })?;
        let target_level = process_integrity_level(target_handle);
        let _ = CloseHandle(target_handle);
        match target_level {
            Some(level) if level <= current_level => Ok(()),
            Some(level) => Err(CuaError::PermissionDenied(format!(
                "UIPI blocked: target PID {target_pid} integrity level (0x{level:x}) exceeds current process (0x{current_level:x})"
            ))),
            None => Err(CuaError::PermissionDenied(format!(
                "UIPI blocked: unable to read integrity level for PID {target_pid}"
            ))),
        }
    }
}

fn capture_window_png(hwnd_raw: isize) -> CuaResult<ScreenshotPayload> {
    ensure_dpi_awareness();
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_window_cloaked(hwnd) {
            return Err(CuaError::Platform(
                "target window is hidden, minimized, or cloaked".into(),
            ));
        }
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r)
            .map_err(|e| CuaError::Platform(format!("GetWindowRect failed: {e}")))?;
        let width = r.right - r.left;
        let height = r.bottom - r.top;
        let rect = Rect {
            x: r.left,
            y: r.top,
            width,
            height,
        };
        if !rect.meets_screenshot_threshold() {
            return Err(CuaError::Platform(format!(
                "window dimensions {width}x{height} below capture threshold"
            )));
        }

        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
            return Err(CuaError::Platform("CreateCompatibleDC failed".into()));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .map_err(|e| {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
                CuaError::Platform(format!("CreateDIBSection failed: {e}"))
            })?;

        let old = SelectObject(mem_dc, bitmap);
        let printed = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT_FLAG))
            .as_bool();

        let png_res = if printed && !bits_ptr.is_null() {
            let byte_len = (width as usize) * (height as usize) * 4;
            let bgra = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
            encode_bgra_to_png(width as u32, height as u32, bgra)
        } else {
            Err(CuaError::Platform(
                "PrintWindow(PW_RENDERFULLCONTENT) failed for target window".into(),
            ))
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

        let png_bytes = png_res?;
        let (pw, ph) = validate_png_dimensions(&png_bytes)?;
        Ok(ScreenshotPayload {
            png_bytes,
            width: pw,
            height: ph,
            mime_type: "image/png".to_string(),
        })
    }
}

fn control_type_name(id: i32) -> &'static str {
    match id {
        50000 => "button",
        50001 => "calendar",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "hyperlink",
        50006 => "image",
        50007 => "listitem",
        50008 => "list",
        50009 => "menu",
        50010 => "menubar",
        50011 => "menuitem",
        50012 => "progressbar",
        50013 => "radiobutton",
        50014 => "scrollbar",
        50015 => "slider",
        50016 => "spinner",
        50017 => "statusbar",
        50018 => "tab",
        50019 => "tabitem",
        50020 => "text",
        50021 => "toolbar",
        50022 => "tooltip",
        50023 => "tree",
        50024 => "treeitem",
        50025 => "custom",
        50026 => "group",
        50027 => "thumb",
        50028 => "datagrid",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "headeritem",
        50036 => "table",
        50037 => "titlebar",
        50038 => "separator",
        _ => "element",
    }
}

fn runtime_id_string(elem: &IUIAutomationElement) -> String {
    unsafe {
        let Ok(psa) = elem.GetRuntimeId() else {
            return String::new();
        };
        if psa.is_null() {
            return String::new();
        }
        let mut parts = Vec::new();
        if let (Ok(lb), Ok(ub)) = (SafeArrayGetLBound(psa, 1), SafeArrayGetUBound(psa, 1)) {
            for idx in lb..=ub {
                let mut val: i32 = 0;
                if SafeArrayGetElement(psa, &idx, &mut val as *mut i32 as *mut c_void).is_ok() {
                    parts.push(val.to_string());
                }
            }
        }
        let _ = SafeArrayDestroy(psa);
        parts.join(".")
    }
}

fn element_actions(elem: &IUIAutomationElement) -> Vec<String> {
    let mut actions = Vec::new();
    unsafe {
        if elem.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).is_ok() {
            actions.push("Invoke".to_string());
        }
        if elem.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).is_ok() {
            actions.push("Toggle".to_string());
        }
        if elem
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .is_ok()
        {
            actions.push("Select".to_string());
        }
        if elem
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
            .is_ok()
        {
            actions.push("Expand".to_string());
            actions.push("Collapse".to_string());
        }
        if elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).is_ok() {
            actions.push("SetValue".to_string());
        }
        if elem.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId).is_ok() {
            actions.push("Scroll".to_string());
        }
    }
    actions
}

fn walk_uia_tree(
    hwnd_raw: isize,
    win_bounds: Rect,
    max_nodes: usize,
    max_depth: usize,
) -> CuaResult<(Vec<ElementNode>, bool)> {
    let _com = ComGuard::enter()?;
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| CuaError::Platform(format!("CoCreateInstance(CUIAutomation) failed: {e}")))?;
        let root = uia
            .ElementFromHandle(HWND(hwnd_raw as *mut c_void))
            .map_err(|e| CuaError::Platform(format!("ElementFromHandle failed: {e}")))?;
        let walker: IUIAutomationTreeWalker = uia
            .ControlViewWalker()
            .map_err(|e| CuaError::Platform(format!("ControlViewWalker failed: {e}")))?;

        let mut nodes = Vec::new();
        let mut truncated = false;
        let mut stack: Vec<(IUIAutomationElement, usize)> = vec![(root, 0)];

        while let Some((elem, depth)) = stack.pop() {
            if nodes.len() >= max_nodes {
                truncated = true;
                break;
            }
            if depth > max_depth {
                truncated = true;
                continue;
            }

            let ctrl_type = elem.CurrentControlType().map(|c| c.0).unwrap_or(0);
            let role = control_type_name(ctrl_type).to_string();
            let name = elem.CurrentName().map(|s| s.to_string()).unwrap_or_default();
            let automation_id = elem
                .CurrentAutomationId()
                .map(|s| s.to_string())
                .unwrap_or_default();
            let runtime_id = runtime_id_string(&elem);
            let is_password = elem.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false);
            let enabled = elem.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            let focused = elem
                .CurrentHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let rect = elem.CurrentBoundingRectangle().unwrap_or_default();
            let frame = Rect {
                x: rect.left - win_bounds.x,
                y: rect.top - win_bounds.y,
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
            };

            let (value, editable) = if is_password {
                (None, true)
            } else if let Ok(vp) =
                elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            {
                let v = vp.CurrentValue().ok().map(|b| b.to_string());
                let ro = vp.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false);
                (v, !ro)
            } else {
                (None, role == "edit" || role == "document")
            };

            let actions = element_actions(&elem);
            let index = nodes.len();
            nodes.push(ElementNode {
                index,
                depth,
                role,
                name,
                value,
                automation_id,
                runtime_id,
                frame,
                actions,
                focused,
                enabled,
                editable,
                is_password,
            });

            if depth < max_depth {
                let mut children = Vec::new();
                if let Ok(mut child) = walker.GetFirstChildElement(&elem) {
                    loop {
                        children.push(child.clone());
                        match walker.GetNextSiblingElement(&child) {
                            Ok(next) => child = next,
                            Err(_) => break,
                        }
                    }
                }
                for child in children.into_iter().rev() {
                    stack.push((child, depth + 1));
                }
            }
        }

        Ok((nodes, truncated))
    }
}

fn find_verified_uia_element(
    uia: &IUIAutomation,
    hwnd_raw: isize,
    target: &ElementIdentity,
) -> CuaResult<IUIAutomationElement> {
    unsafe {
        let root = uia
            .ElementFromHandle(HWND(hwnd_raw as *mut c_void))
            .map_err(|e| CuaError::Platform(format!("ElementFromHandle failed: {e}")))?;
        let walker = uia
            .ControlViewWalker()
            .map_err(|e| CuaError::Platform(format!("ControlViewWalker failed: {e}")))?;

        let mut stack = vec![root];
        let mut visited = 0usize;
        while let Some(elem) = stack.pop() {
            visited += 1;
            if visited > 4000 {
                break;
            }
            let rid = runtime_id_string(&elem);
            if !target.runtime_id.is_empty() && rid == target.runtime_id {
                let role = control_type_name(elem.CurrentControlType().map(|c| c.0).unwrap_or(0));
                let name = elem.CurrentName().map(|s| s.to_string()).unwrap_or_default();
                let auto_id = elem
                    .CurrentAutomationId()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if role != target.role
                    || auto_id != target.automation_id
                    || sha256_hex(&name) != target.name_sha256
                {
                    return Err(CuaError::StaleElement(format!(
                        "element_index {} changed identity since last snapshot; call get_app_state again",
                        target.index
                    )));
                }
                return Ok(elem);
            }
            if let Ok(mut child) = walker.GetFirstChildElement(&elem) {
                let mut children = Vec::new();
                loop {
                    children.push(child.clone());
                    match walker.GetNextSiblingElement(&child) {
                        Ok(next) => child = next,
                        Err(_) => break,
                    }
                }
                for c in children.into_iter().rev() {
                    stack.push(c);
                }
            }
        }
        Err(CuaError::StaleElement(format!(
            "element_index {} (runtime_id={}) no longer present in window; call get_app_state again",
            target.index, target.runtime_id
        )))
    }
}

fn make_lparam(x: i32, y: i32) -> LPARAM {
    let lx = (x as i16 as u16) as usize;
    let ly = ((y as i16 as u16) as usize) << 16;
    LPARAM((lx | ly) as isize)
}

fn post_window_click(
    hwnd_raw: isize,
    win_bounds: Rect,
    rel_x: i32,
    rel_y: i32,
    button: MouseButton,
    click_count: u32,
) -> CuaResult<()> {
    unsafe {
        let root_hwnd = HWND(hwnd_raw as *mut c_void);
        let mut pt = POINT {
            x: win_bounds.x + rel_x,
            y: win_bounds.y + rel_y,
        };
        let _ = ScreenToClient(root_hwnd, &mut pt);
        let child = ChildWindowFromPointEx(
            root_hwnd,
            pt,
            CWP_SKIPINVISIBLE | CWP_SKIPDISABLED,
        );
        let target = if !child.0.is_null() && child != root_hwnd {
            let mut cpt = POINT {
                x: win_bounds.x + rel_x,
                y: win_bounds.y + rel_y,
            };
            let _ = ScreenToClient(child, &mut cpt);
            pt = cpt;
            child
        } else {
            root_hwnd
        };

        let (down_msg, up_msg, wparam_down) = match button {
            MouseButton::Left => (WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON_FLAG),
            MouseButton::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON_FLAG),
            MouseButton::Middle => (WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON_FLAG),
        };
        let lp = make_lparam(pt.x, pt.y);
        for _ in 0..click_count.max(1) {
            PostMessageW(target, WM_MOUSEMOVE, WPARAM(0), lp)
                .map_err(|e| CuaError::Platform(format!("PostMessageW(WM_MOUSEMOVE) failed: {e}")))?;
            PostMessageW(target, down_msg, WPARAM(wparam_down), lp)
                .map_err(|e| CuaError::Platform(format!("PostMessageW(DOWN) failed: {e}")))?;
            PostMessageW(target, up_msg, WPARAM(0), lp)
                .map_err(|e| CuaError::Platform(format!("PostMessageW(UP) failed: {e}")))?;
        }
        Ok(())
    }
}

fn map_virtual_key(key: &str) -> CuaResult<u16> {
    let lower = key.trim().to_ascii_lowercase();
    let vk = match lower.as_str() {
        "return" | "enter" => VK_RETURN.0,
        "escape" | "esc" => VK_ESCAPE.0,
        "tab" => VK_TAB.0,
        "backspace" | "back" => VK_BACK.0,
        "delete" | "del" => VK_DELETE.0,
        "insert" | "ins" => VK_INSERT.0,
        "space" => VK_SPACE.0,
        "up" | "arrowup" => VK_UP.0,
        "down" | "arrowdown" => VK_DOWN.0,
        "left" | "arrowleft" => VK_LEFT.0,
        "right" | "arrowright" => VK_RIGHT.0,
        "home" => VK_HOME.0,
        "end" => VK_END.0,
        "page_up" | "pageup" | "prior" => VK_PRIOR.0,
        "page_down" | "pagedown" | "next" => VK_NEXT.0,
        "capslock" => VK_CAPITAL.0,
        "numlock" => VK_NUMLOCK.0,
        "printscreen" | "prtsc" => VK_SNAPSHOT.0,
        "ctrl" | "control" => VK_CONTROL.0,
        "shift" => VK_SHIFT.0,
        "alt" | "option" | "opt" => VK_MENU.0,
        "win" | "windows" | "meta" | "cmd" | "command" | "super" => VK_LWIN.0,
        "f1" => VK_F1.0,
        "f2" => VK_F2.0,
        "f3" => VK_F3.0,
        "f4" => VK_F4.0,
        "f5" => VK_F5.0,
        "f6" => VK_F6.0,
        "f7" => VK_F7.0,
        "f8" => VK_F8.0,
        "f9" => VK_F9.0,
        "f10" => VK_F10.0,
        "f11" => VK_F11.0,
        "f12" => VK_F12.0,
        "+" | "=" | "plus" | "equal" => VK_OEM_PLUS.0,
        "-" | "minus" => VK_OEM_MINUS.0,
        "," | "comma" => VK_OEM_COMMA.0,
        "." | "period" => VK_OEM_PERIOD.0,
        ";" | "semicolon" => VK_OEM_1.0,
        "/" | "slash" => VK_OEM_2.0,
        "`" | "backquote" | "grave" => VK_OEM_3.0,
        "[" | "bracketleft" => VK_OEM_4.0,
        "\\" | "backslash" => VK_OEM_5.0,
        "]" | "bracketright" => VK_OEM_6.0,
        "'" | "quote" => VK_OEM_7.0,
        single if single.len() == 1 => {
            let b = single.as_bytes()[0].to_ascii_uppercase();
            if b.is_ascii_alphanumeric() {
                b as u16
            } else {
                return Err(CuaError::InvalidArgument(format!("unsupported key '{key}'")));
            }
        }
        _ => return Err(CuaError::InvalidArgument(format!("unsupported key '{key}'"))),
    };
    Ok(vk)
}

fn key_lparam(vk: u16, is_up: bool, alt_down: bool) -> LPARAM {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as isize;
    let mut lp: isize = 1 | ((scan & 0xFF) << 16);
    if alt_down {
        lp |= 1 << 29;
    }
    if is_up {
        lp |= (1 << 30) | (1 << 31);
    }
    LPARAM(lp)
}

#[async_trait]
impl PlatformBackend for WindowsBackend {
    fn platform_name(&self) -> &'static str {
        "windows"
    }

    async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        self.run_on_desktop(|| {
            let windows = enumerate_capturable_windows();
            let mut by_pid: HashMap<u32, AppSummary> = HashMap::new();
            for w in windows {
                let entry = by_pid.entry(w.pid).or_insert_with(|| AppSummary {
                    name: w.process_name.clone(),
                    pid: w.pid,
                    bundle_id: None,
                    process_name: Some(w.process_name.clone()),
                    window_count: 0,
                });
                entry.window_count += 1;
            }
            let mut apps: Vec<AppSummary> = by_pid.into_values().collect();
            apps.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
            Ok(apps)
        })
        .await
    }

    async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
        let app_owned = app.to_string();
        self.run_on_desktop(move || {
            let target = resolve_target_window(&app_owned, None)?;
            let windows = enumerate_capturable_windows()
                .into_iter()
                .filter(|w| w.pid == target.pid)
                .map(|w| WindowSummary {
                    window_id: format!("0x{:x}", w.hwnd as usize),
                    title: w.title,
                    pid: w.pid,
                    app_name: w.process_name,
                    bounds: w.bounds,
                    minimized: false,
                    focused: w.focused,
                })
                .collect();
            Ok(windows)
        })
        .await
    }

    async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
        let req = req.clone();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            let (elements, tree_truncated, rendered_tree) = if req.include_ax {
                let (els, trunc) = walk_uia_tree(
                    win.hwnd,
                    win.bounds,
                    req.effective_max_nodes(),
                    req.max_tree_depth,
                )?;
                let rendered = render_ax_tree(&els, req.text_limit, trunc);
                (els, trunc, rendered)
            } else {
                (Vec::new(), false, String::new())
            };

            let mut notes = Vec::new();
            let screenshot = if req.include_screenshot {
                match capture_window_png(win.hwnd) {
                    Ok(shot) => Some(shot),
                    Err(err) => {
                        notes.push(format!("screenshot unavailable: {err}"));
                        None
                    }
                }
            } else {
                None
            };

            Ok(AppSnapshot {
                app: win.process_name,
                pid: win.pid,
                window_id: format!("0x{:x}", win.hwnd as usize),
                window_title: win.title,
                window_bounds: win.bounds,
                include_ax: req.include_ax,
                include_screenshot: req.include_screenshot,
                tree_truncated,
                elements,
                rendered_tree,
                screenshot,
                notes,
            })
        })
        .await
    }

    async fn click(
        &self,
        req: &ClickRequest,
        target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.cloned();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            check_uipi_integrity(win.pid)?;

            if let Some(ident) = target {
                let _com = ComGuard::enter()?;
                let uia: IUIAutomation =
                    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                        .map_err(|e| CuaError::Platform(format!("CUIAutomation failed: {e}")))?;
                let elem = find_verified_uia_element(&uia, win.hwnd, &ident)?;

                if req.button == MouseButton::Left && req.click_count <= 1 {
                    unsafe {
                        if let Ok(invoke) =
                            elem.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                        {
                            invoke
                                .Invoke()
                                .map_err(|e| CuaError::Platform(format!("Invoke failed: {e}")))?;
                            return Ok(ActionOutcome {
                                delivered: true,
                                summary: format!("invoked element_index {} via UIA InvokePattern", ident.index),
                                note: None,
                                snapshot: None,
                            });
                        }
                        if let Ok(toggle) =
                            elem.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        {
                            toggle
                                .Toggle()
                                .map_err(|e| CuaError::Platform(format!("Toggle failed: {e}")))?;
                            return Ok(ActionOutcome {
                                delivered: true,
                                summary: format!("toggled element_index {} via UIA TogglePattern", ident.index),
                                note: None,
                                snapshot: None,
                            });
                        }
                        if let Ok(sel) = elem.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                            UIA_SelectionItemPatternId,
                        ) {
                            sel.Select()
                                .map_err(|e| CuaError::Platform(format!("Select failed: {e}")))?;
                            return Ok(ActionOutcome {
                                delivered: true,
                                summary: format!("selected element_index {} via UIA SelectionItemPattern", ident.index),
                                note: None,
                                snapshot: None,
                            });
                        }
                    }
                }

                let (cx, cy) = ident.bounds.center();
                post_window_click(win.hwnd, win.bounds, cx, cy, req.button, req.click_count)?;
                return Ok(ActionOutcome {
                    delivered: true,
                    summary: format!(
                        "posted {:?} click at element_index {} ({cx},{cy})",
                        req.button, ident.index
                    ),
                    note: None,
                    snapshot: None,
                });
            }

            let (x, y) = (
                req.x.ok_or_else(|| CuaError::InvalidArgument("x required".into()))?,
                req.y.ok_or_else(|| CuaError::InvalidArgument("y required".into()))?,
            );
            post_window_click(win.hwnd, win.bounds, x, y, req.button, req.click_count)?;
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted {:?} click at ({x},{y})", req.button),
                note: None,
                snapshot: None,
            })
        })
        .await
    }

    async fn perform_secondary_action(
        &self,
        req: &SecondaryActionRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.clone();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            check_uipi_integrity(win.pid)?;
            let _com = ComGuard::enter()?;
            let uia: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|e| CuaError::Platform(format!("CUIAutomation failed: {e}")))?;
            let elem = find_verified_uia_element(&uia, win.hwnd, &target)?;

            unsafe {
                match req.action.to_ascii_lowercase().as_str() {
                    "invoke" => {
                        let p = elem
                            .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                            .map_err(|_| {
                                CuaError::InvalidArgument(format!(
                                    "'{}' is not a valid secondary action for element_index {}",
                                    req.action, target.index
                                ))
                            })?;
                        p.Invoke()
                            .map_err(|e| CuaError::Platform(format!("Invoke failed: {e}")))?;
                    }
                    "toggle" => {
                        let p = elem
                            .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                            .map_err(|_| {
                                CuaError::InvalidArgument(format!(
                                    "'{}' is not a valid secondary action for element_index {}",
                                    req.action, target.index
                                ))
                            })?;
                        p.Toggle()
                            .map_err(|e| CuaError::Platform(format!("Toggle failed: {e}")))?;
                    }
                    "select" => {
                        let p = elem
                            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                                UIA_SelectionItemPatternId,
                            )
                            .map_err(|_| {
                                CuaError::InvalidArgument(format!(
                                    "'{}' is not a valid secondary action for element_index {}",
                                    req.action, target.index
                                ))
                            })?;
                        p.Select()
                            .map_err(|e| CuaError::Platform(format!("Select failed: {e}")))?;
                    }
                    "expand" => {
                        let p = elem
                            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                                UIA_ExpandCollapsePatternId,
                            )
                            .map_err(|_| {
                                CuaError::InvalidArgument(format!(
                                    "'{}' is not a valid secondary action for element_index {}",
                                    req.action, target.index
                                ))
                            })?;
                        p.Expand()
                            .map_err(|e| CuaError::Platform(format!("Expand failed: {e}")))?;
                    }
                    "collapse" => {
                        let p = elem
                            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                                UIA_ExpandCollapsePatternId,
                            )
                            .map_err(|_| {
                                CuaError::InvalidArgument(format!(
                                    "'{}' is not a valid secondary action for element_index {}",
                                    req.action, target.index
                                ))
                            })?;
                        p.Collapse()
                            .map_err(|e| CuaError::Platform(format!("Collapse failed: {e}")))?;
                    }
                    _ => {
                        return Err(CuaError::InvalidArgument(format!(
                            "'{}' is not a valid secondary action for element_index {}",
                            req.action, target.index
                        )))
                    }
                }
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!(
                    "performed secondary action '{}' on element_index {}",
                    req.action, target.index
                ),
                note: None,
                snapshot: None,
            })
        })
        .await
    }

    async fn scroll(
        &self,
        req: &ScrollRequest,
        target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.cloned();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            check_uipi_integrity(win.pid)?;

            if let Some(ident) = target {
                let _com = ComGuard::enter()?;
                let uia: IUIAutomation =
                    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                        .map_err(|e| CuaError::Platform(format!("CUIAutomation failed: {e}")))?;
                let elem = find_verified_uia_element(&uia, win.hwnd, &ident)?;
                unsafe {
                    if let Ok(sp) =
                        elem.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                    {
                        let (h, v) = match req.direction {
                            ScrollDirection::Up => (ScrollAmount_NoAmount, ScrollAmount_LargeDecrement),
                            ScrollDirection::Down => (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement),
                            ScrollDirection::Left => (ScrollAmount_LargeDecrement, ScrollAmount_NoAmount),
                            ScrollDirection::Right => (ScrollAmount_LargeIncrement, ScrollAmount_NoAmount),
                        };
                        let steps = req.pages.round().max(1.0) as usize;
                        for _ in 0..steps {
                            sp.Scroll(h, v).map_err(|e| {
                                CuaError::UncertainDelivery(format!("ScrollPattern::Scroll failed: {e}"))
                            })?;
                        }
                        return Ok(ActionOutcome {
                            delivered: true,
                            summary: format!(
                                "scrolled element_index {} {:?} by {} page(s) via UIA ScrollPattern",
                                ident.index, req.direction, req.pages
                            ),
                            note: None,
                            snapshot: None,
                        });
                    }
                }
            }

            let hwnd = HWND(win.hwnd as *mut c_void);
            let ticks = ((req.pages * 3.0).round().max(1.0) as i32) * WHEEL_DELTA;
            let (msg, delta) = match req.direction {
                ScrollDirection::Up => (WM_MOUSEWHEEL, ticks),
                ScrollDirection::Down => (WM_MOUSEWHEEL, -ticks),
                ScrollDirection::Right => (WM_MOUSEHWHEEL, ticks),
                ScrollDirection::Left => (WM_MOUSEHWHEEL, -ticks),
            };
            let wparam = WPARAM(((delta as i16 as u16) as usize) << 16);
            let x = win.bounds.x + req.x.unwrap_or(win.bounds.width / 2);
            let y = win.bounds.y + req.y.unwrap_or(win.bounds.height / 2);
            unsafe {
                PostMessageW(hwnd, msg, wparam, make_lparam(x, y))
                    .map_err(|e| CuaError::Platform(format!("PostMessageW(WHEEL) failed: {e}")))?;
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted scroll {:?} ({} pages)", req.direction, req.pages),
                note: None,
                snapshot: None,
            })
        })
        .await
    }

    async fn drag(&self, req: &DragRequest, _window_bounds: Rect) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            check_uipi_integrity(win.pid)?;
            let hwnd = HWND(win.hwnd as *mut c_void);
            unsafe {
                let mut start = POINT {
                    x: win.bounds.x + req.from_x,
                    y: win.bounds.y + req.from_y,
                };
                let mut end = POINT {
                    x: win.bounds.x + req.to_x,
                    y: win.bounds.y + req.to_y,
                };
                let _ = ScreenToClient(hwnd, &mut start);
                let _ = ScreenToClient(hwnd, &mut end);
                PostMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(MK_LBUTTON_FLAG), make_lparam(start.x, start.y))
                    .map_err(|e| CuaError::Platform(format!("drag down failed: {e}")))?;
                for step in 1..=8 {
                    let ix = start.x + (end.x - start.x) * step / 8;
                    let iy = start.y + (end.y - start.y) * step / 8;
                    let _ = PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(MK_LBUTTON_FLAG), make_lparam(ix, iy));
                }
                PostMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), make_lparam(end.x, end.y))
                    .map_err(|e| CuaError::Platform(format!("drag up failed: {e}")))?;
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!(
                    "posted drag from ({},{}) to ({},{})",
                    req.from_x, req.from_y, req.to_x, req.to_y
                ),
                note: Some("Drag delivered via non-preemptive window messages".into()),
                snapshot: None,
            })
        })
        .await
    }

    async fn type_text(&self, req: &TypeTextRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            check_uipi_integrity(win.pid)?;
            let hwnd = HWND(win.hwnd as *mut c_void);
            unsafe {
                for unit in req.text.encode_utf16() {
                    PostMessageW(hwnd, WM_CHAR, WPARAM(unit as usize), LPARAM(0))
                        .map_err(|e| CuaError::Platform(format!("PostMessageW(WM_CHAR) failed: {e}")))?;
                }
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted {} UTF-16 code units via WM_CHAR", req.text.encode_utf16().count()),
                note: None,
                snapshot: None,
            })
        })
        .await
    }

    async fn press_key(&self, req: &PressKeyRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            check_uipi_integrity(win.pid)?;
            let chord = parse_key_chord(&req.key)?;
            let vk = map_virtual_key(&chord.key)?;
            let hwnd = HWND(win.hwnd as *mut c_void);

            let mut modifiers: Vec<(u16, Option<u16>)> = Vec::new();
            if chord.ctrl {
                modifiers.push((VK_CONTROL.0, Some(VK_LCONTROL.0)));
            }
            if chord.shift {
                modifiers.push((VK_SHIFT.0, Some(VK_LSHIFT.0)));
            }
            if chord.alt {
                modifiers.push((VK_MENU.0, Some(VK_LMENU.0)));
            }
            if chord.meta {
                modifiers.push((VK_LWIN.0, None));
            }

            let use_sys = chord.alt && !chord.ctrl;
            let down_msg = if use_sys { WM_SYSKEYDOWN } else { WM_KEYDOWN };
            let up_msg = if use_sys { WM_SYSKEYUP } else { WM_KEYUP };

            unsafe {
                let mut attached = false;
                let mut saved_state = [0u8; 256];
                let mut restored_state = false;
                let current_tid = GetCurrentThreadId();
                let target_tid = GetWindowThreadProcessId(hwnd, None);

                if !modifiers.is_empty() && target_tid != 0 && target_tid != current_tid {
                    attached = AttachThreadInput(current_tid, target_tid, true).as_bool();
                }
                if !modifiers.is_empty() && GetKeyboardState(&mut saved_state).is_ok() {
                    let mut next_state = saved_state;
                    for &(generic_vk, specific_vk) in &modifiers {
                        next_state[generic_vk as usize] |= 0x80;
                        if let Some(side_vk) = specific_vk {
                            next_state[side_vk as usize] |= 0x80;
                        }
                    }
                    if SetKeyboardState(&next_state).is_ok() {
                        restored_state = true;
                    }
                }

                let post_result: CuaResult<()> = (|| {
                    for &(mod_vk, _) in &modifiers {
                        let msg = if mod_vk == VK_MENU.0 {
                            WM_SYSKEYDOWN
                        } else {
                            WM_KEYDOWN
                        };
                        PostMessageW(hwnd, msg, WPARAM(mod_vk as usize), key_lparam(mod_vk, false, mod_vk == VK_MENU.0))
                            .map_err(|e| CuaError::Platform(format!("PostMessageW(modifier down) failed: {e}")))?;
                    }

                    PostMessageW(hwnd, down_msg, WPARAM(vk as usize), key_lparam(vk, false, use_sys))
                        .map_err(|e| CuaError::Platform(format!("PostMessageW(WM_KEYDOWN) failed: {e}")))?;
                    PostMessageW(hwnd, up_msg, WPARAM(vk as usize), key_lparam(vk, true, use_sys))
                        .map_err(|e| CuaError::Platform(format!("PostMessageW(WM_KEYUP) failed: {e}")))?;

                    for &(mod_vk, _) in modifiers.iter().rev() {
                        let msg = if mod_vk == VK_MENU.0 && use_sys {
                            WM_SYSKEYUP
                        } else {
                            WM_KEYUP
                        };
                        PostMessageW(hwnd, msg, WPARAM(mod_vk as usize), key_lparam(mod_vk, true, false))
                            .map_err(|e| CuaError::Platform(format!("PostMessageW(modifier up) failed: {e}")))?;
                    }
                    Ok(())
                })();

                if restored_state {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    let _ = SetKeyboardState(&saved_state);
                }
                if attached {
                    let _ = AttachThreadInput(current_tid, target_tid, false);
                }
                post_result?;
            }

            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted key '{}' (VK=0x{vk:02x})", req.key),
                note: None,
                snapshot: None,
            })
        })
        .await
    }

    async fn set_value(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.clone();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&req.app, req.window_id.as_deref())?;
            check_uipi_integrity(win.pid)?;
            let _com = ComGuard::enter()?;
            let uia: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|e| CuaError::Platform(format!("CUIAutomation failed: {e}")))?;
            let elem = find_verified_uia_element(&uia, win.hwnd, &target)?;
            unsafe {
                let vp = elem
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .map_err(|_| {
                        CuaError::InvalidArgument(format!(
                            "element_index {} does not support UIA ValuePattern",
                            target.index
                        ))
                    })?;
                if vp.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false) {
                    return Err(CuaError::InvalidArgument(format!(
                        "element_index {} is read-only",
                        target.index
                    )));
                }
                let bstr = BSTR::from(req.value.as_str());
                vp.SetValue(&bstr)
                    .map_err(|e| CuaError::Platform(format!("ValuePattern::SetValue failed: {e}")))?;
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("set value on element_index {} via UIA ValuePattern", target.index),
                note: None,
                snapshot: None,
            })
        })
        .await
    }

    async fn read_element_value(
        &self,
        app: &str,
        window_id: Option<&str>,
        target: &ElementIdentity,
    ) -> CuaResult<Option<String>> {
        if target.is_password {
            return Ok(None);
        }
        let app = app.to_string();
        let window_id = window_id.map(ToOwned::to_owned);
        let target = target.clone();
        self.run_on_desktop(move || {
            let win = resolve_target_window(&app, window_id.as_deref())?;
            let _com = ComGuard::enter()?;
            let uia: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|e| CuaError::Platform(format!("CUIAutomation failed: {e}")))?;
            let elem = find_verified_uia_element(&uia, win.hwnd, &target)?;
            unsafe {
                if let Ok(vp) =
                    elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                {
                    let val = vp.CurrentValue().ok().map(|b| b.to_string());
                    return Ok(val);
                }
            }
            Ok(None)
        })
        .await
    }

    async fn create_desktop(&self, name: Option<&str>) -> CuaResult<DesktopInfo> {
        let mut guard = self.desktop.lock().await;
        if let Some(existing) = guard.as_ref() {
            return Ok(existing.info());
        }
        let desk = Arc::new(IsolatedDesktop::create(name)?);
        let info = desk.info();
        *guard = Some(desk);
        Ok(info)
    }

    async fn launch_in_desktop(
        &self,
        command: &str,
        args: &[String],
    ) -> CuaResult<LaunchedProcess> {
        let desk = self.desktop.lock().await.clone().ok_or_else(|| {
            CuaError::InvalidArgument(
                "no active isolated desktop; call create_desktop first".into(),
            )
        })?;
        desk.launch_process(command, args)
    }

    async fn close_desktop(&self, terminate_processes: bool) -> CuaResult<DesktopCloseOutcome> {
        let prev = self.desktop.lock().await.take();
        let Some(arc_desk) = prev else {
            return Ok(DesktopCloseOutcome {
                closed: false,
                desktop_name: None,
                terminated_pids: Vec::new(),
            });
        };
        match Arc::try_unwrap(arc_desk) {
            Ok(desk) => Ok(desk.close(terminate_processes)),
            Err(shared) => {
                let name = shared.info().name;
                drop(shared);
                Ok(DesktopCloseOutcome {
                    closed: true,
                    desktop_name: Some(name),
                    terminated_pids: Vec::new(),
                })
            }
        }
    }
}
