//! Exposes active `mcp__<server>__<tool>` tools as `brush` shell builtins
//! named `<server>__<tool>`, with JSON Schema-driven CLI argument conversion,
//! JSON/stdin fallback, permission checks, multimodal image attachment, and an
//! ephemeral loopback bridge for sandboxed `dcl brush` subprocesses.

use crate::mcp::tool_executor::McpToolDefinition;
use crate::mcp::McpToolRegistry;
use crate::permissions::{DecisionOrigin, PermissionContext, PermissionManager, PermissionResult};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// Prefix stripped from qualified MCP tool names when registering `brush` commands.
pub const MCP_PREFIX: &str = "mcp__";

/// Environment variables used to connect a sandboxed `dcl brush` subprocess
/// back to the host process's active MCP registry.
pub const BRUSH_MCP_ADDR_ENV: &str = "DEEPSEEK_CODE_BRUSH_MCP_ADDR";
pub const BRUSH_MCP_TOKEN_ENV: &str = "DEEPSEEK_CODE_BRUSH_MCP_TOKEN";

/// Maximum number of images attached to a single `Bash` tool result.
const MAX_ATTACHED_IMAGES: usize = 2;

/// Image captured from an MCP tool executed inside `brush`, carried back to the
/// `Bash` tool result so the model can inspect it visually without a second turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrushImageAttachment {
    pub mime_type: String,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone)]
enum McpBackend {
    Direct(Arc<McpToolRegistry>),
    Bridge { addr: String, token: String },
}

/// Per-call MCP execution context propagated into `brush` via task-local storage.
#[derive(Clone)]
pub(crate) struct BrushMcpContext {
    backend: McpBackend,
    /// Map from `brush` command name (`<server>__<tool>`) to its MCP definition.
    pub tools: Arc<HashMap<String, McpToolDefinition>>,
    pub conversation_id: Option<String>,
    pub workspace_cwd: PathBuf,
    attachments: Arc<Mutex<Vec<BrushImageAttachment>>>,
}

impl BrushMcpContext {
    /// Builds a `BrushMcpContext` from the currently active MCP tool definitions.
    /// Returns `None` when no `mcp__*` tools are available.
    pub(crate) fn from_tools(
        registry: Arc<McpToolRegistry>,
        tools: Vec<McpToolDefinition>,
        conversation_id: Option<String>,
        workspace_cwd: PathBuf,
    ) -> Option<Self> {
        let map = index_tools(tools);
        if map.is_empty() {
            return None;
        }
        Some(Self {
            backend: McpBackend::Direct(registry),
            tools: Arc::new(map),
            conversation_id,
            workspace_cwd,
            attachments: Arc::new(Mutex::new(Vec::new())),
        })
    }

    fn from_bridge(addr: String, token: String, tools: Vec<McpToolDefinition>) -> Option<Self> {
        let map = index_tools(tools);
        if map.is_empty() {
            return None;
        }
        Some(Self {
            backend: McpBackend::Bridge { addr, token },
            tools: Arc::new(map),
            conversation_id: None,
            workspace_cwd: PathBuf::new(),
            attachments: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub(crate) fn command_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        names.sort();
        names
    }

    pub(crate) fn record_image(&self, attachment: BrushImageAttachment) {
        if let Ok(mut guard) = self.attachments.lock() {
            guard.push(attachment);
            if guard.len() > MAX_ATTACHED_IMAGES {
                let overflow = guard.len() - MAX_ATTACHED_IMAGES;
                guard.drain(..overflow);
            }
        }
    }

    /// Drains any images captured during this `brush` execution (newest up to `MAX_ATTACHED_IMAGES`).
    pub(crate) fn take_images(&self) -> Vec<BrushImageAttachment> {
        self.attachments
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }
}

fn index_tools(tools: Vec<McpToolDefinition>) -> HashMap<String, McpToolDefinition> {
    let mut map = HashMap::new();
    for tool in tools {
        if let Some(cmd) = command_name_for(&tool.name) {
            map.entry(cmd.to_owned()).or_insert(tool);
        }
    }
    map
}

tokio::task_local! {
    static MCP_CONTEXT: Option<BrushMcpContext>;
}

/// Runs `future` with `ctx` visible to in-process `brush` executions.
pub(crate) async fn scope<F: Future>(ctx: Option<BrushMcpContext>, future: F) -> F::Output {
    MCP_CONTEXT.scope(ctx, future).await
}

/// Returns the active `BrushMcpContext` for the current task, if any.
pub(crate) fn current() -> Option<BrushMcpContext> {
    MCP_CONTEXT.try_with(Clone::clone).ok().flatten()
}

/// Strips the `mcp__` prefix to produce the `brush` builtin command name.
///
/// Example: `mcp__mobile-mcp__mobile_list_available_devices` -> `mobile-mcp__mobile_list_available_devices`.
pub fn command_name_for(qualified_mcp_name: &str) -> Option<&str> {
    qualified_mcp_name
        .strip_prefix(MCP_PREFIX)
        .filter(|rest| !rest.is_empty())
}

/// Renders a concise `--help` usage string from an MCP tool's JSON Schema.
pub fn format_usage(cmd_name: &str, tool: &McpToolDefinition) -> String {
    let mut out = format!("Usage: {cmd_name} [OPTIONS] [--json '<json>' | --stdin]\n");
    let desc = tool.description.trim();
    if !desc.is_empty() {
        let first_line = desc.lines().next().unwrap_or(desc).trim();
        out.push_str(&format!("\n{first_line}\n"));
    }
    let required: Vec<&str> = tool
        .input_schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    if let Some(props) = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
    {
        if !props.is_empty() {
            out.push_str("\nOptions:\n");
            let mut keys: Vec<&String> = props.keys().collect();
            keys.sort();
            for key in keys {
                let prop = &props[key];
                let ty = describe_schema_type(prop);
                let req_tag = if required.contains(&key.as_str()) {
                    " (required)"
                } else {
                    ""
                };
                let prop_desc = prop
                    .get("description")
                    .and_then(Value::as_str)
                    .map(|s| s.lines().next().unwrap_or("").trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("  {s}"))
                    .unwrap_or_default();
                out.push_str(&format!("  --{key} <{ty}>{req_tag}{prop_desc}\n"));
            }
        }
    }
    out.push_str(
        "  --json <object>  Pass arguments as a JSON object (or '-' to read JSON from stdin)\n",
    );
    out.push_str("  --stdin          Read arguments as a JSON object from stdin\n");
    out.push_str("  -h, --help       Show this help message\n");
    out
}

fn describe_schema_type(schema: &Value) -> String {
    if let Some(enum_vals) = schema.get("enum").and_then(Value::as_array) {
        let joined: Vec<String> = enum_vals
            .iter()
            .take(6)
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect();
        if !joined.is_empty() {
            return joined.join("|");
        }
    }
    if let Some(ty) = schema.get("type") {
        if let Some(s) = ty.as_str() {
            return s.to_owned();
        }
        if let Some(arr) = ty.as_array() {
            let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            if !parts.is_empty() {
                return parts.join("|");
            }
        }
    }
    "value".to_owned()
}

/// Returns `true` when the CLI args request help (`-h` or `--help` before `--`).
pub fn is_help_request(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            return false;
        }
        if matches!(arg.as_str(), "-h" | "--help") {
            return true;
        }
    }
    false
}

/// Normalizes a CLI flag or property name for fuzzy matching (`device-id` <-> `device_id` <-> `deviceId`).
fn normalize_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// Resolves a CLI flag name against the tool's `input_schema.properties`.
fn resolve_property_key<'a>(
    flag: &str,
    props: Option<&'a Map<String, Value>>,
    allow_additional: bool,
) -> Result<(String, Option<&'a Value>)> {
    if let Some(props) = props {
        if let Some(schema) = props.get(flag) {
            return Ok((flag.to_owned(), Some(schema)));
        }
        let snake = flag.replace('-', "_");
        if let Some(schema) = props.get(&snake) {
            return Ok((snake, Some(schema)));
        }
        let target = normalize_key(flag);
        for (prop_name, schema) in props {
            if normalize_key(prop_name) == target {
                return Ok((prop_name.clone(), Some(schema)));
            }
        }
        if !props.is_empty() && !allow_additional {
            let mut valid: Vec<&str> = props.keys().map(String::as_str).collect();
            valid.sort();
            return Err(anyhow!(
                "unknown option: --{flag} (valid options: {})",
                valid
                    .iter()
                    .map(|k| format!("--{k}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    Ok((flag.replace('-', "_"), None))
}

fn schema_allows_type(schema: Option<&Value>, ty: &str) -> bool {
    let Some(schema) = schema else {
        return false;
    };
    match schema.get("type") {
        Some(Value::String(s)) => s == ty,
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(ty)),
        _ => {
            for key in ["anyOf", "oneOf"] {
                if let Some(variants) = schema.get(key).and_then(Value::as_array) {
                    if variants.iter().any(|v| schema_allows_type(Some(v), ty)) {
                        return true;
                    }
                }
            }
            false
        }
    }
}

fn schema_primary_type(schema: Option<&Value>) -> Option<&str> {
    let schema = schema?;
    match schema.get("type") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .find(|&s| s != "null")
            .or_else(|| arr.first().and_then(Value::as_str)),
        _ => None,
    }
}

fn parse_bool_literal(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Converts a single CLI string value into a JSON `Value` guided by `prop_schema`.
fn coerce_value(raw: &str, prop_schema: Option<&Value>, flag_label: &str) -> Result<Value> {
    if raw == "null" && schema_allows_type(prop_schema, "null") {
        return Ok(Value::Null);
    }
    match schema_primary_type(prop_schema) {
        Some("string") => Ok(Value::String(raw.to_owned())),
        Some("boolean") => parse_bool_literal(raw)
            .map(Value::Bool)
            .ok_or_else(|| anyhow!("invalid boolean for {flag_label}: {raw}")),
        Some("integer") => {
            if let Ok(n) = raw.parse::<i64>() {
                Ok(Value::Number(n.into()))
            } else if let Ok(n) = raw.parse::<u64>() {
                Ok(Value::Number(n.into()))
            } else {
                Err(anyhow!("invalid integer for {flag_label}: {raw}"))
            }
        }
        Some("number") => {
            let n: f64 = raw
                .parse()
                .map_err(|_| anyhow!("invalid number for {flag_label}: {raw}"))?;
            let num = serde_json::Number::from_f64(n)
                .ok_or_else(|| anyhow!("non-finite number for {flag_label}: {raw}"))?;
            Ok(Value::Number(num))
        }
        Some("object") => {
            let parsed: Value = serde_json::from_str(raw)
                .with_context(|| format!("invalid JSON object for {flag_label}"))?;
            if !parsed.is_object() {
                return Err(anyhow!("{flag_label} expects a JSON object, got {parsed}"));
            }
            Ok(parsed)
        }
        Some("array") => {
            let trimmed = raw.trim();
            if trimmed.starts_with('[') {
                let parsed: Value = serde_json::from_str(trimmed)
                    .with_context(|| format!("invalid JSON array for {flag_label}"))?;
                if parsed.is_array() {
                    return Ok(parsed);
                }
            }
            let item_schema = prop_schema.and_then(|s| s.get("items"));
            let item = coerce_value(raw, item_schema, flag_label)?;
            Ok(Value::Array(vec![item]))
        }
        Some("null") => {
            if raw == "null" || raw.is_empty() {
                Ok(Value::Null)
            } else {
                Err(anyhow!("{flag_label} expects null, got {raw}"))
            }
        }
        _ => {
            // Untyped or union schema: parse valid JSON literals, fall back to string.
            let trimmed = raw.trim();
            if matches!(trimmed, "true" | "false" | "null")
                || trimmed.starts_with('{')
                || trimmed.starts_with('[')
            {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    return Ok(parsed);
                }
            }
            if let Ok(n) = trimmed.parse::<i64>() {
                return Ok(Value::Number(n.into()));
            }
            if let Ok(n) = trimmed.parse::<f64>() {
                if let Some(num) = serde_json::Number::from_f64(n) {
                    return Ok(Value::Number(num));
                }
            }
            Ok(Value::String(raw.to_owned()))
        }
    }
}

fn merge_json_object(target: &mut Map<String, Value>, raw: &str, source: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let parsed: Value =
        serde_json::from_str(trimmed).with_context(|| format!("invalid JSON in {source}"))?;
    let Value::Object(map) = parsed else {
        return Err(anyhow!("{source} must be a JSON object"));
    };
    for (k, v) in map {
        target.insert(k, v);
    }
    Ok(())
}

/// Converts CLI arguments (and optional stdin payload) into a JSON object
/// matching `tool.input_schema`.
pub fn parse_cli_args(
    cmd_name: &str,
    tool: &McpToolDefinition,
    args: &[String],
    stdin_reader: impl FnOnce() -> Result<String>,
) -> Result<Value> {
    let props = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object);
    let allow_additional = match tool.input_schema.get("additionalProperties") {
        Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) | Some(Value::Object(_)) => true,
        _ => props.is_none_or(Map::is_empty),
    };

    let mut obj = Map::new();
    let mut positional: Vec<String> = Vec::new();
    let mut read_stdin = false;
    let mut stdin_reader = Some(stdin_reader);

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            positional.extend(args[i + 1..].iter().cloned());
            break;
        }
        if arg == "--stdin" || arg == "-" {
            read_stdin = true;
            i += 1;
            continue;
        }
        if arg == "--json" || arg.starts_with("--json=") {
            let raw = if let Some((_, val)) = arg.split_once('=') {
                val.to_owned()
            } else {
                i += 1;
                args.get(i)
                    .cloned()
                    .ok_or_else(|| anyhow!("missing value for --json"))?
            };
            if raw == "-" {
                read_stdin = true;
            } else {
                merge_json_object(&mut obj, &raw, "--json")?;
            }
            i += 1;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (raw_flag, inline_val) = match rest.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (rest, None),
            };
            if let Some(negated) = raw_flag.strip_prefix("no-") {
                if inline_val.is_none() {
                    if let Ok((prop_key, prop_schema)) =
                        resolve_property_key(negated, props, allow_additional)
                    {
                        if schema_allows_type(prop_schema, "boolean") || prop_schema.is_none() {
                            obj.insert(prop_key, Value::Bool(false));
                            i += 1;
                            continue;
                        }
                    }
                }
            }
            let (prop_key, prop_schema) = resolve_property_key(raw_flag, props, allow_additional)?;
            let flag_label = format!("--{raw_flag}");
            let is_bool = schema_primary_type(prop_schema) == Some("boolean");
            let is_array = schema_primary_type(prop_schema) == Some("array");

            let value = if let Some(v) = inline_val {
                coerce_value(v, prop_schema, &flag_label)?
            } else if is_bool {
                if let Some(next) = args.get(i + 1) {
                    if let Some(b) = parse_bool_literal(next) {
                        i += 1;
                        Value::Bool(b)
                    } else {
                        Value::Bool(true)
                    }
                } else {
                    Value::Bool(true)
                }
            } else {
                i += 1;
                let next = args
                    .get(i)
                    .ok_or_else(|| anyhow!("missing value for {flag_label}"))?;
                coerce_value(next, prop_schema, &flag_label)?
            };

            if is_array {
                match (obj.get_mut(&prop_key), value) {
                    (Some(Value::Array(existing)), Value::Array(mut added)) => {
                        existing.append(&mut added);
                    }
                    (_, v) => {
                        obj.insert(prop_key, v);
                    }
                }
            } else {
                obj.insert(prop_key, value);
            }
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            if arg.parse::<f64>().is_ok() {
                positional.push(arg.to_owned());
            } else {
                return Err(anyhow!(
                    "unknown option: {arg}\n{}",
                    format_usage(cmd_name, tool)
                ));
            }
            i += 1;
            continue;
        }
        positional.push(arg.to_owned());
        i += 1;
    }

    if read_stdin {
        if let Some(reader) = stdin_reader.take() {
            let stdin_text = reader()?;
            let mut from_stdin = Map::new();
            merge_json_object(&mut from_stdin, &stdin_text, "stdin")?;
            for (k, v) in obj {
                from_stdin.insert(k, v);
            }
            obj = from_stdin;
        }
    }

    if !positional.is_empty() {
        if positional.len() == 1 && positional[0].trim_start().starts_with('{') {
            let mut from_pos = Map::new();
            merge_json_object(&mut from_pos, &positional[0], "positional JSON argument")?;
            for (k, v) in obj {
                from_pos.insert(k, v);
            }
            obj = from_pos;
        } else {
            let candidate_key = single_unfilled_property(tool, &obj);
            if positional.len() == 1 {
                if let Some(key) = candidate_key {
                    let prop_schema = props.and_then(|p| p.get(&key));
                    let val = coerce_value(&positional[0], prop_schema, &format!("--{key}"))?;
                    obj.insert(key, val);
                } else {
                    return Err(anyhow!(
                        "unexpected positional argument: {}\n{}",
                        positional[0],
                        format_usage(cmd_name, tool)
                    ));
                }
            } else {
                return Err(anyhow!(
                    "unexpected positional arguments: {}\n{}",
                    positional.join(" "),
                    format_usage(cmd_name, tool)
                ));
            }
        }
    }

    if let Some(required) = tool
        .input_schema
        .get("required")
        .and_then(Value::as_array)
    {
        let missing: Vec<&str> = required
            .iter()
            .filter_map(Value::as_str)
            .filter(|key| !obj.contains_key(*key))
            .collect();
        if !missing.is_empty() {
            return Err(anyhow!(
                "missing required argument(s): {}\n{}",
                missing
                    .iter()
                    .map(|k| format!("--{k}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                format_usage(cmd_name, tool)
            ));
        }
    }

    Ok(Value::Object(obj))
}

fn single_unfilled_property(tool: &McpToolDefinition, obj: &Map<String, Value>) -> Option<String> {
    if let Some(required) = tool
        .input_schema
        .get("required")
        .and_then(Value::as_array)
    {
        let unfilled: Vec<&str> = required
            .iter()
            .filter_map(Value::as_str)
            .filter(|key| !obj.contains_key(*key))
            .collect();
        if unfilled.len() == 1 {
            return Some(unfilled[0].to_owned());
        }
    }
    if let Some(props) = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
    {
        let unfilled: Vec<&String> = props.keys().filter(|k| !obj.contains_key(*k)).collect();
        if unfilled.len() == 1 {
            return Some(unfilled[0].clone());
        }
    }
    None
}

/// Checks permission policy before executing an MCP tool from inside `brush`.
pub(crate) fn check_permission(
    ctx: &BrushMcpContext,
    tool: &McpToolDefinition,
    tool_input: &Value,
) -> Result<()> {
    let manager = super::path_scope::permission_manager();
    check_permission_with_manager(ctx, tool, tool_input, manager.as_deref())
}

fn check_permission_with_manager(
    ctx: &BrushMcpContext,
    tool: &McpToolDefinition,
    tool_input: &Value,
    manager: Option<&PermissionManager>,
) -> Result<()> {
    let Some(manager) = manager else {
        return Ok(());
    };
    let decision = manager.evaluate_permission(&PermissionContext {
        tool_name: tool.name.clone(),
        tool_input: tool_input.clone(),
        conversation_id: ctx.conversation_id.clone().unwrap_or_default(),
        user_id: None,
        workspace_path: Some(ctx.workspace_cwd.to_string_lossy().into_owned()),
        mcp_read_only: tool.is_read_only(),
    });
    match decision.result {
        PermissionResult::Granted => Ok(()),
        PermissionResult::Denied(reason) => Err(anyhow!("permission denied: {reason}")),
        PermissionResult::RequiresConfirmation(reason)
            if matches!(
                decision.origin,
                DecisionOrigin::ExplicitRule
                    | DecisionOrigin::ToolSetting
                    | DecisionOrigin::PlanBoundary
                    | DecisionOrigin::NetworkBoundary
            ) =>
        {
            Err(anyhow!(
                "requires explicit confirmation ({reason}); invoke the native `{}` tool directly",
                tool.name
            ))
        }
        PermissionResult::RequiresConfirmation(_) => Ok(()),
    }
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" => "ogg",
        _ => "bin",
    }
}

fn persist_binary_block(
    cmd_name: &str,
    kind: &str,
    mime: &str,
    base64_data: &str,
    ctx: Option<&BrushMcpContext>,
) -> String {
    let ext = extension_for_mime(mime);
    let sanitized_cmd: String = cmd_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let dir = std::env::temp_dir().join("deepseek-code-brush-mcp");
    let filename = format!("{sanitized_cmd}-{}.{ext}", uuid::Uuid::new_v4());
    let path = dir.join(filename);
    let trimmed = base64_data.trim();
    match base64::engine::general_purpose::STANDARD.decode(trimmed) {
        Ok(bytes) => {
            let saved_path =
                if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&path, &bytes).is_ok() {
                    Some(path.display().to_string())
                } else {
                    None
                };
            let attached = kind == "image" && ctx.is_some();
            if let Some(ctx) = ctx.filter(|_| kind == "image") {
                ctx.record_image(BrushImageAttachment {
                    mime_type: mime.to_owned(),
                    data_base64: trimmed.to_owned(),
                    path: saved_path.clone(),
                });
            }
            match (saved_path, attached) {
                (Some(saved), true) => format!(
                    "[{kind} ({mime}, {} bytes) saved to {saved} and attached to this Bash result for visual inspection]",
                    bytes.len()
                ),
                (Some(saved), false) => format!(
                    "[{kind} ({mime}, {} bytes) saved to {saved}; use native Read or MCP tool to inspect visually]",
                    bytes.len()
                ),
                (None, true) => format!(
                    "[{kind} ({mime}, {} bytes) attached to this Bash result for visual inspection]",
                    bytes.len()
                ),
                (None, false) => format!(
                    "[{kind} ({mime}, {} bytes) omitted from shell stdout]",
                    bytes.len()
                ),
            }
        }
        Err(_) => format!("[{kind} ({mime}) omitted from shell stdout]"),
    }
}

/// Formats an MCP `tools/call` wire result into `(stdout, stderr, exit_code)`.
pub fn format_mcp_result(cmd_name: &str, result: &Value) -> (String, String, i32) {
    format_mcp_result_with_ctx(cmd_name, result, None)
}

fn format_mcp_result_with_ctx(
    cmd_name: &str,
    result: &Value,
    ctx: Option<&BrushMcpContext>,
) -> (String, String, i32) {
    let is_error = result.get("isError").and_then(Value::as_bool) == Some(true);
    let mut parts: Vec<String> = Vec::new();

    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        parts.push(text.to_owned());
                    }
                }
                Some(kind @ ("image" | "audio")) => {
                    let mime = block
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("application/octet-stream");
                    let data = block
                        .get("data")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    parts.push(persist_binary_block(cmd_name, kind, mime, data, ctx));
                }
                Some("resource") => {
                    if let Some(res) = block.get("resource") {
                        if let Some(text) = res.get("text").and_then(Value::as_str) {
                            parts.push(text.to_owned());
                        } else if let Some(uri) = res.get("uri").and_then(Value::as_str) {
                            parts.push(format!("[resource: {uri}]"));
                        }
                    }
                }
                Some("resource_link") => {
                    let uri = block.get("uri").and_then(Value::as_str).unwrap_or_default();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if name.is_empty() {
                        parts.push(uri.to_owned());
                    } else {
                        parts.push(format!("{uri} ({name})"));
                    }
                }
                _ => {
                    if let Ok(serialized) = serde_json::to_string(block) {
                        parts.push(serialized);
                    }
                }
            }
        }
    }

    if parts.is_empty() {
        if let Some(structured) = result.get("structuredContent").filter(|v| !v.is_null()) {
            if let Ok(s) = serde_json::to_string_pretty(structured) {
                parts.push(s);
            }
        } else if let Some(legacy) = result.get("toolResult") {
            if let Some(s) = legacy.as_str() {
                parts.push(s.to_owned());
            } else if let Ok(s) = serde_json::to_string_pretty(legacy) {
                parts.push(s);
            }
        } else if let Ok(s) = serde_json::to_string_pretty(result) {
            parts.push(s);
        }
    }

    let mut body = parts.join("\n");
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }

    if is_error {
        (String::new(), body, 1)
    } else {
        (body, String::new(), 0)
    }
}

/// Executes an MCP tool command from inside `brush`.
pub(crate) async fn execute_mcp_builtin(
    cmd_name: &str,
    args: &[String],
    stdin_reader: impl FnOnce() -> Result<String>,
) -> (String, String, i32) {
    let Some(ctx) = current() else {
        return (
            String::new(),
            format!("{cmd_name}: MCP tools are unavailable in this shell context\n"),
            127,
        );
    };
    let Some(tool) = ctx.tools.get(cmd_name).cloned() else {
        return (
            String::new(),
            format!("{cmd_name}: MCP tool is no longer active\n"),
            127,
        );
    };
    if is_help_request(args) {
        return (format_usage(cmd_name, &tool), String::new(), 0);
    }
    let parsed_args = match parse_cli_args(cmd_name, &tool, args, stdin_reader) {
        Ok(v) => v,
        Err(err) => return (String::new(), format!("{cmd_name}: {err}\n"), 2),
    };
    match &ctx.backend {
        McpBackend::Direct(registry) => {
            if let Err(err) = check_permission(&ctx, &tool, &parsed_args) {
                return (String::new(), format!("{cmd_name}: {err}\n"), 126);
            }
            match registry.execute_tool(&tool.name, parsed_args).await {
                Ok(result) => format_mcp_result_with_ctx(cmd_name, &result, Some(&ctx)),
                Err(err) => (String::new(), format!("{cmd_name}: {err:#}\n"), 1),
            }
        }
        McpBackend::Bridge { addr, token } => {
            match bridge_request(
                addr,
                &json!({
                    "token": token,
                    "op": "call",
                    "cmd": cmd_name,
                    "args": parsed_args,
                }),
            )
            .await
            {
                Ok(resp) => {
                    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
                        let stdout = resp
                            .get("stdout")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let stderr = resp
                            .get("stderr")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let code = resp.get("code").and_then(Value::as_i64).unwrap_or(0) as i32;
                        (stdout, stderr, code)
                    } else {
                        let code = resp.get("code").and_then(Value::as_i64).unwrap_or(1) as i32;
                        let err = resp
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("MCP bridge error");
                        (String::new(), format!("{cmd_name}: {err}\n"), code)
                    }
                }
                Err(err) => (String::new(), format!("{cmd_name}: bridge error: {err:#}\n"), 1),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Ephemeral loopback bridge for `dcl brush` subprocesses (e.g. OS sandbox)
// ---------------------------------------------------------------------------

/// Running loopback MCP bridge owned by the host process for one `dcl brush`
/// subprocess invocation. Automatically shuts down on drop.
pub(crate) struct BrushMcpBridge {
    pub addr: String,
    pub token: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for BrushMcpBridge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts an ephemeral loopback bridge on `127.0.0.1:0` so a sandboxed
/// `dcl brush` child process can invoke the host's active MCP tools while
/// enforcing host permissions and capturing image attachments on the host.
pub(crate) async fn start_bridge(ctx: BrushMcpContext) -> Result<BrushMcpBridge> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("Failed to bind brush MCP loopback bridge")?;
    let addr = listener.local_addr()?.to_string();
    let token = uuid::Uuid::new_v4().to_string();
    let expected_token = token.clone();
    let permissions = super::path_scope::permission_manager();

    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let ctx = ctx.clone();
            let expected_token = expected_token.clone();
            let permissions = permissions.clone();
            tokio::spawn(async move {
                let _ = handle_bridge_conn(stream, ctx, expected_token, permissions).await;
            });
        }
    });

    Ok(BrushMcpBridge { addr, token, task })
}

async fn handle_bridge_conn(
    stream: TcpStream,
    ctx: BrushMcpContext,
    expected_token: String,
    permissions: Option<Arc<PermissionManager>>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    let mut buf = BufReader::new(reader);
    if buf.read_line(&mut line).await? == 0 {
        return Ok(());
    }
    let req: Value = match serde_json::from_str(&line) {
        Ok(v) => v,
        Err(err) => {
            write_bridge_json(&mut writer, &json!({"ok": false, "code": 2, "error": format!("invalid request: {err}")})).await?;
            return Ok(());
        }
    };
    if req.get("token").and_then(Value::as_str) != Some(expected_token.as_str()) {
        write_bridge_json(&mut writer, &json!({"ok": false, "code": 126, "error": "unauthorized"})).await?;
        return Ok(());
    }
    let response = match req.get("op").and_then(Value::as_str) {
        Some("list") => {
            let tools: Vec<McpToolDefinition> = ctx.tools.values().cloned().collect();
            json!({ "ok": true, "tools": tools })
        }
        Some("call") => {
            let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or_default();
            let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
            match ctx.tools.get(cmd).cloned() {
                None => json!({"ok": false, "code": 127, "error": "MCP tool is no longer active"}),
                Some(tool) => {
                    if let Err(err) =
                        check_permission_with_manager(&ctx, &tool, &args, permissions.as_deref())
                    {
                        json!({"ok": false, "code": 126, "error": err.to_string()})
                    } else if let McpBackend::Direct(registry) = &ctx.backend {
                        match registry.execute_tool(&tool.name, args).await {
                            Ok(result) => {
                                let (stdout, stderr, code) =
                                    format_mcp_result_with_ctx(cmd, &result, Some(&ctx));
                                json!({
                                    "ok": true,
                                    "stdout": stdout,
                                    "stderr": stderr,
                                    "code": code,
                                })
                            }
                            Err(err) => json!({"ok": false, "code": 1, "error": format!("{err:#}")}),
                        }
                    } else {
                        json!({"ok": false, "code": 1, "error": "nested MCP bridge is unsupported"})
                    }
                }
            }
        }
        _ => json!({"ok": false, "code": 2, "error": "unknown op"}),
    };
    write_bridge_json(&mut writer, &response).await
}

async fn write_bridge_json(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    value: &Value,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

async fn bridge_request(addr: &str, payload: &Value) -> Result<Value> {
    let stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("Cannot connect to brush MCP bridge at {addr}"))?;
    let (reader, mut writer) = stream.into_split();
    write_bridge_json(&mut writer, payload).await?;
    let mut line = String::new();
    let mut buf = BufReader::new(reader);
    buf.read_line(&mut line).await?;
    let resp: Value = serde_json::from_str(line.trim())
        .context("Invalid JSON response from brush MCP bridge")?;
    Ok(resp)
}

/// Connects a `dcl brush` subprocess to the host's loopback MCP bridge and
/// returns a `BrushMcpContext` populated with the active MCP tool schemas.
pub(crate) async fn connect_bridge(addr: &str, token: &str) -> Result<Option<BrushMcpContext>> {
    let resp = bridge_request(addr, &json!({ "token": token, "op": "list" })).await?;
    if resp.get("ok").and_then(Value::as_bool) != Some(true) {
        anyhow::bail!(
            "{}",
            resp.get("error")
                .and_then(Value::as_str)
                .unwrap_or("bridge list failed")
        );
    }
    let tools: Vec<McpToolDefinition> =
        serde_json::from_value(resp.get("tools").cloned().unwrap_or_else(|| json!([])))?;
    Ok(BrushMcpContext::from_bridge(
        addr.to_owned(),
        token.to_owned(),
        tools,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_tool(name: &str, schema: Value) -> McpToolDefinition {
        McpToolDefinition {
            name: name.to_owned(),
            description: "Sample MCP tool description.\nSecond line.".to_owned(),
            input_schema: schema,
            annotations: None,
            server_name: "sample".to_owned(),
        }
    }

    #[test]
    fn command_name_strips_mcp_prefix() {
        assert_eq!(
            command_name_for("mcp__mobile-mcp__mobile_list_available_devices"),
            Some("mobile-mcp__mobile_list_available_devices")
        );
        assert_eq!(command_name_for("ListMcpResources"), None);
        assert_eq!(command_name_for("mcp__"), None);
    }

    #[test]
    fn parses_typed_cli_flags_and_kebab_to_snake() {
        let tool = sample_tool(
            "mcp__mobile-mcp__mobile_click_on_screen_at_coordinates",
            json!({
                "type": "object",
                "properties": {
                    "device_id": { "type": "string" },
                    "x": { "type": "integer" },
                    "y": { "type": "number" },
                    "double_tap": { "type": "boolean" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "meta": { "type": "object" }
                },
                "required": ["device_id", "x", "y"]
            }),
        );
        let args: Vec<String> = vec![
            "--device-id",
            "00123",
            "--x",
            "100",
            "--y=250.5",
            "--double-tap",
            "--tags",
            "a",
            "--tags",
            "b",
            "--meta",
            r#"{"source":"test"}"#,
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let parsed = parse_cli_args("mobile-mcp__click", &tool, &args, || Ok(String::new()))
            .expect("should parse");
        assert_eq!(
            parsed,
            json!({
                "device_id": "00123",
                "x": 100,
                "y": 250.5,
                "double_tap": true,
                "tags": ["a", "b"],
                "meta": {"source": "test"}
            })
        );
    }

    #[test]
    fn parses_json_flag_positional_json_and_stdin_with_flag_overrides() {
        let tool = sample_tool(
            "mcp__mobile-mcp__tap",
            json!({
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "long_press": { "type": "boolean" }
                },
                "required": ["x", "y"]
            }),
        );

        let via_pos = parse_cli_args(
            "mobile-mcp__tap",
            &tool,
            &[r#"{"x":10,"y":20}"#.to_owned()],
            || Ok(String::new()),
        )
        .unwrap();
        assert_eq!(via_pos, json!({"x": 10, "y": 20}));

        let via_stdin = parse_cli_args(
            "mobile-mcp__tap",
            &tool,
            &["--stdin".to_owned(), "--y".to_owned(), "99".to_owned()],
            || Ok(r#"{"x":10,"y":20,"long_press":false}"#.to_owned()),
        )
        .unwrap();
        assert_eq!(via_stdin, json!({"x": 10, "y": 99, "long_press": false}));

        let via_neg = parse_cli_args(
            "mobile-mcp__tap",
            &tool,
            &[
                "--json".to_owned(),
                r#"{"x":1,"y":2,"long_press":true}"#.to_owned(),
                "--no-long-press".to_owned(),
            ],
            || Ok(String::new()),
        )
        .unwrap();
        assert_eq!(via_neg, json!({"x": 1, "y": 2, "long_press": false}));
    }

    #[test]
    fn binds_single_positional_argument_to_sole_required_property() {
        let tool = sample_tool(
            "mcp__mobile-mcp__mobile_open_url",
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" }
                },
                "required": ["url"]
            }),
        );
        let parsed = parse_cli_args(
            "mobile-mcp__mobile_open_url",
            &tool,
            &["https://example.com".to_owned()],
            || Ok(String::new()),
        )
        .unwrap();
        assert_eq!(parsed, json!({"url": "https://example.com"}));
    }

    #[test]
    fn rejects_missing_required_and_unknown_options() {
        let tool = sample_tool(
            "mcp__mobile-mcp__tap",
            json!({
                "type": "object",
                "properties": {
                    "x": { "type": "integer" }
                },
                "required": ["x"]
            }),
        );
        let err = parse_cli_args("mobile-mcp__tap", &tool, &[], || Ok(String::new())).unwrap_err();
        assert!(err.to_string().contains("missing required argument(s): --x"));

        let err = parse_cli_args(
            "mobile-mcp__tap",
            &tool,
            &["--bogus".to_owned(), "1".to_owned()],
            || Ok(String::new()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("unknown option: --bogus"));
    }

    #[test]
    fn formats_text_error_and_image_results() {
        let ok = format_mcp_result(
            "mobile-mcp__list",
            &json!({
                "content": [
                    { "type": "text", "text": "emulator-5554" }
                ]
            }),
        );
        assert_eq!(ok, ("emulator-5554\n".to_owned(), String::new(), 0));

        let err = format_mcp_result(
            "mobile-mcp__list",
            &json!({
                "isError": true,
                "content": [
                    { "type": "text", "text": "device offline" }
                ]
            }),
        );
        assert_eq!(err, (String::new(), "device offline\n".to_owned(), 1));

        let png_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\n");
        let img = format_mcp_result(
            "mobile-mcp__screenshot",
            &json!({
                "content": [
                    { "type": "image", "mimeType": "image/png", "data": png_b64 }
                ]
            }),
        );
        assert_eq!(img.2, 0);
        assert!(img.0.contains("image/png"), "stdout={}", img.0);
        assert!(img.0.contains("saved to"), "stdout={}", img.0);
    }

    #[test]
    fn image_attachments_keep_newest_two_images() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(crate::mcp::McpServerManager::new(dir.path().to_path_buf()));
        let registry = Arc::new(McpToolRegistry::new(manager));
        let tool = sample_tool("mcp__mobile-mcp__shot", json!({"type": "object"}));
        let ctx = BrushMcpContext::from_tools(registry, vec![tool], None, dir.path().to_path_buf())
            .unwrap();
        for i in 1..=3 {
            let b64 = base64::engine::general_purpose::STANDARD.encode(format!("img-{i}"));
            let _ = format_mcp_result_with_ctx(
                "mobile-mcp__shot",
                &json!({
                    "content": [{ "type": "image", "mimeType": "image/png", "data": b64 }]
                }),
                Some(&ctx),
            );
        }
        let images = ctx.take_images();
        assert_eq!(images.len(), 2);
        assert_eq!(
            images[0].data_base64,
            base64::engine::general_purpose::STANDARD.encode("img-2")
        );
        assert_eq!(
            images[1].data_base64,
            base64::engine::general_purpose::STANDARD.encode("img-3")
        );
        assert!(ctx.take_images().is_empty());
    }
}
