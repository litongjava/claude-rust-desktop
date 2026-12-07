//! Session-scoped Computer Use state, snapshot cache, element identity verification,
//! and unified JSON tool dispatcher.

use crate::contract::{
    diff_ax_tree, is_denied_password_manager, render_ax_tree, validate_png_dimensions,
    ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult, DragRequest,
    ElementIdentity, MouseButton, ObserveRequest, PlatformBackend, PressKeyRequest, Rect,
    ScreenshotPayload, ScrollDirection, ScrollRequest, SecondaryActionRequest, SetValueRequest,
    TextLimit, TypeTextRequest, WindowSummary, DEFAULT_MAX_TREE_DEPTH, DEFAULT_MAX_TREE_NODES,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const SET_VALUE_VERIFY_TIMEOUT: Duration = Duration::from_millis(600);
const SET_VALUE_VERIFY_POLL: Duration = Duration::from_millis(60);

#[derive(Debug, Clone)]
struct CachedSnapshot {
    window_id: String,
    window_bounds: Rect,
    has_ax: bool,
    elements: HashMap<usize, ElementIdentity>,
    last_rendered_tree: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ToolDispatchResult {
    pub value: Value,
    pub screenshot: Option<ScreenshotPayload>,
}

pub struct CuaSession {
    backend: Arc<dyn PlatformBackend>,
    cache: Mutex<HashMap<String, CachedSnapshot>>,
    delegate_to_helper: bool,
}

impl CuaSession {
    pub fn new(backend: Arc<dyn PlatformBackend>) -> Self {
        Self {
            backend,
            cache: Mutex::new(HashMap::new()),
            delegate_to_helper: false,
        }
    }

    pub fn new_with_helper_delegation(backend: Arc<dyn PlatformBackend>) -> Self {
        Self {
            backend,
            cache: Mutex::new(HashMap::new()),
            delegate_to_helper: true,
        }
    }

    pub fn platform_name(&self) -> &'static str {
        self.backend.platform_name()
    }

    pub async fn reset(&self) {
        #[cfg(unix)]
        if self.delegate_to_helper {
            let _ = crate::ipc::try_reset_via_helper(&crate::ipc::default_socket_path()).await;
        }
        self.reset_local().await;
    }

    pub async fn reset_local(&self) {
        self.cache.lock().await.clear();
        let _ = self.backend.close_desktop(true).await;
    }

    fn cache_key(app: &str) -> String {
        app.trim().to_ascii_lowercase()
    }

    fn check_safety(app: &str) -> CuaResult<()> {
        if is_denied_password_manager(app) {
            return Err(CuaError::SafetyDenied(format!(
                "refusing to observe or interact with password manager '{app}'"
            )));
        }
        Ok(())
    }

    pub async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        let apps = self.backend.list_apps().await?;
        Ok(apps
            .into_iter()
            .filter(|a| {
                !is_denied_password_manager(&a.name)
                    && !a
                        .bundle_id
                        .as_deref()
                        .is_some_and(is_denied_password_manager)
                    && !a
                        .process_name
                        .as_deref()
                        .is_some_and(is_denied_password_manager)
            })
            .collect())
    }

    pub async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
        if app.trim().is_empty() {
            return Err(CuaError::InvalidArgument("app is required".into()));
        }
        Self::check_safety(app)?;
        self.backend.list_windows(app).await
    }

    pub async fn get_app_state(&self, req: ObserveRequest) -> CuaResult<AppSnapshot> {
        self.get_app_state_with_options(req, true).await
    }

    pub async fn get_app_state_with_options(
        &self,
        req: ObserveRequest,
        disable_diffing: bool,
    ) -> CuaResult<AppSnapshot> {
        req.validate()?;
        Self::check_safety(&req.app)?;

        let mut snapshot = self.backend.get_app_state(&req).await?;
        if is_denied_password_manager(&snapshot.app)
            || is_denied_password_manager(&snapshot.window_title)
        {
            return Err(CuaError::SafetyDenied(format!(
                "resolved window '{}' belongs to a protected password manager",
                snapshot.window_title
            )));
        }

        if let Some(shot) = &snapshot.screenshot {
            if let Err(err) = validate_png_dimensions(&shot.png_bytes) {
                snapshot.notes.push(format!("screenshot omitted: {err}"));
                snapshot.screenshot = None;
            }
        }

        if snapshot.include_ax && snapshot.rendered_tree.is_empty() && !snapshot.elements.is_empty() {
            snapshot.rendered_tree =
                render_ax_tree(&snapshot.elements, req.text_limit, snapshot.tree_truncated);
        }

        let key = Self::cache_key(&req.app);
        let mut cache = self.cache.lock().await;
        if req.include_ax {
            let full_tree = snapshot.rendered_tree.clone();
            if !disable_diffing {
                if let Some(prev) = cache
                    .get(&key)
                    .filter(|c| c.has_ax && c.window_id == snapshot.window_id)
                    .and_then(|c| c.last_rendered_tree.as_deref())
                {
                    snapshot.rendered_tree = diff_ax_tree(prev, &full_tree);
                    snapshot.notes.push(
                        "AX tree diffed against previous snapshot (pass disable_diffing: true for full tree)".into(),
                    );
                }
            }
            let elements = snapshot
                .elements
                .iter()
                .map(|node| (node.index, node.identity()))
                .collect();
            cache.insert(
                key,
                CachedSnapshot {
                    window_id: snapshot.window_id.clone(),
                    window_bounds: snapshot.window_bounds,
                    has_ax: true,
                    elements,
                    last_rendered_tree: Some(full_tree),
                },
            );
        } else {
            // Preserve prior AX element indexes if this screenshot is for the
            // same window so `getScreenshot()` does not force another AX walk.
            let preserve_existing = cache
                .get(&key)
                .is_some_and(|prev| prev.has_ax && prev.window_id == snapshot.window_id);
            if preserve_existing {
                if let Some(prev) = cache.get_mut(&key) {
                    prev.window_bounds = snapshot.window_bounds;
                }
            } else {
                cache.insert(
                    key,
                    CachedSnapshot {
                        window_id: snapshot.window_id.clone(),
                        window_bounds: snapshot.window_bounds,
                        has_ax: false,
                        elements: HashMap::new(),
                        last_rendered_tree: None,
                    },
                );
            }
        }
        Ok(snapshot)
    }

    async fn resolve_cached_element(
        &self,
        app: &str,
        element_index: usize,
    ) -> CuaResult<(ElementIdentity, String, Rect)> {
        let cache = self.cache.lock().await;
        let key = Self::cache_key(app);
        let entry = cache.get(&key).ok_or_else(|| {
            CuaError::StaleElement(format!(
                "no active snapshot for '{app}'; call get_app_state first"
            ))
        })?;
        if !entry.has_ax {
            return Err(CuaError::StaleElement(format!(
                "element indexes for '{app}' were invalidated by a screenshot-only observation; call get_app_state with include_ax=true"
            )));
        }
        let identity = entry.elements.get(&element_index).cloned().ok_or_else(|| {
            CuaError::StaleElement(format!(
                "element_index {element_index} not found in latest snapshot for '{app}'"
            ))
        })?;
        Ok((identity, entry.window_id.clone(), entry.window_bounds))
    }

    async fn cached_window(&self, app: &str) -> Option<(String, Rect)> {
        let cache = self.cache.lock().await;
        cache
            .get(&Self::cache_key(app))
            .map(|c| (c.window_id.clone(), c.window_bounds))
    }

    async fn invalidate_app(&self, app: &str) {
        self.cache.lock().await.remove(&Self::cache_key(app));
    }

    pub async fn click(&self, mut req: ClickRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.element_index.is_none() && (req.x.is_none() || req.y.is_none()) {
            return Err(CuaError::InvalidArgument(
                "click requires either element_index or both x and y".into(),
            ));
        }

        let (target, cached_win_id, cached_bounds) = if let Some(idx) = req.element_index {
            let (id, wid, bounds) = self.resolve_cached_element(&req.app, idx).await?;
            (Some(id), Some(wid), Some(bounds))
        } else {
            let cached = self.cached_window(&req.app).await;
            (None, cached.as_ref().map(|c| c.0.clone()), cached.map(|c| c.1))
        };

        if req.window_id.is_none() {
            req.window_id = cached_win_id;
        }

        let res = self
            .backend
            .click(&req, target.as_ref(), cached_bounds)
            .await;
        if matches!(res, Err(CuaError::UncertainDelivery(_))) {
            self.invalidate_app(&req.app).await;
        }
        res
    }

    pub async fn perform_secondary_action(
        &self,
        mut req: SecondaryActionRequest,
    ) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.action.trim().is_empty() {
            return Err(CuaError::InvalidArgument("action is required".into()));
        }
        let (target, wid, _) = self
            .resolve_cached_element(&req.app, req.element_index)
            .await?;
        if req.window_id.is_none() {
            req.window_id = Some(wid);
        }
        self.backend.perform_secondary_action(&req, &target).await
    }

    pub async fn scroll(&self, mut req: ScrollRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if !req.pages.is_finite() || req.pages <= 0.0 {
            return Err(CuaError::InvalidArgument(
                "pages must be a finite positive number".into(),
            ));
        }
        let (target, cached_win_id, cached_bounds) = if let Some(idx) = req.element_index {
            let (id, wid, bounds) = self.resolve_cached_element(&req.app, idx).await?;
            (Some(id), Some(wid), Some(bounds))
        } else {
            let cached = self.cached_window(&req.app).await;
            (None, cached.as_ref().map(|c| c.0.clone()), cached.map(|c| c.1))
        };
        if req.window_id.is_none() {
            req.window_id = cached_win_id;
        }
        self.backend
            .scroll(&req, target.as_ref(), cached_bounds)
            .await
    }

    pub async fn drag(&self, mut req: DragRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        let (wid, bounds) = match self.cached_window(&req.app).await {
            Some(pair) => pair,
            None => {
                let snap = self
                    .get_app_state(ObserveRequest {
                        app: req.app.clone(),
                        window_id: req.window_id.clone(),
                        include_ax: false,
                        include_screenshot: true,
                        max_tree_nodes: DEFAULT_MAX_TREE_NODES,
                        max_tree_depth: DEFAULT_MAX_TREE_DEPTH,
                        text_limit: TextLimit::default(),
                    })
                    .await?;
                (snap.window_id, snap.window_bounds)
            }
        };
        if req.window_id.is_none() {
            req.window_id = Some(wid);
        }
        self.backend.drag(&req, bounds).await
    }

    pub async fn type_text(&self, mut req: TypeTextRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.window_id.is_none() {
            req.window_id = self.cached_window(&req.app).await.map(|c| c.0);
        }
        self.backend.type_text(&req).await
    }

    pub async fn press_key(&self, mut req: PressKeyRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        if req.key.trim().is_empty() {
            return Err(CuaError::InvalidArgument("key is required".into()));
        }
        if req.window_id.is_none() {
            req.window_id = self.cached_window(&req.app).await.map(|c| c.0);
        }
        self.backend.press_key(&req).await
    }

    pub async fn set_value(&self, mut req: SetValueRequest) -> CuaResult<ActionOutcome> {
        Self::check_safety(&req.app)?;
        let (target, wid, _) = self
            .resolve_cached_element(&req.app, req.element_index)
            .await?;
        if req.window_id.is_none() {
            req.window_id = Some(wid);
        }

        let outcome = self.backend.set_value(&req, &target).await?;
        if target.is_password {
            return Ok(outcome);
        }

        // Verify written value by polling up to 600ms without rewriting.
        let deadline = Instant::now() + SET_VALUE_VERIFY_TIMEOUT;
        let mut last_seen: Option<String> = None;
        loop {
            match self
                .backend
                .read_element_value(&req.app, req.window_id.as_deref(), &target)
                .await
            {
                Ok(Some(actual)) => {
                    if actual == req.value {
                        return Ok(outcome);
                    }
                    last_seen = Some(actual);
                }
                Ok(None) => return Ok(outcome),
                Err(_) if Instant::now() < deadline => {}
                Err(err) => {
                    return Err(CuaError::VerificationFailed(format!(
                        "set_value write accepted, but verification read-back failed ({err}); observe again before retrying"
                    )));
                }
            }
            if Instant::now() >= deadline {
                return Err(CuaError::VerificationFailed(format!(
                    "set_value verification mismatch: expected {:?}, observed {:?}; observe again before retrying",
                    req.value, last_seen
                )));
            }
            tokio::time::sleep(SET_VALUE_VERIFY_POLL).await;
        }
    }

    /// Polls lightweight AX-only state (`include_screenshot: false`) until the tree
    /// holds steady for `settle_ms` or `timeout_ms` expires.
    pub async fn wait_for_settled_state(
        &self,
        app: &str,
        window_id: Option<String>,
        settle_ms: u64,
        timeout_ms: u64,
    ) -> CuaResult<AppSnapshot> {
        let settle = Duration::from_millis(settle_ms.max(50));
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
        let mut last_tree: Option<String> = None;
        let mut stable_since = Instant::now();

        loop {
            let snap = self
                .get_app_state(ObserveRequest {
                    app: app.to_string(),
                    window_id: window_id.clone(),
                    include_ax: true,
                    include_screenshot: false,
                    max_tree_nodes: DEFAULT_MAX_TREE_NODES,
                    max_tree_depth: DEFAULT_MAX_TREE_DEPTH,
                    text_limit: TextLimit::default(),
                })
                .await?;
            if last_tree.as_deref() == Some(snap.rendered_tree.as_str()) {
                if stable_since.elapsed() >= settle {
                    return Ok(snap);
                }
            } else {
                last_tree = Some(snap.rendered_tree.clone());
                stable_since = Instant::now();
            }
            if Instant::now() >= deadline {
                return Ok(snap);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    /// Unified JSON tool dispatcher shared by QuickJS (`cua_js`), CLI (`dcl cua call`),
    /// and stdio MCP (`dcl cua mcp`).
    pub async fn dispatch_tool(
        &self,
        name: &str,
        args: &Value,
    ) -> CuaResult<ToolDispatchResult> {
        #[cfg(unix)]
        if self.delegate_to_helper {
            if let Some(res) =
                crate::ipc::try_dispatch_via_helper(&crate::ipc::default_socket_path(), name, args)
                    .await
            {
                return res;
            }
        }
        self.dispatch_tool_local(name, args).await
    }

    /// Executes a tool directly against this process's local `PlatformBackend`.
    pub async fn dispatch_tool_local(
        &self,
        name: &str,
        args: &Value,
    ) -> CuaResult<ToolDispatchResult> {
        match name {
            "list_apps" => {
                let apps = self.list_apps().await?;
                Ok(ToolDispatchResult {
                    value: json!({ "platform": self.platform_name(), "apps": apps }),
                    screenshot: None,
                })
            }
            "list_windows" => {
                let app = req_str(args, "app")?;
                let windows = self.list_windows(app).await?;
                Ok(ToolDispatchResult {
                    value: json!({ "app": app, "windows": windows }),
                    screenshot: None,
                })
            }
            "get_app_state" => {
                let req = ObserveRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    include_ax: args
                        .get("include_ax")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    include_screenshot: args
                        .get("include_screenshot")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    max_tree_nodes: args
                        .get("max_tree_nodes")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(DEFAULT_MAX_TREE_NODES),
                    max_tree_depth: args
                        .get("max_tree_depth")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(DEFAULT_MAX_TREE_DEPTH),
                    text_limit: TextLimit::from_json(args.get("text_limit"))?,
                };
                let disable_diffing = args
                    .get("disable_diffing")
                    .or_else(|| args.get("disableDiffing"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut snap = self.get_app_state_with_options(req, disable_diffing).await?;
                let screenshot = snap.screenshot.take();
                Ok(ToolDispatchResult {
                    value: snapshot_to_json(&snap, screenshot.as_ref()),
                    screenshot,
                })
            }
            "click" => {
                let button = match args.get("button").and_then(Value::as_str) {
                    None | Some("left") => MouseButton::Left,
                    Some("right") => MouseButton::Right,
                    Some("middle") => MouseButton::Middle,
                    Some(other) => {
                        return Err(CuaError::InvalidArgument(format!(
                            "unknown mouse button '{other}'"
                        )))
                    }
                };
                let req = ClickRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: opt_usize(args, "element_index")?,
                    x: opt_i32(args, "x")?,
                    y: opt_i32(args, "y")?,
                    button,
                    click_count: args
                        .get("click_count")
                        .and_then(Value::as_u64)
                        .unwrap_or(1) as u32,
                };
                outcome_to_dispatch(self.click(req).await?)
            }
            "perform_secondary_action" => {
                let req = SecondaryActionRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: req_usize(args, "element_index")?,
                    action: req_str(args, "action")?.to_string(),
                };
                outcome_to_dispatch(self.perform_secondary_action(req).await?)
            }
            "scroll" => {
                let direction = match req_str(args, "direction")? {
                    "up" => ScrollDirection::Up,
                    "down" => ScrollDirection::Down,
                    "left" => ScrollDirection::Left,
                    "right" => ScrollDirection::Right,
                    other => {
                        return Err(CuaError::InvalidArgument(format!(
                            "unknown scroll direction '{other}'"
                        )))
                    }
                };
                let req = ScrollRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: opt_usize(args, "element_index")?,
                    x: opt_i32(args, "x")?,
                    y: opt_i32(args, "y")?,
                    direction,
                    pages: args.get("pages").and_then(Value::as_f64).unwrap_or(1.0),
                };
                outcome_to_dispatch(self.scroll(req).await?)
            }
            "drag" => {
                let req = DragRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    from_x: req_i32(args, "from_x")?,
                    from_y: req_i32(args, "from_y")?,
                    to_x: req_i32(args, "to_x")?,
                    to_y: req_i32(args, "to_y")?,
                };
                outcome_to_dispatch(self.drag(req).await?)
            }
            "type_text" => {
                let req = TypeTextRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    text: req_str(args, "text")?.to_string(),
                };
                outcome_to_dispatch(self.type_text(req).await?)
            }
            "press_key" => {
                let req = PressKeyRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    key: req_str(args, "key")?.to_string(),
                };
                outcome_to_dispatch(self.press_key(req).await?)
            }
            "set_value" => {
                let req = SetValueRequest {
                    app: req_str(args, "app")?.to_string(),
                    window_id: opt_str(args, "window_id"),
                    element_index: req_usize(args, "element_index")?,
                    value: req_str(args, "value")?.to_string(),
                };
                outcome_to_dispatch(self.set_value(req).await?)
            }
            "wait_for_settled_state" => {
                let app = req_str(args, "app")?;
                let window_id = opt_str(args, "window_id");
                let settle_ms = args
                    .get("settle_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(150);
                let timeout_ms = args
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(2000);
                let snap = self
                    .wait_for_settled_state(app, window_id, settle_ms, timeout_ms)
                    .await?;
                Ok(ToolDispatchResult {
                    value: snapshot_to_json(&snap, None),
                    screenshot: None,
                })
            }
            "create_desktop" => {
                let name = opt_str(args, "name");
                let info = self.backend.create_desktop(name.as_deref()).await?;
                self.cache.lock().await.clear();
                Ok(ToolDispatchResult {
                    value: serde_json::to_value(info).unwrap_or_else(|_| json!({})),
                    screenshot: None,
                })
            }
            "launch_in_desktop" => {
                let command = req_str(args, "command")?;
                Self::check_safety(command)?;
                let cmd_args: Vec<String> = args
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let launched = self.backend.launch_in_desktop(command, &cmd_args).await?;
                Ok(ToolDispatchResult {
                    value: serde_json::to_value(launched).unwrap_or_else(|_| json!({})),
                    screenshot: None,
                })
            }
            "close_desktop" => {
                let terminate = args
                    .get("terminate_processes")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let outcome = self.backend.close_desktop(terminate).await?;
                self.cache.lock().await.clear();
                Ok(ToolDispatchResult {
                    value: serde_json::to_value(outcome).unwrap_or_else(|_| json!({})),
                    screenshot: None,
                })
            }
            "diagnostics" | "check_permissions" => {
                let report = self.backend.diagnostics().await?;
                Ok(ToolDispatchResult {
                    value: report,
                    screenshot: None,
                })
            }
            "request_permission" => {
                let kind = args
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("accessibility");
                let report = self.backend.request_permission(kind).await?;
                Ok(ToolDispatchResult {
                    value: report,
                    screenshot: None,
                })
            }
            other => Err(CuaError::InvalidArgument(format!(
                "unknown computer-use tool '{other}'"
            ))),
        }
    }
}

fn outcome_to_dispatch(mut outcome: ActionOutcome) -> CuaResult<ToolDispatchResult> {
    let screenshot = outcome
        .snapshot
        .as_mut()
        .and_then(|snap| snap.screenshot.take());
    let snap_json = outcome
        .snapshot
        .as_ref()
        .map(|s| snapshot_to_json(s, screenshot.as_ref()));
    Ok(ToolDispatchResult {
        value: json!({
            "delivered": outcome.delivered,
            "summary": outcome.summary,
            "note": outcome.note,
            "snapshot": snap_json,
        }),
        screenshot,
    })
}

fn snapshot_to_json(snap: &AppSnapshot, screenshot: Option<&ScreenshotPayload>) -> Value {
    json!({
        "app": snap.app,
        "pid": snap.pid,
        "window_id": snap.window_id,
        "window_title": snap.window_title,
        "window_bounds": snap.window_bounds,
        "include_ax": snap.include_ax,
        "include_screenshot": snap.include_screenshot,
        "has_screenshot": screenshot.is_some(),
        "screenshot_size": screenshot.map(|s| json!({ "width": s.width, "height": s.height })),
        "tree_truncated": snap.tree_truncated,
        "element_count": snap.elements.len(),
        "rendered_tree": snap.rendered_tree,
        "notes": snap.notes,
    })
}

fn req_str<'a>(args: &'a Value, key: &str) -> CuaResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' string is required")))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn opt_usize(args: &Value, key: &str) -> CuaResult<Option<usize>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(|v| Some(v as usize))
            .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' must be a non-negative integer"))),
        Some(Value::String(s)) => s
            .parse::<usize>()
            .map(Some)
            .map_err(|_| CuaError::InvalidArgument(format!("'{key}' must be a non-negative integer"))),
        Some(_) => Err(CuaError::InvalidArgument(format!(
            "'{key}' must be a non-negative integer"
        ))),
    }
}

fn req_usize(args: &Value, key: &str) -> CuaResult<usize> {
    opt_usize(args, key)?
        .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' integer is required")))
}

fn opt_i32(args: &Value, key: &str) -> CuaResult<Option<i32>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' must be an integer"))),
        Some(_) => Err(CuaError::InvalidArgument(format!("'{key}' must be an integer"))),
    }
}

fn req_i32(args: &Value, key: &str) -> CuaResult<i32> {
    opt_i32(args, key)?
        .ok_or_else(|| CuaError::InvalidArgument(format!("'{key}' integer is required")))
}
