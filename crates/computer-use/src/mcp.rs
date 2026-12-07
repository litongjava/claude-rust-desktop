//! Stdio MCP (JSON-RPC 2.0) server exposing the cross-platform Rust Computer Use tools.
//!
//! Allows external hosts — including Codex's `node_repl` — to invoke DeepSeek Code's
//! integrated Computer Use engine over standard stdio MCP without extra daemons.

use crate::session::CuaSession;
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

const PROTOCOL_VERSION: &str = "2024-11-05";

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_apps",
            "description": "List running desktop applications with capturable windows.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "diagnostics",
            "description": "Check OS Accessibility/Screen Recording permissions, console lock state, and capture readiness.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "list_windows",
            "description": "List visible windows and window_id values for an application (Windows and macOS).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Application name, process name, or PID." }
                },
                "required": ["app"],
                "additionalProperties": false
            }
        },
        {
            "name": "get_app_state",
            "description": "Observe an application window's Accessibility tree and/or screenshot. At least one of include_ax or include_screenshot must be true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "include_ax": { "type": "boolean", "default": true },
                    "include_screenshot": { "type": "boolean", "default": true },
                    "max_tree_nodes": { "type": "integer", "minimum": 1, "default": 1200 },
                    "max_tree_depth": { "type": "integer", "minimum": 1, "default": 64 },
                    "text_limit": { "oneOf": [{ "type": "integer", "minimum": 1 }, { "const": "max" }] }
                },
                "required": ["app"],
                "additionalProperties": false
            }
        },
        {
            "name": "click",
            "description": "Click an element by element_index (preferred, non-preemptive) or window-relative (x, y).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "element_index": { "type": "integer", "minimum": 0 },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                    "click_count": { "type": "integer", "minimum": 1, "default": 1 }
                },
                "required": ["app"],
                "additionalProperties": false
            }
        },
        {
            "name": "perform_secondary_action",
            "description": "Invoke a named Accessibility secondary action on an element_index.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "element_index": { "type": "integer", "minimum": 0 },
                    "action": { "type": "string" }
                },
                "required": ["app", "element_index", "action"],
                "additionalProperties": false
            }
        },
        {
            "name": "scroll",
            "description": "Scroll an element or window coordinate in the given direction.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "element_index": { "type": "integer", "minimum": 0 },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "pages": { "type": "number", "default": 1.0 }
                },
                "required": ["app", "direction"],
                "additionalProperties": false
            }
        },
        {
            "name": "drag",
            "description": "Drag between two window-relative coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "from_x": { "type": "integer" },
                    "from_y": { "type": "integer" },
                    "to_x": { "type": "integer" },
                    "to_y": { "type": "integer" }
                },
                "required": ["app", "from_x", "from_y", "to_x", "to_y"],
                "additionalProperties": false
            }
        },
        {
            "name": "type_text",
            "description": "Type UTF-8 text into the target application window without stealing focus when supported.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "text": { "type": "string" }
                },
                "required": ["app", "text"],
                "additionalProperties": false
            }
        },
        {
            "name": "press_key",
            "description": "Press a key or shortcut (e.g. 'Return', 'Escape', 'ctrl+a') in the target application.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "key": { "type": "string" }
                },
                "required": ["app", "key"],
                "additionalProperties": false
            }
        },
        {
            "name": "set_value",
            "description": "Set an editable element's value via Accessibility and verify the write.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "window_id": { "type": "string" },
                    "element_index": { "type": "integer", "minimum": 0 },
                    "value": { "type": "string" }
                },
                "required": ["app", "element_index", "value"],
                "additionalProperties": false
            }
        },
        {
            "name": "create_desktop",
            "description": "Create and attach to an isolated Win32 background desktop (Windows) so GUI apps run off-screen without disturbing the user's primary desktop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Optional ASCII desktop name." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "launch_in_desktop",
            "description": "Launch a desktop application (e.g. mspaint.exe, notepad.exe, msedge.exe) directly inside the active isolated background desktop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["command"],
                "additionalProperties": false
            }
        },
        {
            "name": "close_desktop",
            "description": "Close the isolated background desktop, optionally terminating processes launched inside it, and return to the default desktop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "terminate_processes": { "type": "boolean", "default": true }
                },
                "additionalProperties": false
            }
        }
    ])
}

/// Handles a single JSON-RPC 2.0 request. Returns `None` for notifications (requests without `id`).
pub async fn handle_jsonrpc_message(session: &CuaSession, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = match msg.get("method").and_then(Value::as_str) {
        Some(m) => m,
        None => {
            return id.map(|id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32600, "message": "Invalid Request: missing method" }
                })
            });
        }
    };

    // Notifications without id do not receive responses.
    let id = id?;

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "deepseek-code-computer-use",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        })),
        "tools/call" => {
            let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            match session.dispatch_tool(tool_name, &args).await {
                Ok(out) => {
                    let mut content = vec![json!({
                        "type": "text",
                        "text": serde_json::to_string_pretty(&out.value).unwrap_or_else(|_| out.value.to_string())
                    })];
                    if let Some(shot) = out.screenshot {
                        content.push(json!({
                            "type": "image",
                            "data": base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes),
                            "mimeType": shot.mime_type
                        }));
                    }
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": content,
                            "isError": false
                        }
                    }))
                }
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": err.to_string() }],
                        "isError": true
                    }
                })),
            }
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {other}") }
        })),
    }
}

/// Runs a line-delimited JSON-RPC stdio loop until EOF.
pub async fn run_stdio_server(session: &CuaSession) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_jsonrpc_message(session, &msg).await,
            Err(err) => Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Parse error: {err}") }
            })),
        };
        if let Some(resp) = response {
            writeln!(out, "{}", serde_json::to_string(&resp).unwrap_or_default())?;
            out.flush()?;
        }
    }
    Ok(())
}
