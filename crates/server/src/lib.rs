//! Headless DeepSeek Code server (`dc-server`) and shared Bridge backend.
//!
//! Zero dependency on Tauri / GTK / WebKit, so it compiles and runs cleanly on
//! headless Linux servers and Docker containers while also being embedded by
//! `deepseek-code-desktop` (`dcd`).

pub use deepseek_code_core::*;

pub mod api;
pub mod bridge;
pub mod launch_permissions;
pub mod peripheral;
pub mod updater;

use serde::{Deserialize, Serialize};

/// Data directory shared with the CLI (`~/.deepseek-code`, or the legacy
/// directory while it still holds the only database). Resolved once so the
/// whole process keeps using one directory.
pub fn app_data_dir() -> Result<std::path::PathBuf, String> {
    // A multi-user server runs each request inside its account's directory.
    if let Some(scoped) = deepseek_code_core::runtime::scoped_data_dir() {
        return Ok(scoped);
    }
    static DIR: std::sync::OnceLock<Result<std::path::PathBuf, String>> =
        std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        deepseek_code_core::runtime::RuntimePaths::default_data_dir().map_err(|e| e.to_string())
    })
    .clone()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStatus {
    pub platform: String,
    pub version: String,
}

/// Stack size for async worker threads. Tool calls nest deep futures; the 2 MiB
/// default overflows (debug builds first), aborting the whole process mid-chat.
/// Set in code because `RUST_MIN_STACK` from `.cargo/config.toml` only reaches
/// processes started through Cargo.
pub const WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;

/// The multi-threaded runtime used by Desktop, the mobile app and dc-server.
pub fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_STACK_SIZE)
        .build()
}

/// Starts the host resource monitor on the current Tokio runtime.
///
/// If called outside an active Tokio runtime (for example from synchronous
/// Desktop setup before entering async), falls back to a disabled monitor
/// unless the caller enters a runtime first.
pub fn start_resource_monitor(
    data_dir: &std::path::Path,
    workspace: std::path::PathBuf,
) -> deepseek_code_core::services::resource_monitor::ResourceMonitor {
    use deepseek_code_core::services::resource_monitor::{ResourceMonitor, ResourceMonitorConfig};
    let config = ResourceMonitorConfig::load(data_dir);
    let data_dir = data_dir.to_path_buf();
    ResourceMonitor::start(config, workspace, data_dir)
}

#[cfg(test)]
mod runtime_tests {
    /// Uses about `depth` KiB of stack.
    #[inline(never)]
    fn deep(depth: usize) -> u8 {
        let frame = std::hint::black_box([1u8; 1024]);
        if depth == 0 {
            frame[0]
        } else {
            deep(depth - 1).wrapping_add(frame[depth % 1024])
        }
    }

    #[test]
    fn worker_threads_have_room_for_deep_tool_futures() {
        let runtime = super::build_runtime().unwrap();
        // Several MiB in debug builds: more than the 2 MiB tokio default that crashed dc-server.
        let value = runtime.block_on(async { tokio::spawn(async { deep(4 * 1024) }).await.unwrap() });
        assert!(value > 0);
        let blocking = runtime
            .block_on(async { tokio::task::spawn_blocking(|| deep(4 * 1024)).await.unwrap() });
        assert!(blocking > 0);
    }
}
