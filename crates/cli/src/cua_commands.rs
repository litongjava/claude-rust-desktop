//! CLI entrypoint for DeepSeek Code's cross-platform Rust Computer Use engine
//! (`dcl cua mcp` stdio MCP server and `dcl cua call <tool>`).

use crate::args::CuaCommands;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};

pub async fn run(action: &CuaCommands) -> Result<()> {
    let session = deepseek_code_core::computer_use::new_session();
    match action {
        CuaCommands::Mcp => {
            deepseek_code_core::computer_use::mcp::run_stdio_server(&session)
                .await
                .context("CUA stdio MCP server failed")?;
            Ok(())
        }
        CuaCommands::Call { tool, args } => {
            let parsed: Value = match args.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    serde_json::from_str(raw).context("invalid --args JSON")?
                }
                _ => json!({}),
            };
            let result = session
                .dispatch_tool(tool, &parsed)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let mut out = json!({
                "ok": true,
                "result": result.value,
            });
            if let Some(shot) = result.screenshot {
                out["screenshot"] = json!({
                    "mime_type": shot.mime_type,
                    "width": shot.width,
                    "height": shot.height,
                    "base64": base64::engine::general_purpose::STANDARD.encode(&shot.png_bytes),
                });
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
    }
}
