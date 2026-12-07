//! CLI entrypoint for DeepSeek Code's cross-platform Rust Computer Use engine
//! (`dcl cua mcp` stdio MCP server and `dcl cua call <tool>`).

use crate::args::{CuaCommands, CuaHelperCommands};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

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
        CuaCommands::Helper { action } => run_helper(action).await,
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

    let via_helper = report["via_helper"].as_bool() == Some(true);
    if via_helper {
        println!(
            "  Helper: DeepSeek Computer Use.app (connected, pid={})",
            report["helper_pid"].as_u64().unwrap_or(0)
        );
    }

    let in_ssh = std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
    if in_ssh && !via_helper {
        println!("! Detected SSH session without the Aqua Helper App running.");
        println!("  Run `dcl cua helper install` once so `DeepSeek Computer Use.app` holds macOS TCC");
        println!("  permissions in the Aqua GUI session and serves all terminals & SSH over Unix socket.");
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
        if via_helper {
            println!("  Enable `DeepSeek Computer Use` in the list (~/Applications/DeepSeek Computer Use.app).");
        } else {
            println!("  Enable your terminal app (e.g. Terminal / iTerm2 / Cursor / VS Code) in the list.");
        }
        let _ = session
            .dispatch_tool("request_permission", &json!({ "kind": "accessibility" }))
            .await;
    } else if !sr {
        println!("\nRequesting Screen Recording permission...");
        if via_helper {
            println!("  Allow `DeepSeek Computer Use` in the macOS prompt / System Settings.");
        } else {
            println!("  Enable your terminal app, then fully quit (Cmd+Q) and reopen the terminal.");
        }
        let _ = session
            .dispatch_tool("request_permission", &json!({ "kind": "screen_recording" }))
            .await;
    }

    if no_wait || (in_ssh && !via_helper) || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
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

#[cfg(unix)]
async fn run_helper(action: &CuaHelperCommands) -> Result<()> {
    use deepseek_code_core::computer_use::ipc;

    match action {
        CuaHelperCommands::Serve { socket } => {
            let sock_path = socket
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(ipc::default_socket_path);
            let session = Arc::new(deepseek_code_core::computer_use::new_local_session());
            ipc::serve_unix_socket(&sock_path, session)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            Ok(())
        }
        CuaHelperCommands::Status => {
            let sock_path = ipc::default_socket_path();
            if let Some(ping) = ipc::ping_helper(&sock_path).await {
                let session = deepseek_code_core::computer_use::new_session();
                let diag = session
                    .dispatch_tool("diagnostics", &json!({}))
                    .await
                    .ok()
                    .map(|r| r.value);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "running": true,
                        "socket": sock_path.display().to_string(),
                        "ping": ping,
                        "diagnostics": diag,
                    }))?
                );
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "running": false,
                        "socket": sock_path.display().to_string(),
                        "hint": "Run `dcl cua helper install` on macOS to install and start DeepSeek Computer Use.app",
                    }))?
                );
            }
            Ok(())
        }
        CuaHelperCommands::Install => install_macos_helper().await,
        CuaHelperCommands::Stop => stop_macos_helper().await,
    }
}

#[cfg(not(unix))]
async fn run_helper(_action: &CuaHelperCommands) -> Result<()> {
    Err(anyhow!(
        "dcl cua helper Unix socket daemon is only supported on Unix/macOS"
    ))
}

#[cfg(target_os = "macos")]
fn macos_helper_paths() -> Result<(PathBuf, PathBuf, PathBuf)> {
    let home = std::env::var("HOME").context("HOME environment variable is not set")?;
    let home = PathBuf::from(home);
    let app_dir = home.join("Applications").join("DeepSeek Computer Use.app");
    let plist_path = home
        .join("Library")
        .join("LaunchAgents")
        .join("ai.deepseek.code.computer-use.plist");
    let socket_path = deepseek_code_core::computer_use::ipc::default_socket_path();
    Ok((app_dir, plist_path, socket_path))
}

#[cfg(target_os = "macos")]
fn current_uid() -> Result<String> {
    let out = std::process::Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .context("failed to run /usr/bin/id -u")?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(target_os = "macos")]
async fn install_macos_helper() -> Result<()> {
    const BUNDLE_ID: &str = "ai.deepseek.code.computer-use";
    const EXEC_NAME: &str = "dcl-cua-helper";

    let (app_dir, plist_path, socket_path) = macos_helper_paths()?;
    let contents = app_dir.join("Contents");
    let macos_dir = contents.join("MacOS");
    let helper_bin = macos_dir.join(EXEC_NAME);
    let info_plist = contents.join("Info.plist");

    // Stop existing LaunchAgent before replacing the binary.
    let uid = current_uid()?;
    let domain_target = format!("gui/{uid}/{BUNDLE_ID}");
    let _ = std::process::Command::new("/bin/launchctl")
        .args(["bootout", &domain_target])
        .status();

    std::fs::create_dir_all(&macos_dir)
        .with_context(|| format!("failed to create {}", macos_dir.display()))?;
    if let Some(parent) = plist_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let current_exe = std::env::current_exe().context("cannot determine current dcl binary path")?;
    let tmp_bin = macos_dir.join(format!("{EXEC_NAME}.tmp"));
    std::fs::copy(&current_exe, &tmp_bin).with_context(|| {
        format!(
            "failed to copy {} to {}",
            current_exe.display(),
            tmp_bin.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_bin, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp_bin, &helper_bin)?;

    let plist_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>{EXEC_NAME}</string>
  <key>CFBundleIdentifier</key>
  <string>{BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>DeepSeek Computer Use</string>
  <key>CFBundleDisplayName</key>
  <string>DeepSeek Computer Use</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>3.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSAccessibilityUsageDescription</key>
  <string>DeepSeek Computer Use requires Accessibility permission to observe and operate desktop applications.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>DeepSeek Computer Use requires Screen Recording permission to capture application windows.</string>
</dict>
</plist>
"#
    );
    std::fs::write(&info_plist, plist_xml)?;

    let sign_status = std::process::Command::new("/usr/bin/codesign")
        .args(["--force", "--deep", "--sign", "-", "--identifier", BUNDLE_ID])
        .arg(&app_dir)
        .status()
        .context("failed to run /usr/bin/codesign")?;
    if !sign_status.success() {
        return Err(anyhow!(
            "codesign failed for {} (status {sign_status})",
            app_dir.display()
        ));
    }

    let log_dir = socket_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    std::fs::create_dir_all(&log_dir)?;
    let log_file = log_dir.join("cua-helper.log");

    let launch_agent_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{BUNDLE_ID}</string>
  <key>LimitLoadToSessionType</key>
  <string>Aqua</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>cua</string>
    <string>helper</string>
    <string>serve</string>
    <string>--socket</string>
    <string>{}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{}</string>
  <key>StandardErrorPath</key>
  <string>{}</string>
</dict>
</plist>
"#,
        helper_bin.display(),
        socket_path.display(),
        log_file.display(),
        log_file.display()
    );
    std::fs::write(&plist_path, launch_agent_xml)?;

    let gui_domain = format!("gui/{uid}");
    let boot = std::process::Command::new("/bin/launchctl")
        .args(["bootstrap", &gui_domain])
        .arg(&plist_path)
        .output()
        .context("failed to run launchctl bootstrap")?;
    if !boot.status.success() {
        let stderr = String::from_utf8_lossy(&boot.stderr);
        return Err(anyhow!(
            "launchctl bootstrap failed ({}): {}",
            boot.status,
            stderr.trim()
        ));
    }

    // Wait up to 5 seconds for the Aqua helper socket to become reachable.
    let mut ping = None;
    for _ in 0..50 {
        if let Some(p) = deepseek_code_core::computer_use::ipc::ping_helper(&socket_path).await {
            ping = Some(p);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    println!("✓ Installed & signed {}", app_dir.display());
    println!("✓ Loaded Aqua LaunchAgent {}", plist_path.display());
    if let Some(p) = ping {
        println!(
            "✓ Helper running (pid={}) on {}",
            p["pid"].as_u64().unwrap_or(0),
            socket_path.display()
        );
    } else {
        println!(
            "! LaunchAgent loaded, but socket {} did not answer within 5s. Check {}",
            socket_path.display(),
            log_file.display()
        );
    }
    println!("\nNext step: run `dcl cua setup` to grant Accessibility & Screen Recording to `DeepSeek Computer Use`.");
    Ok(())
}

#[cfg(target_os = "macos")]
async fn stop_macos_helper() -> Result<()> {
    const BUNDLE_ID: &str = "ai.deepseek.code.computer-use";
    let (_, _, socket_path) = macos_helper_paths()?;
    let uid = current_uid()?;
    let domain_target = format!("gui/{uid}/{BUNDLE_ID}");
    let _ = std::process::Command::new("/bin/launchctl")
        .args(["bootout", &domain_target])
        .status();
    if socket_path.exists() {
        let _ = std::fs::remove_file(&socket_path);
    }
    println!("Stopped {BUNDLE_ID} helper.");
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn install_macos_helper() -> Result<()> {
    Err(anyhow!("`dcl cua helper install` is macOS-only; use `dcl cua helper serve` on Linux"))
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn stop_macos_helper() -> Result<()> {
    Err(anyhow!("`dcl cua helper stop` is macOS-only"))
}
