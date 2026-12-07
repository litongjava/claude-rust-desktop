//! Cross-platform Computer Use contract types, validation helpers, and backend trait.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const DEFAULT_MAX_TREE_NODES: usize = 1200;
pub const MAX_ALLOWED_TREE_NODES: usize = 2500;
pub const DEFAULT_MAX_TREE_DEPTH: usize = 64;
pub const DEFAULT_TEXT_LIMIT: usize = 500;
pub const MIN_SCREENSHOT_DIMENSION: u32 = 24;
pub const MIN_SCREENSHOT_AREA: u64 = 20_000;

/// Built-in safety denylist for password managers (case-insensitive substring/id match).
const PASSWORD_MANAGER_DENYLIST: &[&str] = &[
    "1password",
    "com.1password",
    "com.agilebits.onepassword",
    "bitwarden",
    "com.bitwarden",
    "keepass",
    "keepassxc",
    "org.keepassxc",
    "lastpass",
    "dashlane",
    "enpass",
    "com.apple.keychainaccess",
    "keychain access",
    "com.apple.passwords",
    "passwords.app",
];

#[derive(Debug, Error)]
pub enum CuaError {
    #[error("unsupported on this platform: {0}")]
    Unsupported(String),

    #[error("safety denial: {0}")]
    SafetyDenied(String),

    #[error("permission required: {0}")]
    PermissionDenied(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("target not found: {0}")]
    NotFound(String),

    #[error("stale element reference: {0}")]
    StaleElement(String),

    #[error("action verification failed: {0}")]
    VerificationFailed(String),

    #[error("action delivery uncertain: {0}")]
    UncertainDelivery(String),

    #[error("platform error: {0}")]
    Platform(String),
}

pub type CuaResult<T> = Result<T, CuaError>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn is_valid(&self) -> bool {
        self.width > 0 && self.height > 0
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    pub fn area(&self) -> u64 {
        if self.width <= 0 || self.height <= 0 {
            0
        } else {
            (self.width as u64).saturating_mul(self.height as u64)
        }
    }

    pub fn meets_screenshot_threshold(&self) -> bool {
        self.width >= MIN_SCREENSHOT_DIMENSION as i32
            && self.height >= MIN_SCREENSHOT_DIMENSION as i32
            && self.area() >= MIN_SCREENSHOT_AREA
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppSummary {
    pub name: String,
    pub pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_name: Option<String>,
    #[serde(default)]
    pub window_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowSummary {
    pub window_id: String,
    pub title: String,
    pub pid: u32,
    pub app_name: String,
    pub bounds: Rect,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default)]
    pub focused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElementIdentity {
    pub index: usize,
    pub runtime_id: String,
    pub role: String,
    #[serde(default)]
    pub automation_id: String,
    pub name_sha256: String,
    pub bounds: Rect,
    #[serde(default)]
    pub is_password: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElementNode {
    pub index: usize,
    pub depth: usize,
    pub role: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
    pub runtime_id: String,
    /// Window-relative bounds in physical pixels (origin at target window top-left).
    pub frame: Rect,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub editable: bool,
    #[serde(default)]
    pub is_password: bool,
}

impl ElementNode {
    pub fn identity(&self) -> ElementIdentity {
        ElementIdentity {
            index: self.index,
            runtime_id: self.runtime_id.clone(),
            role: self.role.clone(),
            automation_id: self.automation_id.clone(),
            name_sha256: sha256_hex(&self.name),
            bounds: self.frame,
            is_password: self.is_password,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextLimit {
    Chars(usize),
    Max,
}

impl Default for TextLimit {
    fn default() -> Self {
        Self::Chars(DEFAULT_TEXT_LIMIT)
    }
}

impl TextLimit {
    pub fn from_json(value: Option<&serde_json::Value>) -> CuaResult<Self> {
        match value {
            None | Some(serde_json::Value::Null) => Ok(Self::default()),
            Some(serde_json::Value::String(s)) if s.eq_ignore_ascii_case("max") => Ok(Self::Max),
            Some(serde_json::Value::Number(n)) => {
                let count = n.as_u64().ok_or_else(|| {
                    CuaError::InvalidArgument("text_limit must be a positive integer or \"max\"".into())
                })?;
                if count == 0 {
                    return Err(CuaError::InvalidArgument(
                        "text_limit must be greater than 0".into(),
                    ));
                }
                Ok(Self::Chars(count as usize))
            }
            Some(_) => Err(CuaError::InvalidArgument(
                "text_limit must be a positive integer or \"max\"".into(),
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ObserveRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub include_ax: bool,
    pub include_screenshot: bool,
    pub max_tree_nodes: usize,
    pub max_tree_depth: usize,
    pub text_limit: TextLimit,
}

impl ObserveRequest {
    pub fn validate(&self) -> CuaResult<()> {
        if self.app.trim().is_empty() {
            return Err(CuaError::InvalidArgument("app is required".into()));
        }
        if !self.include_ax && !self.include_screenshot {
            return Err(CuaError::InvalidArgument(
                "at least one of include_ax or include_screenshot must be true".into(),
            ));
        }
        if self.max_tree_nodes == 0 {
            return Err(CuaError::InvalidArgument(
                "max_tree_nodes must be greater than 0".into(),
            ));
        }
        if self.max_tree_depth == 0 {
            return Err(CuaError::InvalidArgument(
                "max_tree_depth must be greater than 0".into(),
            ));
        }
        Ok(())
    }

    pub fn effective_max_nodes(&self) -> usize {
        self.max_tree_nodes.min(MAX_ALLOWED_TREE_NODES)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotPayload {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub app: String,
    pub pid: u32,
    pub window_id: String,
    pub window_title: String,
    pub window_bounds: Rect,
    pub include_ax: bool,
    pub include_screenshot: bool,
    pub tree_truncated: bool,
    #[serde(default)]
    pub elements: Vec<ElementNode>,
    #[serde(default)]
    pub rendered_tree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<ScreenshotPayload>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClickRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub element_index: Option<usize>,
    pub x: Option<i32>,
    pub y: Option<i32>,
    #[serde(default)]
    pub button: MouseButton,
    #[serde(default = "default_click_count")]
    pub click_count: u32,
}

fn default_click_count() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecondaryActionRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub element_index: usize,
    pub action: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrollRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub element_index: Option<usize>,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub direction: ScrollDirection,
    #[serde(default = "default_scroll_pages")]
    pub pages: f64,
}

fn default_scroll_pages() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DragRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub from_x: i32,
    pub from_y: i32,
    pub to_x: i32,
    pub to_y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypeTextRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PressKeyRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetValueRequest {
    pub app: String,
    pub window_id: Option<String>,
    pub element_index: usize,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopInfo {
    pub name: String,
    pub desktop_path: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchedProcess {
    pub pid: u32,
    pub command: String,
    pub desktop_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopCloseOutcome {
    pub closed: bool,
    pub desktop_name: Option<String>,
    pub terminated_pids: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionOutcome {
    pub delivered: bool,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<AppSnapshot>,
}

pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub fn is_denied_password_manager(identifier: &str) -> bool {
    let lower = identifier.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    PASSWORD_MANAGER_DENYLIST
        .iter()
        .any(|denied| lower.contains(denied))
}

pub fn truncate_text(text: &str, limit: TextLimit) -> String {
    match limit {
        TextLimit::Max => text.to_string(),
        TextLimit::Chars(max_chars) => {
            let mut chars = text.chars();
            let prefix: String = chars.by_ref().take(max_chars).collect();
            if chars.next().is_some() {
                format!("{prefix}...")
            } else {
                prefix
            }
        }
    }
}

pub fn render_ax_tree(elements: &[ElementNode], text_limit: TextLimit, truncated: bool) -> String {
    let mut lines = Vec::with_capacity(elements.len() + 1);
    for node in elements {
        let indent = "  ".repeat(node.depth.min(24));
        let mut line = format!("{indent}[{}] {}", node.index, node.role);
        if !node.name.is_empty() {
            let name = truncate_text(&node.name, text_limit);
            line.push_str(&format!(" {name:?}"));
        }
        if let Some(val) = &node.value {
            if !node.is_password && !val.is_empty() {
                let shown = truncate_text(val, text_limit);
                line.push_str(&format!(" value={shown:?}"));
            }
        }
        if node.frame.is_valid() {
            line.push_str(&format!(
                " frame=({},{},{},{})",
                node.frame.x, node.frame.y, node.frame.width, node.frame.height
            ));
        }
        if node.focused {
            line.push_str(" focused");
        }
        if !node.actions.is_empty() {
            line.push_str(&format!(" actions=[{}]", node.actions.join(",")));
        }
        lines.push(line);
    }
    if truncated {
        lines.push("... (tree truncated due to node/depth budget)".to_string());
    }
    lines.join("\n")
}

/// Computes a compact line-oriented diff between two rendered AX trees.
/// Returns `"(no accessibility tree changes)"` when identical.
pub fn diff_ax_tree(prev: &str, curr: &str) -> String {
    if prev == curr {
        return "(no accessibility tree changes)".to_string();
    }
    let prev_lines: std::collections::HashSet<&str> = prev.lines().collect();
    let curr_lines: std::collections::HashSet<&str> = curr.lines().collect();
    let mut out = Vec::new();
    for line in prev.lines() {
        if !curr_lines.contains(line) {
            out.push(format!("- {line}"));
        }
    }
    for line in curr.lines() {
        if !prev_lines.contains(line) {
            out.push(format!("+ {line}"));
        }
    }
    if out.is_empty() {
        "(no accessibility tree changes)".to_string()
    } else {
        out.join("\n")
    }
}

/// Validates PNG header dimensions and enforces minimum capture thresholds.
pub fn validate_png_dimensions(png_bytes: &[u8]) -> CuaResult<(u32, u32)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    let reader = decoder
        .read_info()
        .map_err(|e| CuaError::Platform(format!("invalid PNG header: {e}")))?;
    let info = reader.info();
    let rect = Rect {
        x: 0,
        y: 0,
        width: info.width as i32,
        height: info.height as i32,
    };
    if !rect.meets_screenshot_threshold() {
        return Err(CuaError::Platform(format!(
            "screenshot {}x{} below minimum {}px / {}px^2 threshold",
            info.width, info.height, MIN_SCREENSHOT_DIMENSION, MIN_SCREENSHOT_AREA
        )));
    }
    Ok((info.width, info.height))
}

/// Encodes RGBA8 pixel buffers to PNG.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> CuaResult<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| CuaError::Platform("image dimensions overflow".into()))?;
    if rgba.len() != expected {
        return Err(CuaError::Platform(format!(
            "RGBA buffer length mismatch: got {}, expected {expected}",
            rgba.len()
        )));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| CuaError::Platform(format!("PNG header error: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| CuaError::Platform(format!("PNG encode error: {e}")))?;
    }
    Ok(out)
}

/// Converts BGRA8 (Windows GDI / macOS CGImage) to RGBA8 and encodes to PNG.
pub fn encode_bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> CuaResult<Vec<u8>> {
    if bgra.len() % 4 != 0 {
        return Err(CuaError::Platform("BGRA buffer not aligned to 4 bytes".into()));
    }
    let mut rgba = Vec::with_capacity(bgra.len());
    for chunk in bgra.chunks_exact(4) {
        rgba.push(chunk[2]);
        rgba.push(chunk[1]);
        rgba.push(chunk[0]);
        rgba.push(255);
    }
    encode_rgba_to_png(width, height, &rgba)
}

/// Platform-specific native Computer Use backend.
#[async_trait]
pub trait PlatformBackend: Send + Sync {
    fn platform_name(&self) -> &'static str;

    async fn list_apps(&self) -> CuaResult<Vec<AppSummary>>;

    async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>>;

    async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot>;

    async fn click(
        &self,
        req: &ClickRequest,
        target: Option<&ElementIdentity>,
        window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome>;

    async fn perform_secondary_action(
        &self,
        req: &SecondaryActionRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome>;

    async fn scroll(
        &self,
        req: &ScrollRequest,
        target: Option<&ElementIdentity>,
        window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome>;

    async fn drag(
        &self,
        req: &DragRequest,
        window_bounds: Rect,
    ) -> CuaResult<ActionOutcome>;

    async fn type_text(&self, req: &TypeTextRequest) -> CuaResult<ActionOutcome>;

    async fn press_key(&self, req: &PressKeyRequest) -> CuaResult<ActionOutcome>;

    async fn set_value(
        &self,
        req: &SetValueRequest,
        target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome>;

    /// Reads back the current value of an element for `set_value` verification.
    /// Returns `Ok(None)` if the element is a password field or cannot be read back.
    async fn read_element_value(
        &self,
        app: &str,
        window_id: Option<&str>,
        target: &ElementIdentity,
    ) -> CuaResult<Option<String>>;

    /// Creates and activates an isolated background desktop for this session (Windows).
    async fn create_desktop(&self, _name: Option<&str>) -> CuaResult<DesktopInfo> {
        Err(CuaError::Unsupported(format!(
            "isolated background desktop is not supported on {}",
            self.platform_name()
        )))
    }

    /// Launches a process directly inside the active isolated background desktop (Windows).
    async fn launch_in_desktop(
        &self,
        _command: &str,
        _args: &[String],
    ) -> CuaResult<LaunchedProcess> {
        Err(CuaError::Unsupported(format!(
            "launch_in_desktop is not supported on {}",
            self.platform_name()
        )))
    }

    /// Closes the active isolated background desktop and returns to the default desktop.
    async fn close_desktop(&self, _terminate_processes: bool) -> CuaResult<DesktopCloseOutcome> {
        Ok(DesktopCloseOutcome {
            closed: false,
            desktop_name: None,
            terminated_pids: Vec::new(),
        })
    }

    /// Reports platform permission, session lock, and capture readiness diagnostics.
    async fn diagnostics(&self) -> CuaResult<serde_json::Value> {
        Ok(serde_json::json!({
            "platform": self.platform_name(),
            "ready": true,
            "hints": []
        }))
    }

    /// Triggers an OS-native permission prompt or opens the corresponding System Settings pane.
    async fn request_permission(&self, kind: &str) -> CuaResult<serde_json::Value> {
        Ok(serde_json::json!({
            "platform": self.platform_name(),
            "kind": kind,
            "opened": false,
            "diagnostics": self.diagnostics().await?
        }))
    }
}

/// Parsed keyboard chord (e.g. `Ctrl+Shift+S`, `Alt+F4`, `Cmd+C`, `Enter`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
    pub key: String,
}

impl KeyChord {
    pub fn has_modifiers(&self) -> bool {
        self.ctrl || self.shift || self.alt || self.meta
    }
}

/// Parse a key or modifier combination such as `"Enter"`, `"Ctrl+S"`, `"Ctrl+Shift+Z"`,
/// `"Alt+F4"`, `"Cmd+C"`, `"Win+R"`, or `"Ctrl++"`.
pub fn parse_key_chord(spec: &str) -> CuaResult<KeyChord> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(CuaError::InvalidArgument("key cannot be empty".into()));
    }
    if trimmed == "+" {
        return Ok(KeyChord {
            ctrl: false,
            shift: false,
            alt: false,
            meta: false,
            key: "+".into(),
        });
    }

    // Preserve a trailing literal `+` (e.g. `Ctrl++` -> modifiers=["Ctrl"], key="+").
    let (prefix, trailing_plus) = if let Some(stripped) = trimmed.strip_suffix("++") {
        (stripped, true)
    } else {
        (trimmed, false)
    };

    let mut tokens: Vec<String> = prefix
        .split('+')
        .map(|part| part.trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect();
    if trailing_plus {
        tokens.push("+".into());
    }
    if tokens.is_empty() {
        return Err(CuaError::InvalidArgument(format!("invalid key spec '{spec}'")));
    }

    let mut chord = KeyChord {
        ctrl: false,
        shift: false,
        alt: false,
        meta: false,
        key: String::new(),
    };

    let last_idx = tokens.len() - 1;
    for (idx, token) in tokens.iter().enumerate() {
        let lower = token.to_ascii_lowercase();
        let is_modifier = matches!(
            lower.as_str(),
            "ctrl" | "control" | "shift" | "alt" | "option" | "opt" | "meta" | "cmd" | "command" | "win" | "windows" | "super"
        );
        if is_modifier && idx < last_idx {
            match lower.as_str() {
                "ctrl" | "control" => chord.ctrl = true,
                "shift" => chord.shift = true,
                "alt" | "option" | "opt" => chord.alt = true,
                "meta" | "cmd" | "command" | "win" | "windows" | "super" => chord.meta = true,
                _ => {}
            }
        } else if idx == last_idx {
            chord.key = token.clone();
        } else {
            return Err(CuaError::InvalidArgument(format!(
                "unsupported non-modifier '{token}' before '+' in key chord '{spec}'"
            )));
        }
    }

    if chord.key.is_empty() {
        return Err(CuaError::InvalidArgument(format!("invalid key spec '{spec}'")));
    }
    Ok(chord)
}

#[cfg(test)]
mod chord_tests {
    use super::*;

    #[test]
    fn parses_single_keys_and_modifier_chords() {
        let single = parse_key_chord("Enter").unwrap();
        assert!(!single.has_modifiers());
        assert_eq!(single.key, "Enter");

        let combo = parse_key_chord("Ctrl+Shift+Z").unwrap();
        assert!(combo.ctrl && combo.shift && !combo.alt && !combo.meta);
        assert_eq!(combo.key, "Z");

        let alt_f4 = parse_key_chord("Alt+F4").unwrap();
        assert!(alt_f4.alt && !alt_f4.ctrl);
        assert_eq!(alt_f4.key, "F4");

        let cmd_plus = parse_key_chord("Cmd++").unwrap();
        assert!(cmd_plus.meta);
        assert_eq!(cmd_plus.key, "+");

        let literal_plus = parse_key_chord("+").unwrap();
        assert!(!literal_plus.has_modifiers());
        assert_eq!(literal_plus.key, "+");

        assert!(parse_key_chord("").is_err());
        assert!(parse_key_chord("A+B").is_err());
    }
}
