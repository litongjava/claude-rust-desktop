//! Unix domain socket IPC for delegating Computer Use calls to a standalone
//! Aqua-session Helper App (`DeepSeek Computer Use.app`) on macOS (and Unix).
//!
//! When the Helper App is running and listening on `$DEEPSEEK_CODE_DATA_DIR/state/cua-helper.sock`
//! (or `DEEPSEEK_CODE_CUA_SOCKET`), any `dcl` process — including SSH sessions —
//! transparently forwards Computer Use tool calls over the local user-only (0600)
//! Unix socket so macOS TCC permissions stay anchored to the Helper App.

use crate::contract::{CuaError, CuaResult, ScreenshotPayload};
use crate::session::{CuaSession, ToolDispatchResult};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

pub const SOCKET_ENV: &str = "DEEPSEEK_CODE_CUA_SOCKET";
pub const FORCE_LOCAL_ENV: &str = "DEEPSEEK_CODE_CUA_FORCE_LOCAL";

#[derive(Debug, Serialize, Deserialize)]
struct IpcRequest {
    method: String,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct IpcScreenshot {
    width: u32,
    height: u32,
    mime_type: String,
    base64: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct IpcResponse {
    ok: bool,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    screenshot: Option<IpcScreenshot>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_kind: Option<String>,
}

/// Resolves the default Unix socket path for the CUA Helper daemon.
pub fn default_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var(SOCKET_ENV) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let data_dir = std::env::var("DEEPSEEK_CODE_DATA_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".deepseek-code"))
        })
        .unwrap_or_else(|| PathBuf::from("/tmp/.deepseek-code"));
    data_dir.join("state").join("cua-helper.sock")
}

/// Returns `true` when the local process should avoid delegating to the helper
/// (e.g. inside the helper server itself or when `DEEPSEEK_CODE_CUA_FORCE_LOCAL=1`).
pub fn is_force_local() -> bool {
    std::env::var(FORCE_LOCAL_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

/// Sends a single IPC request to `socket_path` if the helper is reachable.
/// Returns `Ok(None)` when the socket does not exist or refuses connection
/// (allowing transparent fallback to the local backend).
pub async fn try_dispatch_via_helper(
    socket_path: &Path,
    tool: &str,
    args: &Value,
) -> Option<CuaResult<ToolDispatchResult>> {
    if is_force_local() || !socket_path.exists() {
        return None;
    }
    let stream = match UnixStream::connect(socket_path).await {
        Ok(s) => s,
        Err(_) => return None,
    };
    Some(send_request(stream, IpcRequest {
        method: "dispatch".to_string(),
        tool: Some(tool.to_string()),
        args: args.clone(),
    }).await)
}

/// Sends a `reset` request to the helper if reachable.
pub async fn try_reset_via_helper(socket_path: &Path) -> bool {
    if is_force_local() || !socket_path.exists() {
        return false;
    }
    let Ok(stream) = UnixStream::connect(socket_path).await else {
        return false;
    };
    send_request(
        stream,
        IpcRequest {
            method: "reset".to_string(),
            tool: None,
            args: json!({}),
        },
    )
    .await
    .is_ok()
}

/// Pings the helper socket and returns its PID & platform if alive.
pub async fn ping_helper(socket_path: &Path) -> Option<Value> {
    if !socket_path.exists() {
        return None;
    }
    let stream = UnixStream::connect(socket_path).await.ok()?;
    let res = send_request(
        stream,
        IpcRequest {
            method: "ping".to_string(),
            tool: None,
            args: json!({}),
        },
    )
    .await
    .ok()?;
    Some(res.value)
}

async fn send_request(mut stream: UnixStream, req: IpcRequest) -> CuaResult<ToolDispatchResult> {
    let mut payload = serde_json::to_string(&req)
        .map_err(|e| CuaError::Platform(format!("failed to serialize IPC request: {e}")))?;
    payload.push('\n');
    stream
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| CuaError::Platform(format!("failed to write to CUA helper socket: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| CuaError::Platform(format!("failed to flush CUA helper socket: {e}")))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .await
        .map_err(|e| CuaError::Platform(format!("failed to read from CUA helper socket: {e}")))?;
    if n == 0 {
        return Err(CuaError::Platform(
            "CUA helper closed connection unexpectedly".into(),
        ));
    }

    let resp: IpcResponse = serde_json::from_str(line.trim())
        .map_err(|e| CuaError::Platform(format!("invalid IPC response from CUA helper: {e}")))?;
    if !resp.ok {
        let msg = resp
            .error
            .unwrap_or_else(|| "CUA helper returned an unspecified error".into());
        return Err(match resp.error_kind.as_deref() {
            Some("permission_denied") => CuaError::PermissionDenied(msg),
            Some("safety_denied") => CuaError::SafetyDenied(msg),
            Some("invalid_argument") => CuaError::InvalidArgument(msg),
            Some("not_found") => CuaError::NotFound(msg),
            Some("stale_element") => CuaError::StaleElement(msg),
            Some("unsupported") => CuaError::Unsupported(msg),
            _ => CuaError::Platform(msg),
        });
    }

    let screenshot = match resp.screenshot {
        Some(shot) => {
            let png_bytes = base64::engine::general_purpose::STANDARD
                .decode(shot.base64.trim())
                .map_err(|e| CuaError::Platform(format!("invalid helper screenshot base64: {e}")))?;
            Some(ScreenshotPayload {
                png_bytes,
                width: shot.width,
                height: shot.height,
                mime_type: shot.mime_type,
            })
        }
        None => None,
    };

    Ok(ToolDispatchResult {
        value: resp.value,
        screenshot,
    })
}

fn error_kind(err: &CuaError) -> &'static str {
    match err {
        CuaError::PermissionDenied(_) => "permission_denied",
        CuaError::SafetyDenied(_) => "safety_denied",
        CuaError::InvalidArgument(_) => "invalid_argument",
        CuaError::NotFound(_) => "not_found",
        CuaError::StaleElement(_) => "stale_element",
        CuaError::Unsupported(_) => "unsupported",
        _ => "platform",
    }
}

/// Runs the Unix domain socket server until the process receives a termination signal.
pub async fn serve_unix_socket(socket_path: &Path, session: Arc<CuaSession>) -> CuaResult<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CuaError::Platform(format!("failed to create socket dir: {e}")))?;
    }
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path)
        .map_err(|e| CuaError::Platform(format!("failed to bind {}: {e}", socket_path.display())))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    }

    let socket_display = socket_path.display().to_string();
    loop {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|e| CuaError::Platform(format!("socket accept failed: {e}")))?;
        let sess = session.clone();
        let sock = socket_display.clone();
        tokio::spawn(async move {
            let _ = handle_connection(stream, sess, &sock).await;
        });
    }
}

async fn handle_connection(
    stream: UnixStream,
    session: Arc<CuaSession>,
    socket_display: &str,
) -> CuaResult<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    while reader
        .read_line(&mut line)
        .await
        .map_err(|e| CuaError::Platform(e.to_string()))?
        > 0
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        let resp = match serde_json::from_str::<IpcRequest>(trimmed) {
            Ok(req) => handle_request(&session, req, socket_display).await,
            Err(err) => IpcResponse {
                ok: false,
                value: Value::Null,
                screenshot: None,
                error: Some(format!("invalid JSON request: {err}")),
                error_kind: Some("invalid_argument".into()),
            },
        };
        let mut encoded = serde_json::to_string(&resp)
            .unwrap_or_else(|_| r#"{"ok":false,"error":"serialization failed"}"#.to_string());
        encoded.push('\n');
        write_half
            .write_all(encoded.as_bytes())
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?;
        write_half
            .flush()
            .await
            .map_err(|e| CuaError::Platform(e.to_string()))?;
        line.clear();
    }
    Ok(())
}

async fn handle_request(
    session: &CuaSession,
    req: IpcRequest,
    socket_display: &str,
) -> IpcResponse {
    match req.method.as_str() {
        "ping" => IpcResponse {
            ok: true,
            value: json!({
                "alive": true,
                "pid": std::process::id(),
                "platform": session.platform_name(),
                "socket": socket_display,
            }),
            screenshot: None,
            error: None,
            error_kind: None,
        },
        "reset" => {
            session.reset_local().await;
            IpcResponse {
                ok: true,
                value: json!({ "reset": true }),
                screenshot: None,
                error: None,
                error_kind: None,
            }
        }
        "dispatch" => {
            let Some(tool) = req.tool.as_deref() else {
                return IpcResponse {
                    ok: false,
                    value: Value::Null,
                    screenshot: None,
                    error: Some("missing 'tool' field".into()),
                    error_kind: Some("invalid_argument".into()),
                };
            };
            match session.dispatch_tool_local(tool, &req.args).await {
                Ok(mut res) => {
                    if matches!(tool, "diagnostics" | "check_permissions") {
                        if let Some(obj) = res.value.as_object_mut() {
                            obj.insert("via_helper".into(), json!(true));
                            obj.insert("helper_pid".into(), json!(std::process::id()));
                            obj.insert("helper_socket".into(), json!(socket_display));
                        }
                    }
                    let screenshot = res.screenshot.map(|shot| IpcScreenshot {
                        width: shot.width,
                        height: shot.height,
                        mime_type: shot.mime_type,
                        base64: base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes),
                    });
                    IpcResponse {
                        ok: true,
                        value: res.value,
                        screenshot,
                        error: None,
                        error_kind: None,
                    }
                }
                Err(err) => IpcResponse {
                    ok: false,
                    value: Value::Null,
                    screenshot: None,
                    error: Some(err.to_string()),
                    error_kind: Some(error_kind(&err).into()),
                },
            }
        }
        other => IpcResponse {
            ok: false,
            value: Value::Null,
            screenshot: None,
            error: Some(format!("unknown IPC method '{other}'")),
            error_kind: Some("invalid_argument".into()),
        },
    }
}
