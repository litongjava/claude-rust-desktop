//! Desktop adapters. Shared types and server modules are re-exported from
//! `deepseek-code-core` and `deepseek-code-server` for existing integrations.
pub use deepseek_code_core::*;
pub use deepseek_code_server::{
    api, app_data_dir, bridge, build_runtime, launch_permissions, updater, SystemStatus,
    WORKER_STACK_SIZE,
};
pub mod commands;
pub mod remotion;
pub mod secure_storage;

/// Makes Tauri run its async work on `build_runtime()`. Call before the Tauri
/// builder starts; the runtime lives for the rest of the process.
pub fn use_large_stack_runtime() {
    match build_runtime() {
        Ok(runtime) => {
            let runtime: &'static tokio::runtime::Runtime = Box::leak(Box::new(runtime));
            tauri::async_runtime::set(runtime.handle().clone());
        }
        Err(error) => tracing::error!(module = "Runtime", "Using the default runtime: {error}"),
    }
}

/// Starts the host resource monitor on the Desktop runtime.
///
/// Tauri's setup callback runs outside the async runtime, so that path enters
/// the shared runtime explicitly; a caller already inside one starts directly.
/// The monitor stays disabled when its configuration disables it.
pub fn start_resource_monitor(
    data_dir: &std::path::Path,
    workspace: std::path::PathBuf,
) -> deepseek_code_core::services::resource_monitor::ResourceMonitor {
    use deepseek_code_core::services::resource_monitor::{ResourceMonitor, ResourceMonitorConfig};
    let config = ResourceMonitorConfig::load(data_dir);
    let data_dir = data_dir.to_path_buf();
    if tokio::runtime::Handle::try_current().is_ok() {
        ResourceMonitor::start(config, workspace, data_dir)
    } else {
        tauri::async_runtime::block_on(async move {
            ResourceMonitor::start(config, workspace, data_dir)
        })
    }
}

/// Android and iOS entry point.
///
/// The app runs the engine in-process: the Bridge listens on loopback with a
/// per-process key, exactly like Desktop, and stores data in the app's private
/// directory. The login screen can instead connect the app to a dcd-server.
#[cfg(mobile)]
#[tauri::mobile_entry_point]
pub fn mobile_main() {
    use tauri::Manager;
    // stderr reaches logcat (tag RustStdoutStderr) on Android.
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("warn,LinuxEnv=info,Bridge=info"))
        .try_init();
    use_large_stack_runtime();
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_haptics::init())
        .plugin(tauri_plugin_barcode_scanner::init())
        .invoke_handler(tauri::generate_handler![commands::get_bridge_endpoint])
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            start_mobile_bridge(data_dir);
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(error) = result {
        tracing::error!(module = "FATAL", error = %error);
    }
}

/// Starts the in-process Bridge used by the mobile app's local mode.
#[cfg(mobile)]
fn start_mobile_bridge(data_dir: std::path::PathBuf) {
    // The engine, tools and runtime paths resolve the data directory and home
    // from the environment; Android apps have neither by default.
    std::env::set_var("DEEPSEEK_CODE_DATA_DIR", &data_dir);
    if std::env::var_os("HOME").is_none() {
        std::env::set_var("HOME", &data_dir);
    }
    prepare_linux_environment(&data_dir);
    tauri::async_runtime::spawn(async move {
        let bridge = match bridge::BridgeServer::open_mobile(data_dir) {
            Ok(bridge) => bridge,
            Err(error) => return tracing::error!(module = "Bridge", "Cannot open database: {error}"),
        };
        if let Err(error) = bridge.start(30085).await {
            tracing::error!(module = "Bridge", "Server failed to start: {error}");
        }
    });
}

/// Directory the APK's native libraries were extracted to: the only app
/// location Android allows to execute, where PRoot ships as `libproot.so`.
#[cfg(mobile)]
fn native_library_dir() -> Option<std::path::PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    maps.lines()
        .filter_map(|line| line.split_whitespace().nth(5))
        .find(|path| path.ends_with("/libdeepseek_desktop_tauri_lib.so"))
        .and_then(|path| std::path::Path::new(path).parent().map(std::path::Path::to_path_buf))
}

/// Points the engine at the bundled PRoot and installs the Ubuntu root
/// filesystem on first launch, so model commands get a full Linux userland.
/// Until it is ready, commands run in the system shell.
#[cfg(mobile)]
fn prepare_linux_environment(data_dir: &std::path::Path) {
    use deepseek_code_core::tools::linux_env;
    let Some(libs) = native_library_dir() else {
        return tracing::warn!(module = "LinuxEnv", "Native library directory not found");
    };
    let proot = libs.join("libproot.so");
    if !proot.is_file() {
        return tracing::warn!(module = "LinuxEnv", "PRoot is not bundled in this build");
    }
    let rootfs = deepseek_code_core::data_layout::DataLayout::from_root(data_dir).linux_rootfs();
    std::env::set_var(linux_env::PROOT_ENV, &proot);
    std::env::set_var(linux_env::LOADER_ENV, libs.join("libproot-loader.so"));
    std::env::set_var(linux_env::ROOTFS_ENV, &rootfs);
    let Some((url, sha256)) = linux_env::default_rootfs() else { return };
    tauri::async_runtime::spawn(async move {
        tracing::info!(module = "LinuxEnv", "Installing Ubuntu environment");
        match linux_env::install(&rootfs, url, sha256).await {
            Ok(()) => tracing::info!(module = "LinuxEnv", "Ubuntu environment ready"),
            Err(error) => tracing::error!(module = "LinuxEnv", "Install failed: {error:#}"),
        }
    });
}
