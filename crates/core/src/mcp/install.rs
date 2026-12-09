use super::{tool_executor::normalize_name, McpServerConfig, McpToolRegistry};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub(crate) fn definition() -> crate::tools::ToolDefinition {
    let strings = json!({"type":"object","additionalProperties":{"type":"string"}});
    crate::tools::ToolDefinition {
        name: "McpInstall".into(),
        summary: Some("Register and start an MCP server in the current mode only".into()),
        description: "Register a new MCP server and enable it only in the current workspace's active mode. For stdio, provide the executable and separate arguments, not a shell command line. For a remote server provide transport and url. Does not overwrite registrations or install OS packages. Other modes can opt in with /mcp enable ID. Do not put secrets in tool arguments.".into(),
        input_schema: json!({"type":"object","additionalProperties":false,"required":["id"],"properties":{
            "id":{"type":"string","minLength":1,"pattern":"^[a-zA-Z0-9_-]+$"},"name":{"type":"string"},
            "transport":{"type":"string","enum":["stdio","http","sse","ws"],"default":"stdio"},
            "command":{"type":"string"},"args":{"type":"array","items":{"type":"string"}},
            "env":strings,"cwd":{"type":"string"},"url":{"type":"string"},"headers":strings
        }}),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    id: String,
    name: Option<String>,
    transport: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    cwd: Option<PathBuf>,
    url: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
}

fn config(input: &Value) -> Result<McpServerConfig> {
    let i: Input = serde_json::from_value(input.clone())?;
    ensure!(
        !i.id.is_empty() && i.id == normalize_name(&i.id) && !i.id.contains("__") && i.id != "ide",
        "Invalid or reserved MCP server id"
    );
    match i.transport.as_deref().unwrap_or("stdio") {
        "stdio" => ensure!(
            i.command.as_deref().is_some_and(|s| !s.trim().is_empty())
                && i.url.is_none()
                && i.headers.is_empty(),
            "stdio requires command and does not accept url or headers"
        ),
        transport @ ("http" | "sse" | "ws") => {
            ensure!(
                i.command.is_none() && i.args.is_empty() && i.env.is_empty() && i.cwd.is_none(),
                "Remote transports do not accept command, args, env or cwd"
            );
            let url =
                reqwest::Url::parse(i.url.as_deref().context("Remote transport requires url")?)?;
            ensure!(
                url.has_host()
                    && match transport {
                        "ws" => matches!(url.scheme(), "ws" | "wss"),
                        _ => matches!(url.scheme(), "http" | "https"),
                    },
                "URL scheme does not match transport"
            );
        }
        _ => anyhow::bail!("Unsupported MCP transport"),
    }
    Ok(McpServerConfig {
        name: i.name.unwrap_or_else(|| i.id.clone()),
        id: i.id,
        enabled: false,
        transport: i.transport,
        command: i.command.unwrap_or_default(),
        args: i.args,
        env: i.env,
        cwd: i.cwd,
        url: i.url,
        headers: i.headers,
    })
}

impl McpToolRegistry {
    pub(crate) async fn install(&self, input: &Value, workspace: &Path) -> Result<Value> {
        let config = config(input)?;
        let id = config.id.clone();
        let root = self
            .manager
            .config_path
            .parent()
            .context("MCP configuration has no parent directory")?;
        let modes = crate::modes::load(root);
        let active = modes.active_id_for_workspace(Some(workspace));
        ensure!(
            !modes.modes.iter().any(|m| m.id != active
                && !m.mcp_servers.is_all()
                && m.mcp_servers.allows_mcp_server(&id)),
            "Another mode already selects {id}; choose a new id"
        );
        let servers = self.manager.list_servers().await;
        ensure!(
            !servers.iter().any(|s| normalize_name(&s.id) == id) && !self.sdk_has_server(&id),
            "MCP server id already exists: {id}"
        );
        let global = servers
            .into_iter()
            .filter(|s| s.enabled)
            .map(|s| s.id)
            .collect::<Vec<_>>();
        self.manager.add_server(config).await?;
        // Adopt the globally disabled definition before the mode starts it.
        self.manager.reconcile_config().await.with_context(|| {
            format!("{id} was registered but the MCP configuration could not be reloaded")
        })?;
        let mode = crate::modes::set_mode_mcp_enabled(root, workspace, &id, true, &global)
            .with_context(|| {
                format!("{id} was registered but could not be enabled; use /mcp enable {id}")
            })?;
        self.manager
            .mode_enabled
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone());
        self.manager.start_for_mode(&id).await.with_context(|| {
            format!(
                "{id} is registered and enabled in mode {}, but startup failed; see /mcp",
                mode.id
            )
        })?;
        self.manager.bump_generation();
        Ok(
            json!({"id":id,"mode":mode.id,"enabled":true,"running":true,"other_modes":format!("Enable separately with /mcp enable {id}")}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{mcp::McpServerManager, modes};
    use std::sync::Arc;

    #[tokio::test]
    async fn install_starts_in_active_workspace_mode_only_and_survives_reload() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let mut store = modes::load(root.path());
        let mut mobile = modes::ModeConfig::default_code();
        mobile.id = "mobile".into();
        mobile.name = "Mobile".into();
        store.modes.push(mobile);
        modes::save(root.path(), &store).unwrap();
        modes::set_workspace_mode(root.path(), &workspace, "mobile").unwrap();
        let manager = Arc::new(McpServerManager::new(root.path().join("mcp-servers.json")));
        manager.initialize().await.unwrap();
        let registry = McpToolRegistry::new(manager.clone());
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/live-mcp.cjs");
        let input = json!({"id":"probe","command":"node","args":[fixture],"env":{"REVISION":"local fixture"}});
        let result = registry.install(&input, &workspace).await.unwrap();
        assert_eq!(result["mode"], "mobile");
        assert_eq!(result["running"], true);
        assert!(registry.install(&input, &workspace).await.is_err());
        let pid = manager
            .call_tool("probe", "probe", json!({}))
            .await
            .unwrap();
        manager.reconcile_config().await.unwrap();
        assert_eq!(
            manager
                .call_tool("probe", "probe", json!({}))
                .await
                .unwrap(),
            pid
        );
        let global = manager.get_server("probe").await.unwrap().enabled;
        assert!(!global);
        let store = modes::load(root.path());
        for mode in &store.modes {
            assert_eq!(
                modes::effective_mcp_enabled(mode, "probe", global),
                mode.id == "mobile"
            );
        }
        assert!(manager
            .sync_for_mode(store.get("code").unwrap())
            .await
            .is_empty());
        assert!(!registry.is_server_active("probe").await);
        let code =
            modes::set_mode_mcp_enabled(root.path(), root.path(), "probe", true, &[]).unwrap();
        assert!(manager.sync_for_mode(&code).await.is_empty());
        assert!(registry.is_server_active("probe").await);
        manager.shutdown_all().await.unwrap();
    }

    #[test]
    fn rejects_invalid_transport_combinations_before_registration() {
        for input in [
            json!({"id":"ide","command":"node"}),
            json!({"id":"server","url":"https://example.org"}),
            json!({"id":"server","transport":"http","command":"node","url":"https://example.org"}),
            json!({"id":"server","transport":"ws","url":"https://example.org"}),
        ] {
            assert!(config(&input).is_err(), "{input}");
        }
        assert!(
            config(&json!({"id":"server","transport":"http","url":"https://example.org"})).is_ok()
        );
    }
}
