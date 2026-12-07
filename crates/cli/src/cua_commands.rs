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
        CuaCommands::Setup { no_wait } => run_setup(&session, *no_wait).await,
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

async fn run_setup(
    session: &deepseek_code_core::computer_use::CuaSession,
    no_wait: bool,
) -> Result<()> {
    let report = session
        .dispatch_tool("diagnostics", &json!({}))
        .await
        .map_err(|e| anyhow!("{e}"))?
        .value;

    let platform = report["platform"].as_str().unwrap_or("unknown");
    println!("Computer Use Setup ({platform})");
    println!("────────────────────────────────────────");

    if platform != "macos" {
        if report["ready"].as_bool() == Some(true) {
            println!("✓ Computer Use is ready on {platform}.");
        } else {
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        return Ok(());
    }

    let in_ssh = std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
    if in_ssh {
        println!("! Detected SSH session (SSH_CONNECTION/SSH_TTY is set).");
        println!("  macOS TCC grants Accessibility & Screen Recording to the local GUI terminal app,");
        println!("  not to sshd-session. Run `dcl cua setup` from Terminal / iTerm2 / Desktop on this Mac.");
        println!();
    }

    let print_status = |r: &Value| {
        let ax = r["accessibility_trusted"].as_bool().unwrap_or(false);
        let sr = r["screen_recording_granted"].as_bool().unwrap_or(false);
        let locked = r["screen_locked"].as_bool().unwrap_or(false);
        println!(
            "  1. Accessibility (UI tree & input):   {}",
            if ax { "Done ✓" } else { "Required" }
        );
        println!(
            "  2. Screen Recording (screenshots):    {}",
            if sr { "Done ✓" } else { "Required" }
        );
        println!(
            "  3. Console session unlocked:          {}",
            if !locked { "Done ✓" } else { "Locked (unlock macOS desktop)" }
        );
        (ax, sr, locked)
    };

    let (ax, sr, locked) = print_status(&report);
    if ax && sr && !locked {
        println!("\n✓ Computer Use is ready!");
        return Ok(());
    }

    if !ax {
        println!("\nOpening System Settings -> Privacy & Security -> Accessibility...");
        println!("  Enable your terminal app (e.g. Terminal / iTerm2 / Cursor / VS Code) in the list.");
        let _ = session
            .dispatch_tool("request_permission", &json!({ "kind": "accessibility" }))
            .await;
    } else if !sr {
        println!("\nRequesting Screen Recording permission...");
        println!("  Enable your terminal app, then fully quit (Cmd+Q) and reopen the terminal.");
        let _ = session
            .dispatch_tool("request_permission", &json!({ "kind": "screen_recording" }))
            .await;
    }

    if no_wait {
        return Ok(());
    }

    println!("\nWaiting for permissions to become active (Ctrl+C to exit)...");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let mut opened_sr = !ax; // only auto-open SR once AX flips to true
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let current = match session.dispatch_tool("diagnostics", &json!({})).await {
            Ok(res) => res.value,
            Err(_) => continue,
        };
        let cur_ax = current["accessibility_trusted"].as_bool().unwrap_or(false);
        let cur_sr = current["screen_recording_granted"].as_bool().unwrap_or(false);
        let cur_locked = current["screen_locked"].as_bool().unwrap_or(false);
        if cur_ax && !cur_sr && opened_sr {
            opened_sr = false;
            println!("✓ Accessibility granted! Now requesting Screen Recording permission...");
            let _ = session
                .dispatch_tool("request_permission", &json!({ "kind": "screen_recording" }))
                .await;
        }
        if cur_ax && cur_sr && !cur_locked {
            println!("\n✓ All permissions granted and desktop unlocked. Computer Use is ready!");
            return Ok(());
        }
    }

    println!("\nTimed out waiting. Re-run `dcl cua setup` after granting permissions (restart terminal after enabling Screen Recording).");
    Ok(())
}
