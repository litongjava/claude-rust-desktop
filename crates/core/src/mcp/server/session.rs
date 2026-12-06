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
}

pub struct McpSession {
    id: String,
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

fn within(path: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| path.starts_with(root))
}

impl McpSession {
    pub fn open(options: SessionOptions) -> Result<Self> {
        let workspace = match options.workspace {
            Some(path) => path,
            None => options
                .config
                .roots()
                .into_iter()
                .next()
                .context("No workspace root is configured")?,
        };
        let id = uuid::Uuid::new_v4().to_string();
        let host = Self::open_host(
            &options.data_dir,
            &id,
            &options.mode,
            &options.config,
            workspace,
        )?;
        Ok(Self {
            id,
            data_dir: options.data_dir,
            stores: options.stores,
            mode: options.mode,
            config: options.config,
            host: RwLock::new(Arc::new(host)),
        })
    }

    fn open_host(
        data_dir: &Path,
        id: &str,
        mode: &crate::modes::ModeConfig,
        config: &ServerConfig,
        workspace: PathBuf,
    ) -> Result<McpToolHost> {
        let (permission_mode, _sandbox_off) = config.permissions()?;
        McpToolHost::open(McpHostOptions {
            data_dir: data_dir.to_path_buf(),
            workspace,
            session_id: id.to_owned(),
            mode: mode.clone(),
            permission_mode,
        })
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
        let host = Self::open_host(
            &self.data_dir,
            &self.id,
            &self.mode,
            &self.config,
            workspace.clone(),
        )?;
        *self.host.write().await = Arc::new(host);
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
                        "oneOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}]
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
        _data: tempfile::TempDir,
        root: tempfile::TempDir,
        session: McpSession,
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
            stores,
            mode,
            config,
            workspace: Some(workspace),
        })
        .unwrap();
        Fixture {
            _data: data,
            root,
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
}
