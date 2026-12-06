//! Pure Rust macOS Computer Use backend using CoreGraphics, CoreFoundation,
//! ApplicationServices (AXUIElement), and non-preemptive CGEvent::post_to_pid.

use crate::contract::{
    encode_bgra_to_png, parse_key_chord, render_ax_tree, validate_png_dimensions, ActionOutcome,
    AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult, DesktopCloseOutcome, DesktopInfo,
    DragRequest, ElementIdentity, ElementNode, LaunchedProcess, MouseButton, ObserveRequest,
    PlatformBackend, PressKeyRequest, Rect, ScreenshotPayload, ScrollDirection, ScrollRequest,
    SecondaryActionRequest, SetValueRequest, TypeTextRequest, WindowSummary,
};
use async_trait::async_trait;
use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation::base::{CFRelease, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionaryGetValue, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::display::{
    CGPoint, CGRect, CGSize, CGWindowListCopyWindowInfo, CGWindowListCreateImage,
};
use core_graphics::image::CGImage;
use core_graphics::window::{
    kCGNullWindowID, kCGWindowImageBoundsIgnoreFraming, kCGWindowListExcludeDesktopElements,
    kCGWindowListOptionIncludingWindow, kCGWindowListOptionOnScreenOnly,
};
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventType, CGMouseButton, EventField, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use foreign_types_shared::ForeignType;
use std::collections::HashMap;
use std::ffi::c_void;

type AXUIElementRef = *const c_void;
type AXError = i32;

const K_AX_ERROR_SUCCESS: AXError = 0;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFStringRef,
        settable: *mut bool,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
}

extern "C" {
    fn dc_virtual_display_is_supported() -> i32;
    fn dc_virtual_display_create(
        name: *const std::os::raw::c_char,
        width: u32,
        height: u32,
        refresh_rate: f64,
        handle_out: *mut *mut c_void,
    ) -> u32;
    fn dc_virtual_display_destroy(handle: *mut c_void);
}

struct MacVirtualDisplay {
    name: String,
    display_id: u32,
    handle: usize,
    launched_pids: Vec<u32>,
}

impl Drop for MacVirtualDisplay {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                dc_virtual_display_destroy(self.handle as *mut c_void);
            }
            self.handle = 0;
        }
    }
}

pub struct MacOsBackend {
    virtual_display: tokio::sync::Mutex<Option<MacVirtualDisplay>>,
}

impl MacOsBackend {
    pub fn new() -> Self {
        Self {
            virtual_display: tokio::sync::Mutex::new(None),
        }
    }
}

impl Default for MacOsBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
struct MacWindow {
    window_id: u32,
    pid: u32,
    app_name: String,
    title: String,
    bounds: Rect,
}

fn require_ax_permission() -> CuaResult<()> {
    if unsafe { AXIsProcessTrusted() } {
        Ok(())
    } else {
        Err(CuaError::PermissionDenied(
            "macOS Accessibility permission not granted; enable Accessibility for this host in System Settings -> Privacy & Security".into(),
        ))
    }
}

fn dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    let k = CFString::new(key);
    let val = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    if val.is_null() {
        return None;
    }
    let s = unsafe { CFString::wrap_under_get_rule(val as CFStringRef) };
    Some(s.to_string())
}

fn dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let k = CFString::new(key);
    let val = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    if val.is_null() {
        return None;
    }
    let num = unsafe { CFNumber::wrap_under_get_rule(val as _) };
    num.to_i64()
}

fn dict_bounds(dict: CFDictionaryRef) -> Rect {
    let k = CFString::new("kCGWindowBounds");
    let val = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    if val.is_null() {
        return Rect::default();
    }
    let b = val as CFDictionaryRef;
    Rect {
        x: dict_i64(b, "X").unwrap_or(0) as i32,
        y: dict_i64(b, "Y").unwrap_or(0) as i32,
        width: dict_i64(b, "Width").unwrap_or(0) as i32,
        height: dict_i64(b, "Height").unwrap_or(0) as i32,
    }
}

fn enumerate_mac_windows() -> Vec<MacWindow> {
    let mut out = Vec::new();
    let opts = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let list_ref = unsafe { CGWindowListCopyWindowInfo(opts, kCGNullWindowID) };
    if list_ref.is_null() {
        return out;
    }
    let count = unsafe { CFArrayGetCount(list_ref) };
    for i in 0..count {
        let dict = unsafe { CFArrayGetValueAtIndex(list_ref, i) as CFDictionaryRef };
        if dict.is_null() {
            continue;
        }
        let layer = dict_i64(dict, "kCGWindowLayer").unwrap_or(-1);
        if layer != 0 {
            continue;
        }
        let bounds = dict_bounds(dict);
        if !bounds.meets_screenshot_threshold() {
            continue;
        }
        let Some(wid) = dict_i64(dict, "kCGWindowNumber") else {
            continue;
        };
        let Some(pid) = dict_i64(dict, "kCGWindowOwnerPID") else {
            continue;
        };
        let app_name = dict_string(dict, "kCGWindowOwnerName").unwrap_or_default();
        let title = dict_string(dict, "kCGWindowName").unwrap_or_default();
        out.push(MacWindow {
            window_id: wid as u32,
            pid: pid as u32,
            app_name,
            title,
            bounds,
        });
    }
    unsafe { CFRelease(list_ref as CFTypeRef) };
    out
}

fn resolve_mac_window(app: &str, window_id: Option<&str>) -> CuaResult<MacWindow> {
    let windows = enumerate_mac_windows();
    if let Some(wid) = window_id {
        let id = wid
            .trim()
            .parse::<u32>()
            .map_err(|_| CuaError::InvalidArgument(format!("invalid macOS window_id '{wid}'")))?;
        return windows
            .into_iter()
            .find(|w| w.window_id == id)
            .ok_or_else(|| CuaError::NotFound(format!("window_id {id} not found")));
    }
    let q = app.trim().to_ascii_lowercase();
    if let Ok(pid) = q.parse::<u32>() {
        if let Some(w) = windows.iter().find(|w| w.pid == pid) {
            return Ok(w.clone());
        }
    }
    if let Some(w) = windows
        .iter()
        .find(|w| w.app_name.to_ascii_lowercase() == q)
    {
        return Ok(w.clone());
    }
    if let Some(w) = windows
        .iter()
        .find(|w| w.app_name.to_ascii_lowercase().contains(&q) || w.title.to_ascii_lowercase().contains(&q))
    {
        return Ok(w.clone());
    }
    Err(CuaError::NotFound(format!(
        "no visible macOS window matching '{app}'"
    )))
}

fn capture_mac_window_png(window_id: u32) -> CuaResult<ScreenshotPayload> {
    let rect = CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(0.0, 0.0));
    let img = unsafe {
        CGWindowListCreateImage(
            rect,
            kCGWindowListOptionIncludingWindow,
            window_id,
            kCGWindowImageBoundsIgnoreFraming,
        )
    };
    if img.is_null() {
        return Err(CuaError::PermissionDenied(
            "CGWindowListCreateImage returned null (check Screen Recording permission)".into(),
        ));
    }
    let cg_img = unsafe { CGImage::from_ptr(img) };
    let width = cg_img.width() as u32;
    let height = cg_img.height() as u32;
    let bytes_per_row = cg_img.bytes_per_row();
    let data = cg_img.data();
    let raw = data.bytes();

    let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for row in 0..(height as usize) {
        let start = row * bytes_per_row;
        let end = start + (width as usize) * 4;
        if end <= raw.len() {
            bgra.extend_from_slice(&raw[start..end]);
        }
    }
    let png_bytes = encode_bgra_to_png(width, height, &bgra)?;
    let (pw, ph) = validate_png_dimensions(&png_bytes)?;
    Ok(ScreenshotPayload {
        png_bytes,
        width: pw,
        height: ph,
        mime_type: "image/png".to_string(),
    })
}

fn ax_copy_string(elem: AXUIElementRef, attr: &str) -> Option<String> {
    let mut val: CFTypeRef = std::ptr::null();
    let k = CFString::new(attr);
    let err = unsafe { AXUIElementCopyAttributeValue(elem, k.as_concrete_TypeRef(), &mut val) };
    if err != K_AX_ERROR_SUCCESS || val.is_null() {
        return None;
    }
    let s = unsafe { CFString::wrap_under_create_rule(val as CFStringRef) };
    Some(s.to_string())
}

fn ax_copy_bool(elem: AXUIElementRef, attr: &str) -> Option<bool> {
    let mut val: CFTypeRef = std::ptr::null();
    let k = CFString::new(attr);
    let err = unsafe { AXUIElementCopyAttributeValue(elem, k.as_concrete_TypeRef(), &mut val) };
    if err != K_AX_ERROR_SUCCESS || val.is_null() {
        return None;
    }
    let b = unsafe { CFBoolean::wrap_under_create_rule(val as _) };
    Some(bool::from(b))
}

fn ax_copy_actions(elem: AXUIElementRef) -> Vec<String> {
    let mut names: CFArrayRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyActionNames(elem, &mut names) };
    if err != K_AX_ERROR_SUCCESS || names.is_null() {
        return Vec::new();
    }
    let count = unsafe { CFArrayGetCount(names) };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let ptr = unsafe { CFArrayGetValueAtIndex(names, i) };
        if !ptr.is_null() {
            let s = unsafe { CFString::wrap_under_get_rule(ptr as CFStringRef) };
            out.push(s.to_string());
        }
    }
    unsafe { CFRelease(names as CFTypeRef) };
    out
}

fn walk_ax_tree(pid: u32, max_nodes: usize, max_depth: usize) -> CuaResult<(Vec<ElementNode>, bool)> {
    require_ax_permission()?;
    let app_elem = unsafe { AXUIElementCreateApplication(pid as i32) };
    if app_elem.is_null() {
        return Err(CuaError::Platform("AXUIElementCreateApplication returned null".into()));
    }
    let mut nodes = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(AXUIElementRef, String, usize)> = vec![(app_elem, "0".to_string(), 0)];

    while let Some((elem, path_id, depth)) = stack.pop() {
        if nodes.len() >= max_nodes {
            truncated = true;
            unsafe { CFRelease(elem) };
            continue;
        }
        if depth > max_depth {
            truncated = true;
            unsafe { CFRelease(elem) };
            continue;
        }

        let role = ax_copy_string(elem, "AXRole").unwrap_or_else(|| "AXUnknown".into());
        let subrole = ax_copy_string(elem, "AXSubrole").unwrap_or_default();
        let is_password = subrole == "AXSecureTextField";
        let name = ax_copy_string(elem, "AXTitle")
            .or_else(|| ax_copy_string(elem, "AXDescription"))
            .unwrap_or_default();
        let value = if is_password {
            None
        } else {
            ax_copy_string(elem, "AXValue")
        };
        let enabled = ax_copy_bool(elem, "AXEnabled").unwrap_or(true);
        let focused = ax_copy_bool(elem, "AXFocused").unwrap_or(false);
        let actions = ax_copy_actions(elem);
        let editable = role == "AXTextField" || role == "AXTextArea";

        let index = nodes.len();
        nodes.push(ElementNode {
            index,
            depth,
            role,
            name,
            value,
            automation_id: subrole,
            runtime_id: path_id.clone(),
            frame: Rect::default(),
            actions,
            focused,
            enabled,
            editable,
            is_password,
        });

        if depth < max_depth {
            let mut children_ref: CFTypeRef = std::ptr::null();
            let k = CFString::new("AXChildren");
            let err = unsafe {
                AXUIElementCopyAttributeValue(elem, k.as_concrete_TypeRef(), &mut children_ref)
            };
            if err == K_AX_ERROR_SUCCESS && !children_ref.is_null() {
                let arr = children_ref as CFArrayRef;
                let count = unsafe { CFArrayGetCount(arr) };
                let mut children = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let child = unsafe { CFArrayGetValueAtIndex(arr, i) as AXUIElementRef };
                    if !child.is_null() {
                        unsafe { core_foundation::base::CFRetain(child) };
                        children.push((child, format!("{path_id}.{i}")));
                    }
                }
                unsafe { CFRelease(children_ref) };
                for (child, cid) in children.into_iter().rev() {
                    stack.push((child, cid, depth + 1));
                }
            }
        }
        unsafe { CFRelease(elem) };
    }

    Ok((nodes, truncated))
}

fn find_ax_element_by_path(pid: u32, path_id: &str) -> CuaResult<AXUIElementRef> {
    require_ax_permission()?;
    let mut current = unsafe { AXUIElementCreateApplication(pid as i32) };
    if current.is_null() {
        return Err(CuaError::Platform("AXUIElementCreateApplication returned null".into()));
    }
    let mut parts = path_id.split('.');
    let _ = parts.next(); // root "0"
    for seg in parts {
        let idx: isize = seg.parse().map_err(|_| {
            unsafe { CFRelease(current) };
            CuaError::StaleElement(format!("invalid AX path '{path_id}'"))
        })?;
        let mut children_ref: CFTypeRef = std::ptr::null();
        let k = CFString::new("AXChildren");
        let err = unsafe {
            AXUIElementCopyAttributeValue(current, k.as_concrete_TypeRef(), &mut children_ref)
        };
        unsafe { CFRelease(current) };
        if err != K_AX_ERROR_SUCCESS || children_ref.is_null() {
            return Err(CuaError::StaleElement(format!(
                "AX element path '{path_id}' no longer exists; call get_app_state again"
            )));
        }
        let arr = children_ref as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) };
        if idx < 0 || idx >= count {
            unsafe { CFRelease(children_ref) };
            return Err(CuaError::StaleElement(format!(
                "AX element path '{path_id}' out of bounds; call get_app_state again"
            )));
        }
        let child = unsafe { CFArrayGetValueAtIndex(arr, idx) as AXUIElementRef };
        unsafe { core_foundation::base::CFRetain(child) };
        unsafe { CFRelease(children_ref) };
        current = child;
    }
    Ok(current)
}

#[async_trait]
impl PlatformBackend for MacOsBackend {
    fn platform_name(&self) -> &'static str {
        "macos"
    }

    async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        tokio::task::spawn_blocking(|| {
            let windows = enumerate_mac_windows();
            let mut by_pid: HashMap<u32, AppSummary> = HashMap::new();
            for w in windows {
                let entry = by_pid.entry(w.pid).or_insert_with(|| AppSummary {
                    name: w.app_name.clone(),
                    pid: w.pid,
                    bundle_id: None,
                    process_name: Some(w.app_name.clone()),
                    window_count: 0,
                });
                entry.window_count += 1;
            }
            Ok(by_pid.into_values().collect())
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
        let app_owned = app.to_string();
        tokio::task::spawn_blocking(move || {
            let target = resolve_mac_window(&app_owned, None)?;
            let windows = enumerate_mac_windows()
                .into_iter()
                .filter(|w| w.pid == target.pid)
                .map(|w| WindowSummary {
                    window_id: w.window_id.to_string(),
                    title: w.title,
                    pid: w.pid,
                    app_name: w.app_name,
                    bounds: w.bounds,
                    minimized: false,
                    focused: false,
                })
                .collect();
            Ok(windows)
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let (elements, tree_truncated, rendered_tree) = if req.include_ax {
                let (els, trunc) = walk_ax_tree(win.pid, req.effective_max_nodes(), req.max_tree_depth)?;
                let rendered = render_ax_tree(&els, req.text_limit, trunc);
                (els, trunc, rendered)
            } else {
                (Vec::new(), false, String::new())
            };

            let mut notes = Vec::new();
            let screenshot = if req.include_screenshot {
                match capture_mac_window_png(win.window_id) {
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
                app: win.app_name,
                pid: win.pid,
                window_id: win.window_id.to_string(),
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
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn click(
        &self,
        req: &ClickRequest,
        target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.cloned();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            if let Some(ident) = target {
                let elem = find_ax_element_by_path(win.pid, &ident.runtime_id)?;
                for act in ["AXPress", "AXConfirm", "AXOpen"] {
                    let k = CFString::new(act);
                    if unsafe { AXUIElementPerformAction(elem, k.as_concrete_TypeRef()) }
                        == K_AX_ERROR_SUCCESS
                    {
                        unsafe { CFRelease(elem) };
                        return Ok(ActionOutcome {
                            delivered: true,
                            summary: format!("performed {act} on element_index {}", ident.index),
                            note: None,
                            snapshot: None,
                        });
                    }
                }
                unsafe { CFRelease(elem) };
            }

            let (rx, ry) = (
                req.x.ok_or_else(|| CuaError::InvalidArgument("x required for coordinate click".into()))?,
                req.y.ok_or_else(|| CuaError::InvalidArgument("y required for coordinate click".into()))?,
            );
            let pt = CGPoint::new((win.bounds.x + rx) as f64, (win.bounds.y + ry) as f64);
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let (down_ty, up_ty, btn) = match req.button {
                MouseButton::Left => (CGEventType::LeftMouseDown, CGEventType::LeftMouseUp, CGMouseButton::Left),
                MouseButton::Right => (CGEventType::RightMouseDown, CGEventType::RightMouseUp, CGMouseButton::Right),
                MouseButton::Middle => (CGEventType::OtherMouseDown, CGEventType::OtherMouseUp, CGMouseButton::Center),
            };
            let down = CGEvent::new_mouse_event(src.clone(), down_ty, pt, btn)
                .map_err(|_| CuaError::Platform("new_mouse_event(down) failed".into()))?;
            let up = CGEvent::new_mouse_event(src, up_ty, pt, btn)
                .map_err(|_| CuaError::Platform("new_mouse_event(up) failed".into()))?;
            down.post_to_pid(win.pid as i32);
            up.post_to_pid(win.pid as i32);
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted {:?} click to PID {} at ({rx},{ry})", req.button, win.pid),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn perform_secondary_action(
        &self,
        req: &SecondaryActionRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let elem = find_ax_element_by_path(win.pid, &target.runtime_id)?;
            let k = CFString::new(&req.action);
            let err = unsafe { AXUIElementPerformAction(elem, k.as_concrete_TypeRef()) };
            unsafe { CFRelease(elem) };
            if err != K_AX_ERROR_SUCCESS {
                return Err(CuaError::InvalidArgument(format!(
                    "'{}' failed or is not a valid secondary action for element_index {} (AXError {err})",
                    req.action, target.index
                )));
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("performed {} on element_index {}", req.action, target.index),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn scroll(
        &self,
        req: &ScrollRequest,
        _target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let lines = (req.pages * 10.0).round().max(1.0) as i32;
            let (dy, dx) = match req.direction {
                ScrollDirection::Up => (lines, 0),
                ScrollDirection::Down => (-lines, 0),
                ScrollDirection::Left => (0, lines),
                ScrollDirection::Right => (0, -lines),
            };
            let ev = CGEvent::new_scroll_event(src, ScrollEventUnit::LINE, 2, dy, dx, 0)
                .map_err(|_| CuaError::Platform("new_scroll_event failed".into()))?;
            ev.post_to_pid(win.pid as i32);
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted scroll {:?} to PID {}", req.direction, win.pid),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn drag(&self, req: &DragRequest, _window_bounds: Rect) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let start = CGPoint::new((win.bounds.x + req.from_x) as f64, (win.bounds.y + req.from_y) as f64);
            let end = CGPoint::new((win.bounds.x + req.to_x) as f64, (win.bounds.y + req.to_y) as f64);
            let down = CGEvent::new_mouse_event(src.clone(), CGEventType::LeftMouseDown, start, CGMouseButton::Left)
                .map_err(|_| CuaError::Platform("drag down failed".into()))?;
            let dragged = CGEvent::new_mouse_event(src.clone(), CGEventType::LeftMouseDragged, end, CGMouseButton::Left)
                .map_err(|_| CuaError::Platform("drag move failed".into()))?;
            let up = CGEvent::new_mouse_event(src, CGEventType::LeftMouseUp, end, CGMouseButton::Left)
                .map_err(|_| CuaError::Platform("drag up failed".into()))?;
            down.post_to_pid(win.pid as i32);
            dragged.post_to_pid(win.pid as i32);
            up.post_to_pid(win.pid as i32);
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted drag to PID {}", win.pid),
                note: Some("Drag delivered via app_post (CGEvent::post_to_pid)".into()),
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn type_text(&self, req: &TypeTextRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let utf16: Vec<u16> = req.text.encode_utf16().collect();
            let ev = CGEvent::new_keyboard_event(src, 0, true)
                .map_err(|_| CuaError::Platform("new_keyboard_event failed".into()))?;
            ev.set_string_from_utf16_unchecked(&utf16);
            ev.post_to_pid(win.pid as i32);
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted {} UTF-16 code units to PID {}", utf16.len(), win.pid),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn press_key(&self, req: &PressKeyRequest) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let chord = parse_key_chord(&req.key)?;
            let keycode: u16 = match chord.key.trim().to_ascii_lowercase().as_str() {
                "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6,
                "x" => 7, "c" => 8, "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14,
                "r" => 15, "y" => 16, "t" => 17, "1" => 18, "2" => 19, "3" => 20, "4" => 21,
                "6" => 22, "5" => 23, "=" | "+" | "plus" | "equal" => 24, "9" => 25,
                "7" => 26, "-" | "minus" => 27, "8" => 28, "0" => 29, "]" => 30, "o" => 31,
                "u" => 32, "[" => 33, "i" => 34, "p" => 35, "return" | "enter" => 36,
                "l" => 37, "j" => 38, "'" => 39, "k" => 40, ";" => 41, "\\" => 42,
                "," => 43, "/" => 44, "n" => 45, "m" => 46, "." => 47, "tab" => 48,
                "space" => 49, "`" => 50, "backspace" | "back" => 51, "escape" | "esc" => 53,
                "f5" => 96, "f6" => 97, "f7" => 98, "f3" => 99, "f8" => 100, "f9" => 101,
                "f11" => 103, "f10" => 109, "f12" => 111, "home" => 115,
                "pageup" | "page_up" => 116, "delete" | "del" | "forwarddelete" => 117,
                "f4" => 118, "end" => 119, "f2" => 120, "pagedown" | "page_down" => 121,
                "f1" => 122, "left" | "arrowleft" => 123, "right" | "arrowright" => 124,
                "down" | "arrowdown" => 125, "up" | "arrowup" => 126,
                other => {
                    return Err(CuaError::InvalidArgument(format!(
                        "unsupported macOS key '{other}'"
                    )))
                }
            };
            let mut flags = CGEventFlags::CGEventFlagNull;
            if chord.ctrl {
                flags |= CGEventFlags::CGEventFlagControl;
            }
            if chord.shift {
                flags |= CGEventFlags::CGEventFlagShift;
            }
            if chord.alt {
                flags |= CGEventFlags::CGEventFlagAlternate;
            }
            if chord.meta {
                flags |= CGEventFlags::CGEventFlagCommand;
            }
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| CuaError::Platform("CGEventSource::new failed".into()))?;
            let down = CGEvent::new_keyboard_event(src.clone(), keycode, true)
                .map_err(|_| CuaError::Platform("key down failed".into()))?;
            let up = CGEvent::new_keyboard_event(src, keycode, false)
                .map_err(|_| CuaError::Platform("key up failed".into()))?;
            if chord.has_modifiers() {
                down.set_flags(flags);
                up.set_flags(flags);
            }
            let _ = EventField::KEYBOARD_EVENT_AUTOREPEAT;
            down.post_to_pid(win.pid as i32);
            up.post_to_pid(win.pid as i32);
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("posted key '{}' to PID {}", req.key, win.pid),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn set_value(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let req = req.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&req.app, req.window_id.as_deref())?;
            let elem = find_ax_element_by_path(win.pid, &target.runtime_id)?;
            let attr = CFString::new("AXValue");
            let mut settable = false;
            let err = unsafe {
                AXUIElementIsAttributeSettable(elem, attr.as_concrete_TypeRef(), &mut settable)
            };
            if err != K_AX_ERROR_SUCCESS || !settable {
                unsafe { CFRelease(elem) };
                return Err(CuaError::InvalidArgument(format!(
                    "element_index {} AXValue is not settable",
                    target.index
                )));
            }
            let val = CFString::new(&req.value);
            let set_err = unsafe {
                AXUIElementSetAttributeValue(
                    elem,
                    attr.as_concrete_TypeRef(),
                    val.as_concrete_TypeRef() as CFTypeRef,
                )
            };
            unsafe { CFRelease(elem) };
            if set_err != K_AX_ERROR_SUCCESS {
                return Err(CuaError::Platform(format!(
                    "AXUIElementSetAttributeValue failed (AXError {set_err})"
                )));
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("set AXValue on element_index {}", target.index),
                note: None,
                snapshot: None,
            })
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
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
        tokio::task::spawn_blocking(move || {
            let win = resolve_mac_window(&app, window_id.as_deref())?;
            let elem = find_ax_element_by_path(win.pid, &target.runtime_id)?;
            let val = ax_copy_string(elem, "AXValue");
            unsafe { CFRelease(elem) };
            Ok(val)
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
    }

    async fn create_desktop(&self, name: Option<&str>) -> CuaResult<DesktopInfo> {
        let mut guard = self.virtual_display.lock().await;
        if let Some(existing) = guard.as_ref() {
            return Ok(DesktopInfo {
                name: existing.name.clone(),
                desktop_path: format!("display:{}", existing.display_id),
                active: true,
            });
        }
        if unsafe { dc_virtual_display_is_supported() } == 0 {
            return Err(CuaError::Unsupported(
                "CGVirtualDisplay is unavailable on this macOS version".into(),
            ));
        }
        let label = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("DeepSeek Code Desktop")
            .to_string();
        let c_name = std::ffi::CString::new(label.clone())
            .map_err(|_| CuaError::InvalidArgument("desktop name contains NUL byte".into()))?;
        let mut handle: *mut c_void = std::ptr::null_mut();
        let display_id = unsafe {
            dc_virtual_display_create(c_name.as_ptr(), 1440, 900, 60.0, &mut handle)
        };
        if display_id == 0 || handle.is_null() {
            return Err(CuaError::Platform(
                "failed to create macOS CGVirtualDisplay".into(),
            ));
        }
        let info = DesktopInfo {
            name: label.clone(),
            desktop_path: format!("display:{display_id}"),
            active: true,
        };
        *guard = Some(MacVirtualDisplay {
            name: label,
            display_id,
            handle: handle as usize,
            launched_pids: Vec::new(),
        });
        Ok(info)
    }

    async fn launch_in_desktop(
        &self,
        command: &str,
        args: &[String],
    ) -> CuaResult<LaunchedProcess> {
        let mut guard = self.virtual_display.lock().await;
        let vd = guard.as_mut().ok_or_else(|| {
            CuaError::InvalidArgument(
                "no active virtual display; call create_desktop first".into(),
            )
        })?;
        let cmd = command.trim();
        if cmd.is_empty() {
            return Err(CuaError::InvalidArgument("command is required".into()));
        }
        // Launch in background without stealing foreground focus (`open -g -a <app>`).
        let child = if cmd.ends_with(".app") || !cmd.contains('/') {
            let mut proc_cmd = std::process::Command::new("/usr/bin/open");
            proc_cmd.arg("-g").arg("-a").arg(cmd);
            if !args.is_empty() {
                proc_cmd.arg("--args").args(args);
            }
            proc_cmd.spawn()
        } else {
            std::process::Command::new(cmd).args(args).spawn()
        }
        .map_err(|e| CuaError::Platform(format!("failed to launch '{cmd}': {e}")))?;

        let pid = child.id();
        vd.launched_pids.push(pid);
        Ok(LaunchedProcess {
            pid,
            command: cmd.to_string(),
            desktop_path: format!("display:{}", vd.display_id),
        })
    }

    async fn close_desktop(&self, terminate_processes: bool) -> CuaResult<DesktopCloseOutcome> {
        let prev = self.virtual_display.lock().await.take();
        let Some(mut vd) = prev else {
            return Ok(DesktopCloseOutcome {
                closed: false,
                desktop_name: None,
                terminated_pids: Vec::new(),
            });
        };
        let mut terminated = Vec::new();
        if terminate_processes {
            for pid in vd.launched_pids.drain(..) {
                let _ = std::process::Command::new("/bin/kill")
                    .arg("-TERM")
                    .arg(pid.to_string())
                    .status();
                terminated.push(pid);
            }
        }
        let name = vd.name.clone();
        drop(vd);
        Ok(DesktopCloseOutcome {
            closed: true,
            desktop_name: Some(name),
            terminated_pids: terminated,
        })
    }
}
