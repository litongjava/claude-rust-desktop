//! Pure Rust Linux Computer Use backend using AT-SPI2 (via `zbus`) and X11 (via `x11rb`).

use crate::contract::{
    encode_bgra_to_png, render_ax_tree, validate_png_dimensions, ActionOutcome, AppSnapshot,
    AppSummary, ClickRequest, CuaError, CuaResult, DragRequest, ElementIdentity, ElementNode,
    MouseButton, ObserveRequest, PlatformBackend, PressKeyRequest, Rect, ScreenshotPayload,
    ScrollDirection, ScrollRequest, SecondaryActionRequest, SetValueRequest, TypeTextRequest,
    WindowSummary,
};
use async_trait::async_trait;
use std::collections::HashMap;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, ImageFormat, Window};
use x11rb::protocol::xtest::ConnectionExt as XTestExt;
use zbus::zvariant::OwnedObjectPath;

pub struct LinuxBackend;

impl LinuxBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for LinuxBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
struct X11WindowInfo {
    window: Window,
    pid: u32,
    title: String,
    wm_class: String,
    bounds: Rect,
}

fn atom(conn: &impl Connection, name: &[u8]) -> CuaResult<u32> {
    conn.intern_atom(false, name)
        .map_err(|e| CuaError::Platform(format!("intern_atom failed: {e}")))?
        .reply()
        .map(|r| r.atom)
        .map_err(|e| CuaError::Platform(format!("intern_atom reply failed: {e}")))
}

fn get_string_prop(conn: &impl Connection, win: Window, prop: u32) -> String {
    let Ok(cookie) = conn.get_property(false, win, prop, AtomEnum::ANY, 0, 1024) else {
        return String::new();
    };
    let Ok(reply) = cookie.reply() else {
        return String::new();
    };
    String::from_utf8_lossy(&reply.value)
        .trim_matches('\0')
        .to_string()
}

fn get_u32_prop(conn: &impl Connection, win: Window, prop: u32) -> Option<u32> {
    let reply = conn
        .get_property(false, win, prop, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    // Bind the value first: the iterator borrows `reply`, and a temporary in
    // the tail expression would outlive it.
    let value = reply.value32()?.next();
    value
}

fn list_x11_windows() -> CuaResult<Vec<X11WindowInfo>> {
    let (conn, screen_num) = x11rb::connect(None)
        .map_err(|e| CuaError::Platform(format!("X11 connect failed (is DISPLAY set?): {e}")))?;
    let root = conn.setup().roots[screen_num].root;
    let client_list_atom = atom(&conn, b"_NET_CLIENT_LIST")?;
    let net_wm_name = atom(&conn, b"_NET_WM_NAME")?;
    let net_wm_pid = atom(&conn, b"_NET_WM_PID")?;
    let wm_class_atom = atom(&conn, b"WM_CLASS")?;

    let reply = conn
        .get_property(false, root, client_list_atom, AtomEnum::WINDOW, 0, 4096)
        .map_err(|e| CuaError::Platform(format!("get _NET_CLIENT_LIST failed: {e}")))?
        .reply()
        .map_err(|e| CuaError::Platform(format!("_NET_CLIENT_LIST reply failed: {e}")))?;

    let mut out = Vec::new();
    let Some(ids) = reply.value32() else {
        return Ok(out);
    };
    for win in ids {
        let Ok(geom) = conn.get_geometry(win).and_then(|c| Ok(c.reply())) else {
            continue;
        };
        let Ok(geom) = geom else { continue };
        let Ok(trans) = conn
            .translate_coordinates(win, root, 0, 0)
            .and_then(|c| Ok(c.reply()))
        else {
            continue;
        };
        let Ok(trans) = trans else { continue };
        let bounds = Rect {
            x: trans.dst_x as i32,
            y: trans.dst_y as i32,
            width: geom.width as i32,
            height: geom.height as i32,
        };
        if !bounds.meets_screenshot_threshold() {
            continue;
        }
        let mut title = get_string_prop(&conn, win, net_wm_name);
        if title.is_empty() {
            title = get_string_prop(&conn, win, AtomEnum::WM_NAME.into());
        }
        let wm_class = get_string_prop(&conn, win, wm_class_atom);
        let pid = get_u32_prop(&conn, win, net_wm_pid).unwrap_or(0);
        out.push(X11WindowInfo {
            window: win,
            pid,
            title,
            wm_class,
            bounds,
        });
    }
    Ok(out)
}

fn resolve_x11_window(app: &str) -> CuaResult<X11WindowInfo> {
    let windows = list_x11_windows()?;
    let q = app.trim().to_ascii_lowercase();
    if let Ok(pid) = q.parse::<u32>() {
        if let Some(w) = windows.iter().find(|w| w.pid == pid) {
            return Ok(w.clone());
        }
    }
    for w in &windows {
        if w.wm_class.to_ascii_lowercase().contains(&q) || w.title.to_ascii_lowercase().contains(&q)
        {
            return Ok(w.clone());
        }
    }
    Err(CuaError::NotFound(format!(
        "no X11 window matching '{app}'"
    )))
}

fn capture_x11_window_png(win: Window, bounds: Rect) -> CuaResult<ScreenshotPayload> {
    let (conn, _) = x11rb::connect(None)
        .map_err(|e| CuaError::Platform(format!("X11 connect failed: {e}")))?;
    let w = u16::try_from(bounds.width)
        .map_err(|_| CuaError::Platform("window width out of u16 range".into()))?;
    let h = u16::try_from(bounds.height)
        .map_err(|_| CuaError::Platform("window height out of u16 range".into()))?;
    let img = conn
        .get_image(ImageFormat::Z_PIXMAP, win, 0, 0, w, h, u32::MAX)
        .map_err(|e| CuaError::Platform(format!("X11 GetImage failed: {e}")))?
        .reply()
        .map_err(|e| CuaError::Platform(format!("X11 GetImage reply failed: {e}")))?;
    let png_bytes = encode_bgra_to_png(w as u32, h as u32, &img.data)?;
    let (pw, ph) = validate_png_dimensions(&png_bytes)?;
    Ok(ScreenshotPayload {
        png_bytes,
        width: pw,
        height: ph,
        mime_type: "image/png".to_string(),
    })
}

async fn connect_atspi_bus() -> CuaResult<zbus::Connection> {
    let session = zbus::Connection::session()
        .await
        .map_err(|e| CuaError::Platform(format!("D-Bus session connect failed: {e}")))?;
    let proxy = zbus::Proxy::new(
        &session,
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
    )
    .await
    .map_err(|e| CuaError::Platform(format!("org.a11y.Bus proxy failed: {e}")))?;
    let addr: String = proxy
        .call("GetAddress", &())
        .await
        .map_err(|e| CuaError::Platform(format!("AT-SPI2 GetAddress failed: {e}")))?;
    zbus::connection::Builder::address(addr.as_str())
        .map_err(|e| CuaError::Platform(format!("invalid AT-SPI2 bus address: {e}")))?
        .build()
        .await
        .map_err(|e| CuaError::Platform(format!("AT-SPI2 bus connect failed: {e}")))
}

async fn walk_atspi_app(
    app_name: &str,
    win_bounds: Rect,
    max_nodes: usize,
    max_depth: usize,
) -> CuaResult<(Vec<ElementNode>, bool)> {
    let conn = connect_atspi_bus().await?;
    let root = zbus::Proxy::new(
        &conn,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/accessible/root",
        "org.a11y.atspi.Accessible",
    )
    .await
    .map_err(|e| CuaError::Platform(format!("AT-SPI2 root proxy failed: {e}")))?;

    let child_count: i32 = root.get_property("ChildCount").await.unwrap_or(0);
    let target_lower = app_name.to_ascii_lowercase();
    let mut matched: Option<(String, OwnedObjectPath)> = None;

    for idx in 0..child_count {
        let Ok((bus, path)): Result<(String, OwnedObjectPath), _> =
            root.call("GetChildAtIndex", &(idx,)).await
        else {
            continue;
        };
        let Ok(p) = zbus::Proxy::new(&conn, bus.as_str(), path.as_str(), "org.a11y.atspi.Accessible").await else {
            continue;
        };
        let name: String = p.get_property("Name").await.unwrap_or_default();
        if name.to_ascii_lowercase().contains(&target_lower) {
            matched = Some((bus, path));
            break;
        }
    }

    let Some((bus_name, root_path)) = matched else {
        return Ok((Vec::new(), false));
    };

    let mut nodes = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(String, OwnedObjectPath, usize)> = vec![(bus_name, root_path, 0)];

    while let Some((bus, path, depth)) = stack.pop() {
        if nodes.len() >= max_nodes {
            truncated = true;
            break;
        }
        if depth > max_depth {
            truncated = true;
            continue;
        }
        let Ok(acc) =
            zbus::Proxy::new(&conn, bus.as_str(), path.as_str(), "org.a11y.atspi.Accessible").await
        else {
            continue;
        };
        let name: String = acc.get_property("Name").await.unwrap_or_default();
        let role: String = acc.call("GetRoleName", &()).await.unwrap_or_else(|_| "element".into());
        let is_password = role.eq_ignore_ascii_case("password text");
        let count: i32 = acc.get_property("ChildCount").await.unwrap_or(0);

        let frame = if let Ok(comp) =
            zbus::Proxy::new(&conn, bus.as_str(), path.as_str(), "org.a11y.atspi.Component").await
        {
            if let Ok((x, y, w, h)) = comp.call::<_, _, (i32, i32, i32, i32)>("GetExtents", &(0u32,)).await {
                Rect {
                    x: x - win_bounds.x,
                    y: y - win_bounds.y,
                    width: w,
                    height: h,
                }
            } else {
                Rect::default()
            }
        } else {
            Rect::default()
        };

        let index = nodes.len();
        nodes.push(ElementNode {
            index,
            depth,
            role: role.clone(),
            name,
            value: None,
            automation_id: String::new(),
            runtime_id: format!("{bus}:{path}"),
            frame,
            actions: Vec::new(),
            focused: false,
            enabled: true,
            editable: role.contains("text") || role.contains("entry"),
            is_password,
        });

        if depth < max_depth {
            let mut children = Vec::new();
            for i in 0..count.min(256) {
                if let Ok((cbus, cpath)) = acc.call::<_, _, (String, OwnedObjectPath)>("GetChildAtIndex", &(i,)).await {
                    children.push((cbus, cpath));
                }
            }
            for (cbus, cpath) in children.into_iter().rev() {
                stack.push((cbus, cpath, depth + 1));
            }
        }
    }

    Ok((nodes, truncated))
}

#[async_trait]
impl PlatformBackend for LinuxBackend {
    fn platform_name(&self) -> &'static str {
        "linux"
    }

    async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        tokio::task::spawn_blocking(|| {
            let windows = list_x11_windows()?;
            let mut by_pid: HashMap<u32, AppSummary> = HashMap::new();
            for w in windows {
                let name = if !w.wm_class.is_empty() {
                    w.wm_class.clone()
                } else {
                    w.title.clone()
                };
                let entry = by_pid.entry(w.pid).or_insert_with(|| AppSummary {
                    name: name.clone(),
                    pid: w.pid,
                    bundle_id: None,
                    process_name: Some(name),
                    window_count: 0,
                });
                entry.window_count += 1;
            }
            Ok(by_pid.into_values().collect())
        })
        .await
        .map_err(|e| CuaError::Platform(format!("list_apps failed: {e}")))?
    }

    async fn list_windows(&self, _app: &str) -> CuaResult<Vec<WindowSummary>> {
        Err(CuaError::Unsupported(
            "list_windows is not supported on Linux; pass app directly to get_app_state".into(),
        ))
    }

    async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
        if req.window_id.is_some() {
            return Err(CuaError::Unsupported(
                "window_id targeting is not supported on Linux".into(),
            ));
        }
        let app_query = req.app.clone();
        let win = tokio::task::spawn_blocking(move || resolve_x11_window(&app_query))
            .await
            .map_err(|e| CuaError::Platform(format!("resolve_x11_window failed: {e}")))??;

        let mut notes = Vec::new();
        let (elements, tree_truncated, rendered_tree) = if req.include_ax {
            match walk_atspi_app(&req.app, win.bounds, req.effective_max_nodes(), req.max_tree_depth).await {
                Ok((els, trunc)) => {
                    let rendered = render_ax_tree(&els, req.text_limit, trunc);
                    (els, trunc, rendered)
                }
                Err(err) => {
                    notes.push(format!("AT-SPI2 tree unavailable: {err}"));
                    (Vec::new(), false, String::new())
                }
            }
        } else {
            (Vec::new(), false, String::new())
        };

        let screenshot = if req.include_screenshot {
            let w_id = win.window;
            let bounds = win.bounds;
            match tokio::task::spawn_blocking(move || capture_x11_window_png(w_id, bounds)).await {
                Ok(Ok(shot)) => Some(shot),
                Ok(Err(err)) => {
                    notes.push(format!("screenshot unavailable: {err}"));
                    None
                }
                Err(err) => {
                    notes.push(format!("screenshot task failed: {err}"));
                    None
                }
            }
        } else {
            None
        };

        Ok(AppSnapshot {
            app: if !win.wm_class.is_empty() {
                win.wm_class
            } else {
                win.title.clone()
            },
            pid: win.pid,
            window_id: format!("0x{:x}", win.window),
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
    }

    async fn click(
        &self,
        req: &ClickRequest,
        target: Option<&ElementIdentity>,
        window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        if let Some(ident) = target {
            if let Some((bus, path)) = ident.runtime_id.split_once(':') {
                if let Ok(conn) = connect_atspi_bus().await {
                    if let Ok(act) =
                        zbus::Proxy::new(&conn, bus, path, "org.a11y.atspi.Action").await
                    {
                        if act.call::<_, _, bool>("DoAction", &(0i32,)).await.is_ok() {
                            return Ok(ActionOutcome {
                                delivered: true,
                                summary: format!("invoked AT-SPI2 action 0 on element_index {}", ident.index),
                                note: None,
                                snapshot: None,
                            });
                        }
                    }
                }
            }
        }

        let bounds = match window_bounds {
            Some(b) => b,
            None => {
                let app_q = req.app.clone();
                tokio::task::spawn_blocking(move || resolve_x11_window(&app_q).map(|w| w.bounds))
                    .await
                    .map_err(|e| CuaError::Platform(e.to_string()))??
            }
        };
        let (rx, ry) = if let Some(ident) = target {
            ident.bounds.center()
        } else {
            (
                req.x.ok_or_else(|| CuaError::InvalidArgument("x required".into()))?,
                req.y.ok_or_else(|| CuaError::InvalidArgument("y required".into()))?,
            )
        };
        let abs_x = (bounds.x + rx) as i16;
        let abs_y = (bounds.y + ry) as i16;
        let detail = match req.button {
            MouseButton::Left => 1u8,
            MouseButton::Middle => 2u8,
            MouseButton::Right => 3u8,
        };
        let clicks = req.click_count.max(1);
        tokio::task::spawn_blocking(move || {
            let (conn, screen_num) = x11rb::connect(None)
                .map_err(|e| CuaError::Platform(format!("X11 connect failed: {e}")))?;
            let root = conn.setup().roots[screen_num].root;
            conn.xtest_fake_input(6, 0, 0, root, abs_x, abs_y, 0)
                .map_err(|e| CuaError::Platform(format!("XTEST MotionNotify failed: {e}")))?;
            for _ in 0..clicks {
                conn.xtest_fake_input(4, detail, 0, root, abs_x, abs_y, 0)
                    .map_err(|e| CuaError::Platform(format!("XTEST ButtonPress failed: {e}")))?;
                conn.xtest_fake_input(5, detail, 0, root, abs_x, abs_y, 0)
                    .map_err(|e| CuaError::Platform(format!("XTEST ButtonRelease failed: {e}")))?;
            }
            let _ = conn.flush();
            Ok::<_, CuaError>(())
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))??;

        Ok(ActionOutcome {
            delivered: true,
            summary: format!("clicked ({rx},{ry}) via X11 XTEST"),
            note: None,
            snapshot: None,
        })
    }

    async fn perform_secondary_action(
        &self,
        req: &SecondaryActionRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let (bus, path) = target.runtime_id.split_once(':').ok_or_else(|| {
            CuaError::StaleElement("missing AT-SPI2 runtime_id for secondary action".into())
        })?;
        let conn = connect_atspi_bus().await?;
        let act = zbus::Proxy::new(&conn, bus, path, "org.a11y.atspi.Action")
            .await
            .map_err(|e| CuaError::Platform(format!("AT-SPI2 Action proxy failed: {e}")))?;
        let count: i32 = act.get_property("NActions").await.unwrap_or(0);
        for i in 0..count {
            let name: String = act.call("GetName", &(i,)).await.unwrap_or_default();
            if name.eq_ignore_ascii_case(&req.action) {
                let _: bool = act
                    .call("DoAction", &(i,))
                    .await
                    .map_err(|e| CuaError::Platform(format!("AT-SPI2 DoAction failed: {e}")))?;
                return Ok(ActionOutcome {
                    delivered: true,
                    summary: format!("invoked AT-SPI2 action '{}' on element_index {}", req.action, target.index),
                    note: None,
                    snapshot: None,
                });
            }
        }
        Err(CuaError::InvalidArgument(format!(
            "'{}' is not a valid secondary action for element_index {}",
            req.action, target.index
        )))
    }

    async fn scroll(
        &self,
        req: &ScrollRequest,
        target: Option<&ElementIdentity>,
        window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        let bounds = match window_bounds {
            Some(b) => b,
            None => {
                let app_q = req.app.clone();
                tokio::task::spawn_blocking(move || resolve_x11_window(&app_q).map(|w| w.bounds))
                    .await
                    .map_err(|e| CuaError::Platform(e.to_string()))??
            }
        };
        let (rx, ry) = if let Some(ident) = target {
            ident.bounds.center()
        } else {
            (
                req.x.unwrap_or(bounds.width / 2),
                req.y.unwrap_or(bounds.height / 2),
            )
        };
        let abs_x = (bounds.x + rx) as i16;
        let abs_y = (bounds.y + ry) as i16;
        let button = match req.direction {
            ScrollDirection::Up => 4u8,
            ScrollDirection::Down => 5u8,
            ScrollDirection::Left => 6u8,
            ScrollDirection::Right => 7u8,
        };
        let steps = (req.pages * 3.0).round().max(1.0) as usize;
        tokio::task::spawn_blocking(move || {
            let (conn, screen_num) = x11rb::connect(None)
                .map_err(|e| CuaError::Platform(format!("X11 connect failed: {e}")))?;
            let root = conn.setup().roots[screen_num].root;
            let _ = conn.xtest_fake_input(6, 0, 0, root, abs_x, abs_y, 0);
            for _ in 0..steps {
                conn.xtest_fake_input(4, button, 0, root, abs_x, abs_y, 0)
                    .map_err(|e| CuaError::Platform(format!("XTEST scroll press failed: {e}")))?;
                conn.xtest_fake_input(5, button, 0, root, abs_x, abs_y, 0)
                    .map_err(|e| CuaError::Platform(format!("XTEST scroll release failed: {e}")))?;
            }
            let _ = conn.flush();
            Ok::<_, CuaError>(())
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))??;

        Ok(ActionOutcome {
            delivered: true,
            summary: format!("scrolled {:?} ({} steps) via X11 XTEST", req.direction, steps),
            note: None,
            snapshot: None,
        })
    }

    async fn drag(&self, req: &DragRequest, window_bounds: Rect) -> CuaResult<ActionOutcome> {
        let sx = (window_bounds.x + req.from_x) as i16;
        let sy = (window_bounds.y + req.from_y) as i16;
        let ex = (window_bounds.x + req.to_x) as i16;
        let ey = (window_bounds.y + req.to_y) as i16;
        tokio::task::spawn_blocking(move || {
            let (conn, screen_num) = x11rb::connect(None)
                .map_err(|e| CuaError::Platform(format!("X11 connect failed: {e}")))?;
            let root = conn.setup().roots[screen_num].root;
            conn.xtest_fake_input(6, 0, 0, root, sx, sy, 0)
                .map_err(|e| CuaError::Platform(e.to_string()))?;
            conn.xtest_fake_input(4, 1, 0, root, sx, sy, 0)
                .map_err(|e| CuaError::Platform(e.to_string()))?;
            conn.xtest_fake_input(6, 0, 0, root, ex, ey, 0)
                .map_err(|e| CuaError::Platform(e.to_string()))?;
            conn.xtest_fake_input(5, 1, 0, root, ex, ey, 0)
                .map_err(|e| CuaError::Platform(e.to_string()))?;
            let _ = conn.flush();
            Ok::<_, CuaError>(())
        })
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))??;

        Ok(ActionOutcome {
            delivered: true,
            summary: format!(
                "dragged from ({},{}) to ({},{}) via X11 XTEST",
                req.from_x, req.from_y, req.to_x, req.to_y
            ),
            note: None,
            snapshot: None,
        })
    }

    async fn type_text(&self, _req: &TypeTextRequest) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(
            "Linux type_text requires an editable element via set_value or X11 keymap mapping".into(),
        ))
    }

    async fn press_key(&self, _req: &PressKeyRequest) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(
            "Linux press_key requires X11 keysym-to-keycode mapping (not yet bound)".into(),
        ))
    }

    async fn set_value(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        let (bus, path) = target.runtime_id.split_once(':').ok_or_else(|| {
            CuaError::StaleElement("missing AT-SPI2 runtime_id for set_value".into())
        })?;
        let conn = connect_atspi_bus().await?;
        let editable = zbus::Proxy::new(&conn, bus, path, "org.a11y.atspi.EditableText")
            .await
            .map_err(|e| CuaError::Platform(format!("AT-SPI2 EditableText proxy failed: {e}")))?;
        let ok: bool = editable
            .call("SetTextContents", &(req.value.as_str(),))
            .await
            .map_err(|e| CuaError::Platform(format!("AT-SPI2 SetTextContents failed: {e}")))?;
        if !ok {
            return Err(CuaError::Platform("AT-SPI2 SetTextContents returned false".into()));
        }
        Ok(ActionOutcome {
            delivered: true,
            summary: format!("set value on element_index {} via AT-SPI2 EditableText", target.index),
            note: None,
            snapshot: None,
        })
    }

    async fn read_element_value(
        &self,
        _app: &str,
        _window_id: Option<&str>,
        target: &ElementIdentity,
    ) -> CuaResult<Option<String>> {
        if target.is_password {
            return Ok(None);
        }
        let Some((bus, path)) = target.runtime_id.split_once(':') else {
            return Ok(None);
        };
        let conn = connect_atspi_bus().await?;
        let text = zbus::Proxy::new(&conn, bus, path, "org.a11y.atspi.Text")
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?;
        let count: i32 = text.get_property("CharacterCount").await.unwrap_or(0);
        let content: String = text
            .call("GetText", &(0i32, count))
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?;
        Ok(Some(content))
    }
}
