//! One MCP session of the remote endpoint: JSON-RPC handling, the built-in
//! tools served through [`McpToolHost`], and the endpoint's own tools
//! (`get_project_context`, `workspace_list`, `workspace_create`,
//! `workspace_switch`). Transport-agnostic; the Bridge maps HTTP onto it.

use crate::db::session_store::{ProjectEdit, Projects, Stores};
use crate::native_engine::mcp_host::{McpHostOptions, McpToolHost};
use crate::permissions::PermissionMode;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Protocol revisions this server speaks, newest first.
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Endpoint settings, `<data dir>/mcp/server/config.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "snake_case")]
pub struct ServerConfig {
    /// `auto` (default), `bypass`, `yolo` (bypass without the sandbox) or
    /// another permission mode name.
    pub permission_mode: String,
    /// Directories `workspace_create` may use. Empty means the home directory.
    pub workspace_roots: Vec<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            permission_mode: "auto".into(),
            workspace_roots: Vec::new(),
        }
    }
}

impl ServerConfig {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("mcp").join("server").join("config.json")
    }

    /// A missing file gives the defaults; a malformed one is an error.
    pub fn load(data_dir: &Path) -> Result<Self> {
        let path = Self::path(data_dir);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("Reading {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
        }
    }

    /// The permission mode and whether the sandbox is off (`yolo`).
    pub fn permissions(&self) -> Result<(PermissionMode, bool)> {
        match self.permission_mode.trim() {
            "yolo" => Ok((PermissionMode::BypassPermissions, true)),
            other => Ok((PermissionMode::parse(other)?, false)),
        }
    }

    pub fn roots(&self) -> Vec<PathBuf> {
        // An account on a multi-user server works only in its own workspace,
        // whatever its configuration file lists.
        if let Some(workspace) = crate::runtime::confined_workspace() {
            return vec![workspace];
        }
        if !self.workspace_roots.is_empty() {
            return self.workspace_roots.clone();
        }
        dirs::home_dir().into_iter().collect()
    }
}

/// What a session needs to open.
pub struct SessionOptions {
    pub data_dir: PathBuf,
    pub stores: Arc<Stores>,
    pub mode: crate::modes::ModeConfig,
    pub config: ServerConfig,
    /// The grant's workspace, or `None` to start in the first root.
    pub workspace: Option<PathBuf>,
    /// The OAuth grant id. Clients such as Gemini open a new session for every
    /// prompt; the workspace they switched to, the tools they loaded and the
    /// shell state are kept per grant so the next session continues from there.
    pub client: Option<String>,
    /// The session id to use when resuming one the client still holds.
    pub id: Option<String>,
    /// Executors shared by the sessions of one client.
    pub hosts: Option<Arc<HostCache>>,
}

/// Executors are dropped after this long without a session using them.
const HOST_IDLE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Each client's executor, kept between its sessions. Gemini opens a session
/// for every tool call; reusing the executor keeps what it holds in memory
/// (the files read before an Edit, loaded tools) and skips reloading the
/// settings, hooks and providers on every call.
#[derive(Default)]
pub struct HostCache {
    hosts: std::sync::Mutex<std::collections::HashMap<String, CachedHost>>,
}

struct CachedHost {
    /// What the executor was opened with; a different mode, permission
    /// setting or workspace needs a new one.
    key: String,
    host: Arc<McpToolHost>,
    last_used: std::time::Instant,
}

impl HostCache {
    fn get(&self, client: &str, key: &str) -> Option<Arc<McpToolHost>> {
        let mut hosts = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let cached = hosts.get_mut(client).filter(|cached| cached.key == key)?;
        cached.last_used = std::time::Instant::now();
        Some(cached.host.clone())
    }

    fn put(&self, client: &str, key: String, host: Arc<McpToolHost>) {
        let now = std::time::Instant::now();
        let mut hosts = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        hosts.retain(|_, cached| now.duration_since(cached.last_used) < HOST_IDLE);
        hosts.insert(
            client.to_owned(),
            CachedHost {
                key,
                host,
                last_used: now,
            },
        );
    }
}

fn host_key(mode: &crate::modes::ModeConfig, config: &ServerConfig, workspace: &Path) -> String {
    format!(
        "{}\n{}\n{}",
        serde_json::to_string(mode).unwrap_or_default(),
        config.permission_mode,
        workspace.display()
    )
}

/// What one client keeps between sessions, `<data dir>/mcp/server/clients/<grant id>.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
struct ClientState {
    workspace: Option<PathBuf>,
    loaded_tools: Vec<String>,
}

impl ClientState {
    fn path(data_dir: &Path, client: &str) -> Option<PathBuf> {
        let valid = !client.is_empty()
            && client.len() <= 64
            && client
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-');
        valid.then(|| {
            data_dir
                .join("mcp")
                .join("server")
                .join("clients")
                .join(format!("{client}.json"))
        })
    }

    fn load(data_dir: &Path, client: &str) -> Self {
        Self::path(data_dir, client)
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, data_dir: &Path, client: &str) -> Result<()> {
        let path = Self::path(data_dir, client).context("Invalid client id")?;
        let dir = path.parent().context("Invalid client state path")?;
        std::fs::create_dir_all(dir).with_context(|| format!("Creating {}", dir.display()))?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec_pretty(self)?)?;
        file.persist(&path)?;
        Ok(())
    }
}

pub struct McpSession {
    id: String,
    /// The conversation id tool calls run under: per client when known.
    conv_id: String,
    client: Option<String>,
    hosts: Option<Arc<HostCache>>,
    data_dir: PathBuf,
    stores: Arc<Stores>,
    mode: crate::modes::ModeConfig,
    config: ServerConfig,
    host: RwLock<Arc<McpToolHost>>,
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text.into()}], "isError": is_error})
}

/// Canonical form of a path that may not exist yet: the nearest existing
/// ancestor is resolved and the rest appended, so `..` cannot escape a root.
fn resolve_new(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("Path must be absolute: {}", path.display());
    }
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        let name = existing
            .file_name()
            .with_context(|| format!("Invalid path: {}", path.display()))?
            .to_owned();
        if name == ".." {
            bail!("Path must not contain '..': {}", path.display());
        }
        rest.push(name);
        if !existing.pop() {
            bail!("Invalid path: {}", path.display());
        }
    }
    let mut resolved = existing.canonicalize()?;
    for name in rest.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Whether `path` is a trusted folder of a workspace that is not archived.
fn trusted_folder(stores: &Stores, path: &Path) -> bool {
    stores.projects().is_ok_and(|projects| {
        projects
            .iter()
            .filter(|project| !project.is_archived)
            .flat_map(|project| project.folders.iter())
            .any(|folder| folder.trusted && Path::new(&folder.path) == path)
    })
}

/// Keywords of the JSON Schema subset every MCP client accepts. Gemini's
/// function declarations reject the rest (`oneOf`, type lists,
/// `exclusiveMinimum`, `additionalProperties`, ...), and a single unsupported
/// keyword makes it drop every tool of the server.
const PORTABLE_KEYWORDS: &[&str] = &[
    "type",
    "description",
    "properties",
    "required",
    "items",
    "enum",
    "anyOf",
    "nullable",
    "format",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "title",
];

/// `schema` reduced to [`PORTABLE_KEYWORDS`]: `oneOf` becomes `anyOf`, `const`
/// a one-value `enum`, and a type list one type (with `nullable`) or an `anyOf`.
fn portable_schema(schema: &Value) -> Value {
    let Some(object) = schema.as_object() else {
        return schema.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        match key.as_str() {
            "properties" => {
                let properties = value
                    .as_object()
                    .map(|map| {
                        map.iter()
                            .map(|(name, item)| (name.clone(), portable_schema(item)))
                            .collect()
                    })
                    .unwrap_or_default();
                out.insert(key.clone(), Value::Object(properties));
            }
            "items" => {
                out.insert(key.clone(), portable_schema(value));
            }
            "anyOf" | "oneOf" => {
                let variants = value
                    .as_array()
                    .map(|items| items.iter().map(portable_schema).collect())
                    .unwrap_or_default();
                out.insert("anyOf".into(), Value::Array(variants));
            }
            "const" => {
                out.insert("enum".into(), json!([value]));
            }
            "type" if value.is_array() => {
                let types: Vec<&str> = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let concrete: Vec<&str> = types.iter().copied().filter(|t| *t != "null").collect();
                if types.contains(&"null") {
                    out.insert("nullable".into(), json!(true));
                }
                match concrete.as_slice() {
                    [] => {}
                    [only] => {
                        out.insert("type".into(), json!(only));
                    }
                    many => {
                        let variants: Vec<Value> =
                            many.iter().map(|t| json!({"type": t})).collect();
                        out.insert("anyOf".into(), Value::Array(variants));
                    }
                }
            }
            other if PORTABLE_KEYWORDS.contains(&other) => {
                out.insert(key.clone(), value.clone());
            }
            _ => {}
        }
    }
    Value::Object(out)
}

fn within(path: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| path.starts_with(root))
}

impl McpSession {
    pub fn open(options: SessionOptions) -> Result<Self> {
        let state = options
            .client
            .as_deref()
            .map(|client| ClientState::load(&options.data_dir, client))
            .unwrap_or_default();
        // A workspace switched to earlier is kept while it is still trusted.
        let switched = state
            .workspace
            .clone()
            .filter(|path| trusted_folder(&options.stores, path));
        let workspace = match switched.or(options.workspace) {
            Some(path) => path,
            None => options
                .config
                .roots()
                .into_iter()
                .next()
                .context("No workspace root is configured")?,
        };
        let id = options
            .id
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let conv_id = match &options.client {
            Some(client) => format!("mcp-{client}"),
            None => format!("mcp-{id}"),
        };
        let key = host_key(&options.mode, &options.config, &workspace);
        let cached = match (&options.hosts, &options.client) {
            (Some(hosts), Some(client)) => hosts.get(client, &key),
            _ => None,
        };
        let host = match cached {
            Some(host) => host,
            None => {
                let host = Arc::new(Self::open_host(
                    &options.data_dir,
                    &conv_id,
                    &options.mode,
                    &options.config,
                    workspace,
                    state.loaded_tools,
                )?);
                if let (Some(hosts), Some(client)) = (&options.hosts, &options.client) {
                    hosts.put(client, key, host.clone());
                }
                host
            }
        };
        Ok(Self {
            id,
            conv_id,
            client: options.client,
            hosts: options.hosts,
            data_dir: options.data_dir,
            stores: options.stores,
            mode: options.mode,
            config: options.config,
            host: RwLock::new(host),
        })
    }

    fn open_host(
        data_dir: &Path,
        id: &str,
        mode: &crate::modes::ModeConfig,
        config: &ServerConfig,
        workspace: PathBuf,
        loaded_tools: Vec<String>,
    ) -> Result<McpToolHost> {
        let (permission_mode, _sandbox_off) = config.permissions()?;
        McpToolHost::open(McpHostOptions {
            data_dir: data_dir.to_path_buf(),
            workspace,
            session_id: id.to_owned(),
            mode: mode.clone(),
            permission_mode,
            loaded_tools,
        })
    }

    /// Saves what the next session of this client continues from.
    async fn save_client_state(&self) -> Result<()> {
        let Some(client) = &self.client else {
            return Ok(());
        };
        let host = self.host.read().await.clone();
        let state = ClientState {
            workspace: Some(host.workspace().to_path_buf()),
            loaded_tools: host.loaded_tools().await,
        };
        state.save(&self.data_dir, client)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn mode(&self) -> &str {
        &self.mode.id
    }

    pub async fn workspace(&self) -> PathBuf {
        self.host.read().await.workspace().to_path_buf()
    }

    /// Handles one JSON-RPC message. Notifications and responses return `None`.
    pub async fn handle(&self, message: Value) -> Option<Value> {
        let method = message["method"].as_str()?.to_owned();
        let Some(id) = message.get("id").cloned() else {
            return None;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        Some(match method.as_str() {
            "initialize" => rpc_result(id, Self::initialize(&params)),
            "ping" => rpc_result(id, json!({})),
            "tools/list" => match self.tools_list().await {
                Ok(tools) => rpc_result(id, json!({"tools": tools})),
                Err(error) => rpc_error(id, -32603, format!("{error:#}")),
            },
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Some(rpc_error(id, -32602, "Missing tool name"));
                };
                let arguments = match params.get("arguments") {
                    None | Some(Value::Null) => json!({}),
                    Some(value) if value.is_object() => value.clone(),
                    Some(_) => return Some(rpc_error(id, -32602, "arguments must be an object")),
                };
                rpc_result(id, self.call(name, arguments).await)
            }
            _ => rpc_error(id, -32601, format!("Method not found: {method}")),
        })
    }

    fn initialize(params: &Value) -> Value {
        let requested = params["protocolVersion"].as_str().unwrap_or_default();
        let version = PROTOCOL_VERSIONS
            .iter()
            .find(|version| **version == requested)
            .unwrap_or(&PROTOCOL_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "deepseek-code", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Tools run on the user's computer in the current workspace. Call get_project_context before starting a task.",
        })
    }

    async fn tools_list(&self) -> Result<Vec<Value>> {
        let host = self.host.read().await.clone();
        let mut tools: Vec<Value> = own_tools();
        for tool in host.tools().await? {
            let read_only = McpToolHost::is_read_only(&tool.name);
            tools.push(json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema,
                "annotations": {"readOnlyHint": read_only, "destructiveHint": !read_only},
            }));
        }
        for tool in &mut tools {
            tool["inputSchema"] = portable_schema(&tool["inputSchema"]);
        }
        Ok(tools)
    }

    async fn call(&self, name: &str, arguments: Value) -> Value {
        let own = match name {
            "get_project_context" => Some(self.project_context().await),
            "workspace_list" => Some(self.workspace_list().await),
            "workspace_create" => Some(self.workspace_create(&arguments).await),
            "workspace_switch" => Some(self.workspace_switch(&arguments).await),
            _ => None,
        };
        if let Some(result) = own {
            return match result {
                Ok(value) => text_result(
                    serde_json::to_string_pretty(&value).unwrap_or_default(),
                    false,
                ),
                Err(error) => text_result(format!("Error: {error:#}"), true),
            };
        }
        let host = self.host.read().await.clone();
        let (output, failed) = host.call(name, arguments).await;
        if name == "ToolLoad" && !failed {
            if let Err(error) = self.save_client_state().await {
                tracing::warn!(module = "McpServer", error = %format!("{error:#}"), "Saving the client state failed");
            }
        }
        text_result(output, failed)
    }

    async fn project_context(&self) -> Result<Value> {
        let workspace = self.workspace().await;
        let mut instructions = Vec::new();
        for name in ["AGENTS.md", "CLAUDE.md"] {
            let path = workspace.join(name);
            if let Ok(text) = std::fs::read_to_string(&path) {
                instructions.push(json!({"file": path, "content": text}));
            }
        }
        // `yolo` turning the sandbox off is not wired into the executor yet; it
        // runs as bypass, and the reported sandbox is the one commands get.
        let (permission_mode, _sandbox_off) = self.config.permissions()?;
        let settings = crate::tools::sandbox::settings(&self.data_dir, &workspace);
        let sandbox = crate::tools::sandbox::effective_mode(&settings, permission_mode)
            .as_str()
            .to_owned();
        let host = self.host.read().await.clone();
        let tools: Vec<String> = host
            .tools()
            .await?
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        Ok(json!({
            "workspace": workspace,
            "platform": std::env::consts::OS,
            "mode": self.mode.id,
            "permission_mode": self.config.permission_mode,
            "sandbox": sandbox,
            "tools": tools,
            "instructions": instructions,
        }))
    }

    async fn workspace_list(&self) -> Result<Value> {
        let current = self.workspace().await;
        let stores = self.stores.clone();
        let projects = tokio::task::spawn_blocking(move || stores.projects()).await??;
        let list: Vec<Value> = projects
            .into_iter()
            .filter(|project| !project.is_archived)
            .map(|project| {
                let active = project
                    .folders
                    .iter()
                    .any(|folder| Path::new(&folder.path) == current);
                json!({
                    "id": project.id,
                    "name": project.name,
                    "folders": project.folders.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
                    "current": active,
                })
            })
            .collect();
        Ok(json!({"current": current, "workspaces": list}))
    }

    async fn workspace_create(&self, arguments: &Value) -> Result<Value> {
        let name = arguments["name"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .context("name is required")?
            .to_owned();
        let roots = self.config.roots();
        let paths: Vec<PathBuf> = match &arguments["path"] {
            Value::Null => vec![roots
                .first()
                .context("No workspace root is configured")?
                .join(&name)],
            Value::String(path) => vec![PathBuf::from(path)],
            Value::Array(items) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(PathBuf::from)
                        .context("path entries must be strings")
                })
                .collect::<Result<_>>()?,
            _ => bail!("path must be a string or an array of strings"),
        };
        if paths.is_empty() {
            bail!("path must not be empty");
        }
        let mut folders = Vec::new();
        for path in &paths {
            let resolved = resolve_new(path)?;
            if !within(&resolved, &roots) {
                bail!(
                    "{} is outside the workspace roots ({})",
                    resolved.display(),
                    roots
                        .iter()
                        .map(|r| r.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            folders.push(resolved);
        }
        for folder in &folders {
            std::fs::create_dir_all(folder)
                .with_context(|| format!("Creating {}", folder.display()))?;
        }
        let folders: Vec<String> = folders
            .iter()
            .map(|folder| folder.to_string_lossy().into_owned())
            .collect();
        let stores = self.stores.clone();
        let edit = ProjectEdit {
            name: Some(name),
            folders: Some(folders.clone()),
            ..Default::default()
        };
        let project = tokio::task::spawn_blocking(move || -> Result<_> {
            let id = uuid::Uuid::new_v4().to_string();
            stores.create_project(&id, &edit)?;
            stores.trust_project(&id, &folders)
        })
        .await??;
        Ok(json!({
            "id": project.id,
            "name": project.name,
            "folders": project.folders.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        }))
    }

    async fn workspace_switch(&self, arguments: &Value) -> Result<Value> {
        let target = arguments["workspace"]
            .as_str()
            .or_else(|| arguments["id"].as_str())
            .or_else(|| arguments["path"].as_str())
            .context("workspace is required: a workspace id or one of its folders")?
            .to_owned();
        let stores = self.stores.clone();
        let projects = tokio::task::spawn_blocking(move || stores.projects()).await??;
        let folder = projects
            .iter()
            .filter(|project| !project.is_archived)
            .find_map(|project| {
                if project.id == target || project.name == target {
                    return project.folders.first();
                }
                project.folders.iter().find(|folder| folder.path == target)
            })
            .with_context(|| format!("No workspace matches {target}; see workspace_list"))?;
        if !folder.trusted {
            bail!("{} is not trusted", folder.path);
        }
        let workspace = PathBuf::from(&folder.path);
        let loaded = self.host.read().await.loaded_tools().await;
        let host = Arc::new(Self::open_host(
            &self.data_dir,
            &self.conv_id,
            &self.mode,
            &self.config,
            workspace.clone(),
            loaded,
        )?);
        if let (Some(hosts), Some(client)) = (&self.hosts, &self.client) {
            hosts.put(
                client,
                host_key(&self.mode, &self.config, &workspace),
                host.clone(),
            );
        }
        *self.host.write().await = host;
        self.save_client_state().await?;
        Ok(json!({"current": workspace}))
    }
}

fn own_tools() -> Vec<Value> {
    let read = json!({"readOnlyHint": true, "destructiveHint": false});
    vec![
        json!({
            "name": "get_project_context",
            "description": "Call this first. Returns the current workspace path, platform, project instructions (AGENTS.md, CLAUDE.md), permission mode, sandbox and the available tools.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": read,
        }),
        json!({
            "name": "workspace_list",
            "description": "List the workspaces (DeepSeek Code projects) and mark the current one.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": read,
        }),
        json!({
            "name": "workspace_create",
            "description": "Create and trust a workspace. Missing directories are created. Paths must be absolute and inside the configured workspace roots; without path the workspace is <first root>/<name>. Does not switch to it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Workspace name"},
                    "path": {
                        "description": "One absolute folder path, or several",
                        "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}]
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false},
        }),
        json!({
            "name": "workspace_switch",
            "description": "Switch this session to another trusted workspace, by id, name or folder path from workspace_list.",
            "inputSchema": {
                "type": "object",
                "properties": {"workspace": {"type": "string", "description": "Workspace id, name or folder path"}},
                "required": ["workspace"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false},
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        data: tempfile::TempDir,
        root: tempfile::TempDir,
        stores: Arc<Stores>,
        hosts: Option<Arc<HostCache>>,
        session: McpSession,
    }

    impl Fixture {
        /// Another session, as a client opens for its next prompt.
        fn open(&self, client: Option<&str>) -> McpSession {
            McpSession::open(SessionOptions {
                data_dir: self.data.path().to_path_buf(),
                stores: self.stores.clone(),
                mode: crate::modes::ModeConfig::default_code(),
                config: ServerConfig {
                    permission_mode: "auto".into(),
                    workspace_roots: vec![self.root.path().to_path_buf()],
                },
                workspace: Some(self.root.path().canonicalize().unwrap().join("start")),
                client: client.map(str::to_owned),
                id: None,
                hosts: self.hosts.clone(),
            })
            .unwrap()
        }
    }

    fn fixture(mode: crate::modes::ModeConfig) -> Fixture {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap().join("start");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("AGENTS.md"), "Use tabs.").unwrap();
        std::fs::write(workspace.join("hello.txt"), "hello from disk\n").unwrap();
        let stores = crate::runtime::RuntimePaths::new(data.path().to_path_buf())
            .unwrap()
            .open_database()
            .unwrap();
        let config = ServerConfig {
            permission_mode: "auto".into(),
            workspace_roots: vec![root.path().to_path_buf()],
        };
        let session = McpSession::open(SessionOptions {
            data_dir: data.path().to_path_buf(),
            stores: stores.clone(),
            mode,
            config,
            workspace: Some(workspace),
            client: None,
            id: None,
            hosts: None,
        })
        .unwrap();
        Fixture {
            data,
            root,
            stores,
            hosts: None,
            session,
        }
    }

    async fn rpc(session: &McpSession, method: &str, params: Value) -> Value {
        session
            .handle(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .await
            .expect("a request gets a response")
    }

    async fn call(session: &McpSession, name: &str, arguments: Value) -> (String, bool) {
        let response = rpc(
            session,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
        .await;
        let result = &response["result"];
        (
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            result["isError"] == true,
        )
    }

    #[tokio::test]
    async fn initialize_negotiates_the_version_and_notifications_get_no_reply() {
        let f = fixture(crate::modes::ModeConfig::default_code());
        let response = rpc(
            &f.session,
            "initialize",
            json!({"protocolVersion": "2025-03-26"}),
        )
        .await;
        assert_eq!(response["result"]["protocolVersion"], "2025-03-26");
        let response = rpc(
            &f.session,
            "initialize",
            json!({"protocolVersion": "1999-01-01"}),
        )
        .await;
        assert_eq!(response["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
        assert!(f
            .session
            .handle(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await
            .is_none());
        let response = rpc(&f.session, "nope", json!({})).await;
        assert_eq!(response["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn tools_follow_the_mode_and_carry_annotations() {
        let pi = crate::modes::load(tempfile::tempdir().unwrap().path())
            .find("pi")
            .cloned()
            .expect("the built-in pi mode");
        let f = fixture(pi);
        let response = rpc(&f.session, "tools/list", json!({})).await;
        let tools = response["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in [
            "get_project_context",
            "workspace_list",
            "workspace_create",
            "workspace_switch",
            "Bash",
            "Read",
            "Edit",
            "Write",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} missing from {names:?}"
            );
        }
        assert!(
            !names.contains(&"Grep"),
            "pi mode does not offer Grep: {names:?}"
        );
        let read = tools.iter().find(|t| t["name"] == "Read").unwrap();
        assert_eq!(read["annotations"]["readOnlyHint"], true);
        let bash = tools.iter().find(|t| t["name"] == "Bash").unwrap();
        assert_eq!(bash["annotations"]["readOnlyHint"], false);
        assert!(bash["inputSchema"].is_object());

        let (_, failed) = call(&f.session, "Grep", json!({"pattern": "x"})).await;
        assert!(failed, "a tool outside the mode is refused");
    }

    #[tokio::test]
    async fn the_code_mode_never_offers_model_driven_tools() {
        let f = fixture(crate::modes::ModeConfig::default_code());
        let response = rpc(&f.session, "tools/list", json!({})).await;
        let names: Vec<String> = response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect();
        for hidden in ["Agent", "AskUserQuestion", "ExitPlanMode"] {
            assert!(
                !names.iter().any(|n| n == hidden),
                "{hidden} offered: {names:?}"
            );
        }
        assert!(names.iter().any(|n| n == "Read"));
    }

    #[tokio::test]
    async fn read_runs_through_the_executor_in_the_workspace() {
        let f = fixture(crate::modes::ModeConfig::default_code());
        let workspace = f.session.workspace().await;
        let (text, failed) = call(
            &f.session,
            "Read",
            json!({"file_path": workspace.join("hello.txt")}),
        )
        .await;
        assert!(!failed, "{text}");
        assert!(text.contains("hello from disk"), "{text}");
    }

    #[tokio::test]
    async fn project_context_reports_instructions_and_mode() {
        let f = fixture(crate::modes::ModeConfig::default_code());
        let (text, failed) = call(&f.session, "get_project_context", json!({})).await;
        assert!(!failed, "{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["mode"], "code");
        assert_eq!(value["permission_mode"], "auto");
        assert_eq!(value["instructions"][0]["content"], "Use tabs.");
        assert!(value["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "Read"));
    }

    #[tokio::test]
    async fn workspaces_are_created_inside_roots_and_switched() {
        let f = fixture(crate::modes::ModeConfig::default_code());
        let root = f.root.path().canonicalize().unwrap();

        let (text, failed) = call(&f.session, "workspace_create", json!({"name": "demo"})).await;
        assert!(!failed, "{text}");
        assert!(root.join("demo").is_dir(), "default path is <root>/<name>");

        let (text, failed) = call(
            &f.session,
            "workspace_create",
            json!({"name": "multi", "path": [root.join("a/b"), root.join("c")]}),
        )
        .await;
        assert!(!failed, "{text}");
        assert!(root.join("a/b").is_dir() && root.join("c").is_dir());

        let outside = tempfile::tempdir().unwrap();
        let (text, failed) = call(
            &f.session,
            "workspace_create",
            json!({"name": "bad", "path": outside.path().join("x")}),
        )
        .await;
        assert!(
            failed && text.contains("outside the workspace roots"),
            "{text}"
        );
        assert!(!outside.path().join("x").exists());
        let (text, failed) = call(
            &f.session,
            "workspace_create",
            json!({"name": "escape", "path": format!("{}/../escape", root.display())}),
        )
        .await;
        assert!(failed, "{text}");
        let (text, failed) = call(
            &f.session,
            "workspace_create",
            json!({"path": root.join("n")}),
        )
        .await;
        assert!(failed && text.contains("name is required"), "{text}");

        let (text, _) = call(&f.session, "workspace_list", json!({})).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        let names: Vec<&str> = list["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["name"].as_str())
            .collect();
        assert!(
            names.contains(&"demo") && names.contains(&"multi"),
            "{names:?}"
        );

        let (text, failed) =
            call(&f.session, "workspace_switch", json!({"workspace": "demo"})).await;
        assert!(!failed, "{text}");
        assert_eq!(f.session.workspace().await, root.join("demo"));
        let (text, _) = call(&f.session, "workspace_list", json!({})).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        let current = list["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["current"] == true)
            .unwrap();
        assert_eq!(current["name"], "demo");

        let (text, failed) = call(
            &f.session,
            "workspace_switch",
            json!({"workspace": "missing"}),
        )
        .await;
        assert!(failed && text.contains("workspace_list"), "{text}");
    }

    #[test]
    fn config_defaults_and_yolo() {
        let data = tempfile::tempdir().unwrap();
        let config = ServerConfig::load(data.path()).unwrap();
        assert_eq!(config.permission_mode, "auto");
        assert_eq!(config.permissions().unwrap(), (PermissionMode::Auto, false));
        let yolo = ServerConfig {
            permission_mode: "yolo".into(),
            ..Default::default()
        };
        assert_eq!(
            yolo.permissions().unwrap(),
            (PermissionMode::BypassPermissions, true)
        );
        let path = ServerConfig::path(data.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        assert!(ServerConfig::load(data.path()).is_err());
    }

    async fn tool_names(session: &McpSession) -> Vec<String> {
        rpc(session, "tools/list", json!({})).await["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn every_listed_schema_stays_inside_the_portable_subset() {
        fn check(schema: &Value, path: &str) {
            let Some(object) = schema.as_object() else {
                return;
            };
            for (key, value) in object {
                assert!(PORTABLE_KEYWORDS.contains(&key.as_str()), "{path}: {key}");
                match key.as_str() {
                    "type" => assert!(value.is_string(), "{path}: type {value}"),
                    "properties" => {
                        for (name, item) in value.as_object().unwrap() {
                            check(item, &format!("{path}.{name}"));
                        }
                    }
                    "items" => check(value, &format!("{path}[]")),
                    "anyOf" => value
                        .as_array()
                        .unwrap()
                        .iter()
                        .for_each(|v| check(v, path)),
                    _ => {}
                }
            }
        }
        let f = fixture(crate::modes::ModeConfig::default_code());
        let list = rpc(&f.session, "tools/list", json!({})).await;
        for tool in list["result"]["tools"].as_array().unwrap() {
            check(&tool["inputSchema"], tool["name"].as_str().unwrap());
        }
        assert!(!tool_names(&f.session)
            .await
            .contains(&"SendMessage".to_owned()));
    }

    #[test]
    fn portable_schema_rewrites_unsupported_keywords() {
        let schema = json!({
            "$schema": "x", "type": "object", "additionalProperties": false,
            "properties": {
                "default": {"type": ["string", "null"], "default": "a", "pattern": "^a"},
                "either": {"oneOf": [{"type": "string"}, {"const": 3}]},
                "many": {"type": ["string", "object"]},
                "n": {"type": "integer", "exclusiveMinimum": 0, "minimum": 1}
            },
            "required": ["n"]
        });
        assert_eq!(
            portable_schema(&schema),
            json!({
                "type": "object",
                "properties": {
                    "default": {"type": "string", "nullable": true},
                    "either": {"anyOf": [{"type": "string"}, {"enum": [3]}]},
                    "many": {"anyOf": [{"type": "string"}, {"type": "object"}]},
                    "n": {"type": "integer", "minimum": 1}
                },
                "required": ["n"]
            })
        );
    }

    #[tokio::test]
    async fn a_client_continues_in_its_workspace_with_its_loaded_tools() {
        let f = fixture(crate::modes::ModeConfig::default_code());
        let first = f.open(Some("client1"));
        let (text, failed) = call(&first, "workspace_create", json!({"name": "next"})).await;
        assert!(!failed, "{text}");
        let (text, failed) = call(&first, "workspace_switch", json!({"workspace": "next"})).await;
        assert!(!failed, "{text}");
        assert!(!tool_names(&first).await.contains(&"NotebookEdit".to_owned()));
        let (text, failed) = call(&first, "ToolLoad", json!({"names": ["NotebookEdit"]})).await;
        assert!(!failed, "{text}");
        assert!(
            tool_names(&first).await.contains(&"NotebookEdit".to_owned()),
            "loaded in this session"
        );

        let next = f.root.path().canonicalize().unwrap().join("next");
        let second = f.open(Some("client1"));
        assert_eq!(second.workspace().await, next);
        assert!(tool_names(&second).await.contains(&"NotebookEdit".to_owned()));

        // Another client, and a session without one, start fresh.
        for other in [f.open(Some("client2")), f.open(None)] {
            assert_eq!(other.workspace().await.file_name().unwrap(), "start");
            assert!(!tool_names(&other).await.contains(&"NotebookEdit".to_owned()));
        }

        // A workspace that was archived since is not resumed.
        let projects = f.stores.projects().unwrap();
        let project = projects.iter().find(|p| p.name == "next").unwrap();
        let archive = ProjectEdit {
            archived: Some(true),
            ..Default::default()
        };
        f.stores.edit_project(&project.id, &archive).unwrap();
        assert_eq!(
            f.open(Some("client1"))
                .workspace()
                .await
                .file_name()
                .unwrap(),
            "start"
        );
    }

    #[tokio::test]
    async fn sessions_of_one_client_share_its_executor() {
        let mut f = fixture(crate::modes::ModeConfig::default_code());
        f.hosts = Some(Arc::new(HostCache::default()));
        let file = f.root.path().canonicalize().unwrap().join("start/edit.txt");
        std::fs::write(&file, "one\n").unwrap();
        // Edit refuses a file this conversation has not read.
        let (text, failed) = call(&f.open(Some("c")), "Read", json!({"file_path": file})).await;
        assert!(!failed, "{text}");
        let edit = json!({"file_path": file, "old_string": "one", "new_string": "two"});
        let (text, failed) = call(&f.open(Some("c")), "Edit", edit.clone()).await;
        assert!(
            !failed,
            "a new session of the same client remembers the Read: {text}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
        // Another client has not read it.
        std::fs::write(&file, "one\n").unwrap();
        let (text, failed) = call(&f.open(Some("d")), "Edit", edit).await;
        assert!(failed, "{text}");
    }

    #[tokio::test]
    async fn tool_results_are_the_text_the_model_gets() {
        let f = fixture(crate::modes::ModeConfig::default_code());
        let workspace = f.session.workspace().await;
        let (text, failed) = call(
            &f.session,
            "Read",
            json!({"file_path": workspace.join("hello.txt")}),
        )
        .await;
        assert!(!failed, "{text}");
        assert!(text.contains("1\thello from disk"), "{text}");
        assert!(
            !text.trim_start().starts_with('{'),
            "not the raw JSON: {text}"
        );
    }
}
