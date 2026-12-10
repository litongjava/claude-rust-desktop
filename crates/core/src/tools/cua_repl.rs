//! On-demand internal Computer Use JS REPL tools (`cua_js` and `cua_js_reset`).
//!
//! Uses the embedded QuickJS `ReplSession` (`crates/toolscript`) bound directly to
//! the cross-platform Rust `CuaSession` (`crates/computer-use`), avoiding exporting
//! 10+ discrete MCP tools into the model context while preserving JS variables and
//! Accessibility `element_index` state across calls.

use super::ToolDefinition;
use anyhow::{anyhow, Result};
use base64::Engine as _;
use deepseek_code_computer_use::{CuaSession, ScreenshotPayload};
use deepseek_code_toolscript::{
    Cancellation, ReplSession, ToolCallError, ToolCallHandler, ToolCallRequest, ToolScriptLimits,
};
use once_cell::sync::OnceCell;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const CUA_JS_NAME: &str = "cua_js";
pub const CUA_JS_RESET_NAME: &str = "cua_js_reset";

const CUA_PRELUDE_JS: &str = r#"
(() => {
  const baseWrite = globalThis.nodeRepl.write;
  const call = globalThis.tools.call;

  async function emitImage(opts) {
    if (!opts || typeof opts !== 'object') {
      throw new Error('emitImage requires { base64, mimeType? }');
    }
    const base64 = typeof opts.base64 === 'string' ? opts.base64 : '';
    if (!base64) {
      throw new Error('emitImage requires non-empty base64 string');
    }
    return await call('__emit_image', {
      base64,
      mime_type: typeof opts.mimeType === 'string' ? opts.mimeType : 'image/png',
    });
  }

  function compact(obj) {
    const out = {};
    for (const key of Object.keys(obj)) {
      if (obj[key] !== undefined) out[key] = obj[key];
    }
    return out;
  }

  function bindApp(appName, defaultWindowId) {
    const resolveWid = (opts) => (opts && opts.windowId) || defaultWindowId || undefined;
    return Object.freeze({
      app: appName,
      windowId: defaultWindowId || null,
      async listWindows() {
        return await call('list_windows', { app: appName });
      },
      async getState(opts = {}) {
        return await call('get_app_state', compact({
          app: appName,
          window_id: resolveWid(opts),
          include_ax: opts.includeAX !== undefined ? opts.includeAX : (opts.include_ax !== undefined ? opts.include_ax : true),
          include_screenshot: opts.includeScreenshot !== undefined ? opts.includeScreenshot : (opts.include_screenshot !== undefined ? opts.include_screenshot : true),
          disable_diffing: opts.disableDiffing !== undefined ? opts.disableDiffing : opts.disable_diffing,
          max_tree_nodes: opts.maxTreeNodes || opts.max_tree_nodes,
          max_tree_depth: opts.maxTreeDepth || opts.max_tree_depth,
          text_limit: opts.textLimit || opts.text_limit,
        }));
      },
      async getAXState(opts = {}) {
        return await this.getState({ ...opts, includeAX: true, includeScreenshot: false });
      },
      async getScreenshot(opts = {}) {
        return await this.getState({ ...opts, includeAX: opts.includeAX === true, includeScreenshot: true });
      },
      async getAXStateAndScreenshot(opts = {}) {
        return await this.getState({ ...opts, includeAX: true, includeScreenshot: true });
      },
      async findElements(query, opts = {}) {
        const snap = await this.getAXState({ ...opts, disableDiffing: true });
        const tree = typeof snap.rendered_tree === 'string' ? snap.rendered_tree : '';
        const q = String(query || '').trim().toLowerCase();
        const matches = [];
        for (const rawLine of tree.split('\n')) {
          const line = rawLine.trim();
          const m = line.match(/^\[(\d+)\]\s+(\S+)(.*)$/);
          if (!m) continue;
          if (!q || line.toLowerCase().includes(q)) {
            matches.push({
              index: Number(m[1]),
              role: m[2],
              line,
            });
          }
        }
        return matches;
      },
      async click(target, opts = {}) {
        const payload = compact({
          app: appName,
          window_id: resolveWid(opts),
          button: opts.button || 'left',
          click_count: opts.clickCount || opts.click_count || 1,
        });
        if (typeof target === 'number') {
          payload.element_index = target;
        } else if (Array.isArray(target) && target.length >= 2) {
          payload.x = target[0];
          payload.y = target[1];
        } else if (target && typeof target === 'object') {
          if (target.element_index !== undefined) payload.element_index = target.element_index;
          if (target.x !== undefined) payload.x = target.x;
          if (target.y !== undefined) payload.y = target.y;
        }
        return await call('click', payload);
      },
      async performSecondaryAction(elementIndex, action, opts = {}) {
        return await call('perform_secondary_action', compact({
          app: appName,
          window_id: resolveWid(opts),
          element_index: elementIndex,
          action,
        }));
      },
      async scroll(direction, opts = {}) {
        return await call('scroll', compact({
          app: appName,
          window_id: resolveWid(opts),
          direction,
          pages: opts.pages !== undefined ? opts.pages : 1.0,
          element_index: opts.elementIndex !== undefined ? opts.elementIndex : opts.element_index,
          x: opts.x,
          y: opts.y,
        }));
      },
      async drag(fromX, fromY, toX, toY, opts = {}) {
        return await call('drag', compact({
          app: appName,
          window_id: resolveWid(opts),
          from_x: fromX,
          from_y: fromY,
          to_x: toX,
          to_y: toY,
        }));
      },
      async typeText(text, opts = {}) {
        return await call('type_text', compact({
          app: appName,
          window_id: resolveWid(opts),
          text: String(text),
        }));
      },
      async pressKey(key, opts = {}) {
        return await call('press_key', compact({
          app: appName,
          window_id: resolveWid(opts),
          key: String(key),
        }));
      },
      async setValue(elementIndex, value, opts = {}) {
        return await call('set_value', compact({
          app: appName,
          window_id: resolveWid(opts),
          element_index: elementIndex,
          value: String(value),
        }));
      },
      async waitForSettledState(opts = {}) {
        return await call('wait_for_settled_state', compact({
          app: appName,
          window_id: resolveWid(opts),
          settle_ms: opts.settleMs || opts.settle_ms || 150,
          timeout_ms: opts.timeoutMs || opts.timeout_ms || 2000,
        }));
      },
    });
  }

  globalThis.nodeRepl = Object.freeze({
    write: baseWrite,
    emitImage,
  });

  globalThis.setTimeout = function setTimeout(fn, ms = 0, ...args) {
    call('__sleep', { ms: Number(ms) || 0 }).then(() => {
      if (typeof fn === 'function') fn(...args);
    });
    return 0;
  };

  globalThis.cua = Object.freeze({
    async sleep(ms = 0) {
      return await call('__sleep', { ms: Number(ms) || 0 });
    },
    async diagnostics() {
      return await call('diagnostics', {});
    },
    async requestPermission(kind = 'accessibility') {
      return await call('request_permission', { kind });
    },
    async listApps() {
      return await call('list_apps', {});
    },
    async listWindows(app) {
      return await call('list_windows', { app });
    },
    async getApp(app, opts = {}) {
      let appName = app;
      let mergedOpts = opts && typeof opts === 'object' ? { ...opts } : {};
      if (app && typeof app === 'object') {
        appName = app.name || app.app;
        mergedOpts = { ...app, ...mergedOpts };
      }
      if (typeof appName !== 'string' || !appName.trim()) {
        throw new TypeError('cua.getApp(name, opts?) requires a non-empty app name string');
      }
      await call('__assert_app_allowed', { app: appName });
      const handle = bindApp(appName, mergedOpts.windowId || mergedOpts.window_id);
      if (mergedOpts.initialState === true) {
        await handle.getAXState(mergedOpts);
      }
      return handle;
    },
    async waitForSettledState(app, opts = {}) {
      return await call('wait_for_settled_state', compact({
        app,
        window_id: opts.windowId || opts.window_id,
        settle_ms: opts.settleMs || opts.settle_ms || 150,
        timeout_ms: opts.timeoutMs || opts.timeout_ms || 2000,
      }));
    },
    async createDesktop(name) {
      return await call('create_desktop', compact({ name }));
    },
    async launchInDesktop(command, args = []) {
      return await call('launch_in_desktop', compact({ command, args }));
    },
    async closeDesktop(opts = {}) {
      return await call('close_desktop', compact({
        terminate_processes: opts.terminateProcesses !== undefined ? opts.terminateProcesses : opts.terminate_processes,
      }));
    },
  });
})();
"#;

struct CuaToolHandler {
    session: Arc<CuaSession>,
    latest_screenshot: Arc<Mutex<Option<ScreenshotPayload>>>,
}

#[async_trait::async_trait]
impl ToolCallHandler for CuaToolHandler {
    async fn call(
        &self,
        request: ToolCallRequest,
        _cancellation: Cancellation,
    ) -> std::result::Result<Value, ToolCallError> {
        if request.name == "__sleep" {
            let ms = request
                .args
                .get("ms")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(30_000);
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            return Ok(json!({ "slept_ms": ms }));
        }

        if request.name == "__assert_app_allowed" {
            let app = request
                .args
                .get("app")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if deepseek_code_computer_use::contract::is_denied_password_manager(app) {
                return Err(ToolCallError::new(
                    "safety_denied",
                    format!(
                        "safety denial: refusing to observe or interact with password manager '{app}'"
                    ),
                ));
            }
            return Ok(json!({ "allowed": true }));
        }

        if request.name == "__emit_image" {
            let b64 = request
                .args
                .get("base64")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolCallError::new("invalid_args", "base64 string required"))?;
            let mime = request
                .args
                .get("mime_type")
                .and_then(Value::as_str)
                .unwrap_or("image/png")
                .to_string();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| ToolCallError::new("invalid_args", format!("invalid base64: {e}")))?;
            *self.latest_screenshot.lock().unwrap() = Some(ScreenshotPayload {
                png_bytes: bytes,
                width: 0,
                height: 0,
                mime_type: mime,
            });
            return Ok(json!({ "emitted": true }));
        }

        match self.session.dispatch_tool(&request.name, &request.args).await {
            Ok(res) => {
                if let Some(shot) = res.screenshot {
                    *self.latest_screenshot.lock().unwrap() = Some(shot);
                }
                Ok(res.value)
            }
            Err(err) => {
                let msg = err.to_string();
                if matches!(err, deepseek_code_computer_use::CuaError::PermissionDenied(_))
                    && !msg.contains("dcl cua setup")
                {
                    Err(ToolCallError::new(
                        "permission_required",
                        format!("{msg}. Run `dcl cua setup` in a local terminal to authorize Computer Use."),
                    ))
                } else {
                    Err(ToolCallError::new("cua_error", msg))
                }
            }
        }
    }
}

pub struct CuaReplRuntime {
    session: Arc<CuaSession>,
    repl: ReplSession,
    latest_screenshot: Arc<Mutex<Option<ScreenshotPayload>>>,
}

impl CuaReplRuntime {
    pub fn new(session: Arc<CuaSession>) -> Result<Self> {
        let latest_screenshot = Arc::new(Mutex::new(None));
        let handler = Arc::new(CuaToolHandler {
            session: session.clone(),
            latest_screenshot: latest_screenshot.clone(),
        });
        let limits = ToolScriptLimits::default();
        let repl = ReplSession::new(handler, limits, Some(CUA_PRELUDE_JS.to_string()))
            .map_err(|e| anyhow!("failed to initialize CUA QuickJS REPL: {e}"))?;
        Ok(Self {
            session,
            repl,
            latest_screenshot,
        })
    }

    pub async fn eval(&self, code: &str, timeout_ms: Option<u64>) -> Result<Value> {
        *self.latest_screenshot.lock().unwrap() = None;
        let timeout = timeout_ms.map(Duration::from_millis);
        match self
            .repl
            .eval(code.to_string(), timeout, Cancellation::new())
            .await
        {
            Ok(outcome) => {
                let screenshot = self.latest_screenshot.lock().unwrap().take();
                let mut screenshot_path: Option<String> = None;
                let mut mime_type: Option<String> = None;
                if let Some(shot) = screenshot {
                    let directory = crate::data_layout::DataLayout::from_root(
                        &crate::runtime::resolve_default_data_dir()?,
                    )
                    .screenshots();
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes);
                    let (saved_path, saved_mime) = super::screenshot_file::save(&directory, &b64)?;
                    screenshot_path = Some(saved_path);
                    mime_type = Some(saved_mime.to_string());
                }
                Ok(json!({
                    "success": true,
                    "output": outcome.output,
                    "value": outcome.value,
                    "tool_calls": outcome.tool_calls,
                    "fresh_vm": outcome.fresh_vm,
                    "screenshot_path": screenshot_path,
                    "mime_type": mime_type,
                }))
            }
            Err(err) => Ok(json!({
                "success": false,
                "is_error": true,
                "error": err.to_string(),
            })),
        }
    }

    pub async fn reset(&self) -> Result<Value> {
        *self.latest_screenshot.lock().unwrap() = None;
        self.session.reset().await;
        self.repl
            .reset()
            .await
            .map_err(|e| anyhow!("failed to reset CUA REPL: {e}"))?;
        Ok(json!({
            "success": true,
            "message": "CUA QuickJS REPL and Accessibility snapshot cache reset."
        }))
    }
}

static GLOBAL_CUA_REPL: OnceCell<CuaReplRuntime> = OnceCell::new();

fn global_runtime() -> Result<&'static CuaReplRuntime> {
    GLOBAL_CUA_REPL.get_or_try_init(|| {
        let session = Arc::new(deepseek_code_computer_use::new_session());
        CuaReplRuntime::new(session)
    })
}

pub fn definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            summary: Some("Run stateful JavaScript to observe and control desktop apps via native Accessibility Computer Use".into()),
            name: CUA_JS_NAME.to_string(),
            description: "Run stateful JavaScript inside an embedded QuickJS REPL bound to native cross-platform Computer Use (`cua.*`).\n\
Plain JavaScript (ES2020+, top-level await, JSON/Math/RegExp/data processing) also runs directly inside this isolated sandbox (no filesystem, network, or process access).\n\
Use `cua.diagnostics()` (check OS permissions & screen lock), `cua.listApps()` (returns `{ apps: [...] }`), `cua.listWindows(app)` (returns `{ windows: [...] }`), `cua.sleep(ms)` (or `setTimeout`), `var app = await cua.getApp(name, { windowId? })`, `await app.listWindows()`, `await app.getAXState(opts?)` (fast, no screenshot; returns `rendered_tree`; options `disableDiffing: true` for the full tree instead of a diff against the last snapshot, `textLimit: <chars>|'max'` to keep long element text such as a terminal's contents, `maxTreeNodes`, `maxTreeDepth`), `await app.findElements(query)`, `await app.getScreenshot()` (attaches image automatically without clearing AX indexes; returned snapshot has `window_id`, `window_bounds`, `screenshot_size`, `notes`), `await app.click(elementIndex)`, `await app.setValue(elementIndex, text)`, `await app.typeText(text)`, `await app.pressKey(key)`, `await app.scroll(dir)`, `await app.drag(...)`, and `await app.waitForSettledState()`.\n\
On Windows, you can isolate GUI work off-screen without disturbing the user's primary desktop via `await cua.createDesktop()`, `await cua.launchInDesktop('mspaint.exe')`, and `await cua.closeDesktop()`.\n\
Top-level `var` bindings and Accessibility `element_index` snapshots persist across calls until `cua_js_reset`. Use `nodeRepl.write(value)` for concise output. Screenshots captured during execution are automatically attached as image content.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "JavaScript code to evaluate in the persistent CUA QuickJS REPL (top-level await supported)."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 100,
                        "description": "Optional per-evaluation timeout in milliseconds."
                    }
                },
                "required": ["code"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            summary: Some("Reset the persistent Computer Use JS REPL and clear cached UI element snapshots".into()),
            name: CUA_JS_RESET_NAME.to_string(),
            description: "Discard all JavaScript bindings in `cua_js` and clear cached Accessibility element snapshots.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
    ]
}

pub async fn execute_cua_js(input: Value) -> Result<Value> {
    let code = input["code"]
        .as_str()
        .ok_or_else(|| anyhow!("code is required"))?;
    let timeout_ms = input.get("timeout_ms").and_then(Value::as_u64);
    global_runtime()?.eval(code, timeout_ms).await
}

pub async fn execute_cua_js_reset(_input: Value) -> Result<Value> {
    global_runtime()?.reset().await
}

/// Format a `cua_js` or `cua_js_reset` JSON result into clean plain text,
/// stripping metadata/null fields (`fresh_vm`, `tool_calls`, `mime_type`, etc.).
/// Returns `None` if `value` is not a recognized CUA result object.
pub fn format_cua_result_text(value: &Value, include_screenshot_path: bool) -> Option<String> {
    let obj = value.as_object()?;
    let is_error = obj.get("is_error").and_then(Value::as_bool) == Some(true)
        || obj.get("success").and_then(Value::as_bool) == Some(false);
    if is_error {
        if let Some(err) = obj.get("error").and_then(Value::as_str) {
            let trimmed = err.trim();
            if !trimmed.is_empty() {
                return Some(if trimmed.starts_with("Error:") {
                    trimmed.to_owned()
                } else {
                    format!("Error: {trimmed}")
                });
            }
        }
        return None;
    }

    // `cua_js_reset` returns `{ "success": true, "message": "..." }`.
    if let Some(message) = obj.get("message").and_then(Value::as_str) {
        if !obj.contains_key("output") && !obj.contains_key("value") {
            return Some(message.trim_end().to_owned());
        }
    }

    // Require at least one `cua_js` payload field so arbitrary JSON objects are untouched.
    if !obj.contains_key("output")
        && !obj.contains_key("value")
        && !obj.contains_key("screenshot_path")
    {
        return None;
    }

    let mut sections: Vec<String> = Vec::new();
    if let Some(lines) = obj.get("output").and_then(Value::as_array) {
        let joined = lines
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.as_str().to_owned()),
                Value::Null => None,
                other => Some(other.to_string()),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let trimmed = joined.trim_end();
        if !trimmed.is_empty() {
            sections.push(trimmed.to_owned());
        }
    }

    if let Some(ret) = obj.get("value").filter(|v| !v.is_null()) {
        let rendered = match ret {
            Value::String(s) => s.trim_end().to_owned(),
            Value::Number(_) | Value::Bool(_) => ret.to_string(),
            other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
        };
        if !rendered.is_empty() {
            if sections.is_empty() {
                sections.push(rendered);
            } else if rendered.contains('\n') {
                sections.push(format!("Return:\n{rendered}"));
            } else {
                sections.push(format!("=> {rendered}"));
            }
        }
    }

    if let Some(path) = obj
        .get("screenshot_path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
    {
        if include_screenshot_path {
            sections.push(format!("[screenshot: {path}]"));
        } else {
            sections.push("[screenshot attached]".to_owned());
        }
    }

    Some(sections.join("\n"))
}

/// Format a `computer_control` / `computer_use` JSON result into clean plain text,
/// stripping wrapper JSON and null/metadata fields (`error: null`, `mime_type`, `success`).
pub fn format_computer_control_result_text(
    value: &Value,
    include_screenshot_path: bool,
) -> Option<String> {
    let obj = value.as_object()?;
    let action = obj.get("action").and_then(Value::as_str);
    let is_error = obj.get("is_error").and_then(Value::as_bool) == Some(true)
        || obj.get("success").and_then(Value::as_bool) == Some(false);
    if is_error {
        let err = obj
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let prefix = match action {
            Some(act) if !act.is_empty() => format!("Error ({act}): "),
            _ => "Error: ".to_owned(),
        };
        return Some(if err.starts_with("Error:") {
            err.to_owned()
        } else {
            format!("{prefix}{err}")
        });
    }

    let act = action?;
    let mut lines: Vec<String> = Vec::new();
    let duration = obj
        .get("duration_ms")
        .and_then(Value::as_u64)
        .filter(|&ms| ms > 0);
    let headline = match duration {
        Some(ms) => format!("{act} completed ({ms}ms)"),
        None => format!("{act} completed"),
    };
    lines.push(headline);

    if let Some(path) = obj
        .get("screenshot_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if include_screenshot_path {
            lines.push(format!("screenshot: {path}"));
        } else {
            lines.push("[screenshot attached]".to_owned());
        }
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use deepseek_code_computer_use::{
        ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaResult, DragRequest,
        ElementIdentity, ElementNode, ObserveRequest, PlatformBackend, PressKeyRequest, Rect,
        ScrollRequest, SecondaryActionRequest, SetValueRequest, TypeTextRequest, WindowSummary,
    };

    struct StubBackend;

    #[async_trait]
    impl PlatformBackend for StubBackend {
        fn platform_name(&self) -> &'static str {
            "stub"
        }
        async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
            Ok(vec![AppSummary {
                name: "DemoApp".into(),
                pid: 42,
                bundle_id: None,
                process_name: Some("demo".into()),
                window_count: 1,
            }])
        }
        async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
            Ok(vec![WindowSummary {
                window_id: "0x1".into(),
                title: format!("{app} Window"),
                pid: 42,
                app_name: app.into(),
                bounds: Rect { x: 0, y: 0, width: 800, height: 600 },
                minimized: false,
                focused: true,
            }])
        }
        async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
            Ok(AppSnapshot {
                app: req.app.clone(),
                pid: 42,
                window_id: "0x1".into(),
                window_title: "DemoApp Window".into(),
                window_bounds: Rect { x: 0, y: 0, width: 800, height: 600 },
                include_ax: req.include_ax,
                include_screenshot: req.include_screenshot,
                tree_truncated: false,
                elements: vec![ElementNode {
                    index: 0,
                    depth: 0,
                    role: "button".into(),
                    name: "OK".into(),
                    value: None,
                    automation_id: "ok-btn".into(),
                    runtime_id: "1.0".into(),
                    frame: Rect { x: 10, y: 10, width: 80, height: 30 },
                    actions: vec!["Invoke".into()],
                    focused: false,
                    enabled: true,
                    editable: false,
                    is_password: false,
                }],
                rendered_tree: String::new(),
                screenshot: None,
                notes: Vec::new(),
            })
        }
        async fn click(&self, _: &ClickRequest, t: Option<&ElementIdentity>, _: Option<Rect>) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: format!("clicked {:?}", t.map(|e| e.index)), note: None, snapshot: None })
        }
        async fn perform_secondary_action(&self, _: &SecondaryActionRequest, _: &ElementIdentity) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn scroll(&self, _: &ScrollRequest, _: Option<&ElementIdentity>, _: Option<Rect>) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn drag(&self, _: &DragRequest, _: Rect) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn type_text(&self, _: &TypeTextRequest) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn press_key(&self, _: &PressKeyRequest) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn set_value(&self, _: &SetValueRequest, _: &ElementIdentity) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome { delivered: true, summary: "ok".into(), note: None, snapshot: None })
        }
        async fn read_element_value(&self, _: &str, _: Option<&str>, _: &ElementIdentity) -> CuaResult<Option<String>> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn cua_js_runtime_binds_app_persists_state_and_resets() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();

        let r1 = rt
            .eval(
                "var apps = await cua.listApps();\nvar app = await cua.getApp('DemoApp');\nvar st = await app.getAXState();\nnodeRepl.write(st.element_count);\nreturn apps.apps[0].name;",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r1["success"], true, "{r1}");
        assert_eq!(r1["value"], "DemoApp");
        assert_eq!(r1["output"], json!(["1"]));

        // Second call reuses `app` binding and cached element_index 0.
        let r2 = rt
            .eval("var res = await app.click(0); return res.delivered;", None)
            .await
            .unwrap();
        assert_eq!(r2["success"], true, "{r2}");
        assert_eq!(r2["value"], true);

        // Reset clears both JS bindings and AX snapshot cache.
        rt.reset().await.unwrap();
        let r3 = rt.eval("return typeof app;", None).await.unwrap();
        assert_eq!(r3["value"], "undefined");
    }

    #[tokio::test]
    async fn cua_get_app_immediately_denies_password_managers() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();
        let res = rt
            .eval("await cua.getApp('1Password');", None)
            .await
            .unwrap();
        assert_eq!(res["success"], false, "{res}");
        assert_eq!(res["is_error"], true, "{res}");
        assert!(
            res["error"]
                .as_str()
                .unwrap_or_default()
                .contains("safety denial"),
            "expected safety denial error: {res}"
        );
    }

    #[tokio::test]
    async fn cua_get_app_supports_object_arg_list_windows_and_rejects_invalid_app() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();

        let ok = rt
            .eval(
                "var app = await cua.getApp({ name: 'DemoApp', windowId: 'win-1' });\nvar wins = await app.listWindows();\nreturn { app: app.app, windowId: app.windowId, winCount: wins.windows.length };",
                None,
            )
            .await
            .unwrap();
        assert_eq!(ok["success"], true, "{ok}");
        assert_eq!(
            ok["value"],
            json!({ "app": "DemoApp", "windowId": "win-1", "winCount": 1 })
        );

        let bad = rt.eval("await cua.getApp({});", None).await.unwrap();
        assert_eq!(bad["success"], false, "{bad}");
        assert!(
            bad["error"]
                .as_str()
                .unwrap_or_default()
                .contains("requires a non-empty app name string"),
            "expected TypeError for invalid getApp arg: {bad}"
        );
    }

    #[tokio::test]
    async fn cua_js_supports_plain_js_diagnostics_and_find_elements() {
        let session = Arc::new(CuaSession::new(Arc::new(StubBackend)));
        let rt = CuaReplRuntime::new(session).unwrap();

        let plain = rt
            .eval(
                "var xs = [1, 2, 3, 4]; return xs.map(x => x * x).reduce((a, b) => a + b, 0);",
                None,
            )
            .await
            .unwrap();
        assert_eq!(plain["success"], true, "{plain}");
        assert_eq!(plain["value"], 30);
        assert_eq!(plain["tool_calls"], 0);

        let diag = rt.eval("return await cua.diagnostics();", None).await.unwrap();
        assert_eq!(diag["success"], true, "{diag}");
        assert_eq!(diag["value"]["ready"], true);

        let found = rt
            .eval(
                "var app = await cua.getApp('DemoApp'); return await app.findElements('ok');",
                None,
            )
            .await
            .unwrap();
        assert_eq!(found["success"], true, "{found}");
        assert_eq!(found["value"][0]["index"], 0);
        assert_eq!(found["value"][0]["role"], "button");

        // Second findElements call must still return full matches despite AX diffing,
        // getScreenshot() must not invalidate cached AX indexes, and sleep/setTimeout must work.
        let again = rt
            .eval(
                "await app.getScreenshot();\n\
                 await app.click(0);\n\
                 await cua.sleep(5);\n\
                 await new Promise(r => setTimeout(r, 5));\n\
                 return await app.findElements('ok');",
                None,
            )
            .await
            .unwrap();
        assert_eq!(again["success"], true, "{again}");
        assert_eq!(again["value"][0]["index"], 0);
    }

    #[test]
    fn format_computer_control_result_text_strips_json_envelope() {
        let ok = json!({
            "action": "Screenshot",
            "duration_ms": 175,
            "error": null,
            "mime_type": "image/png",
            "screenshot_path": "/tmp/shot.png",
            "success": true
        });
        assert_eq!(
            format_computer_control_result_text(&ok, true).as_deref(),
            Some("Screenshot completed (175ms)\nscreenshot: /tmp/shot.png")
        );
        assert_eq!(
            format_computer_control_result_text(&ok, false).as_deref(),
            Some("Screenshot completed (175ms)\n[screenshot attached]")
        );

        let err = json!({
            "action": "MouseMove",
            "duration_ms": 12,
            "error": "permission denied",
            "mime_type": null,
            "screenshot_path": null,
            "success": false
        });
        assert_eq!(
            format_computer_control_result_text(&err, false).as_deref(),
            Some("Error (MouseMove): permission denied")
        );
    }

    #[test]
    fn cua_tools_are_on_demand_by_default() {
        let defs = definitions();
        assert_eq!(defs.len(), 2);
        for d in defs {
            let loading = crate::services::customization::default_loading(&d.name);
            assert!(!loading.enabled, "{} should not be eagerly enabled", d.name);
            assert!(loading.on_demand, "{} should be on_demand by default", d.name);
        }
    }
}
