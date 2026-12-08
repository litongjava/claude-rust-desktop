//! Native `ds-harness-remote` Host (Noise IK tunnel) and `dsh_client`-compatible
//! RPC/Mux gateway for DeepSeek Code (`ds-go`, `dcl`, `dcd`).

pub mod account;
pub mod auth;
pub mod companion;
pub mod mux;
pub mod proot;
pub mod rpc;
pub mod speech;
pub mod state;
pub mod tunnel;
pub mod turn;

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use axum::{
    routing::{get, post},
    Router,
};
use deepseek_code_core::{
    cache::FileCache,
    native_engine::provider_manager::ProviderManager,
    runtime::{create_engine, default_permissions, RuntimePaths},
};
use tokio::sync::{broadcast, Mutex};
use uuid::Uuid;

pub use crate::tunnel::{spawn_remote_host, RemoteHostConfig};
use crate::proot::ProotExtension;
use crate::state::{AppState, SelectedModel};

#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub host: String,
    pub port: u16,
    pub data_dir: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub token: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub proot_bin: Option<PathBuf>,
    pub proot_rootfs: Option<PathBuf>,
    pub permission_mode: String,
    pub remote_server: Option<String>,
    pub remote_email: Option<String>,
    pub remote_password: Option<String>,
    pub remote_name: Option<String>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3080,
            data_dir: None,
            cwd: None,
            token: None,
            provider: None,
            model: None,
            proot_bin: None,
            proot_rootfs: None,
            permission_mode: "auto".to_string(),
            remote_server: None,
            remote_email: None,
            remote_password: None,
            remote_name: None,
        }
    }
}

/// Fast-path dispatcher for internal `brush` / `applet` / `tool` child re-entries
/// (must run before Tokio initialization or CLI argument parsing).
pub fn try_fast_brush_subcommand() -> Option<i32> {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let sub = raw_args.get(1)?.to_str()?;
    match sub {
        "tool" => {
            let tool = raw_args.get(2)?.to_str()?;
            if matches!(tool, "glob" | "grep" | "read") {
                let forwarded: Vec<String> = raw_args[3..]
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                return Some(deepseek_code_core::tools::brush_shell::run_dc_tool_from_env(
                    tool, &forwarded,
                ));
            }
            None
        }
        "brush" => {
            let rest = &raw_args[2..];
            if rest.is_empty() {
                return None;
            }
            Some(deepseek_code_core::tools::brush_shell::run_brush_subcommand(rest))
        }
        "applet" => {
            let rest = &raw_args[2..];
            if rest.is_empty() {
                return None;
            }
            Some(deepseek_code_core::tools::brush_shell::run_bundled_coreutil(rest))
        }
        _ => None,
    }
}

/// Starts the `dsh_client`-compatible HTTP/WS gateway and (if `opts.remote_server`
/// is set) registers this instance as a native `ds-harness-remote` Host.
pub async fn run(opts: ServeOptions) -> Result<()> {
    let data_dir = match opts.data_dir {
        Some(p) => p,
        None => RuntimePaths::default_data_dir()?,
    };
    let paths = RuntimePaths::new(data_dir)?;
    let stores = paths.open_database()?;

    let providers = paths.providers()?;
    let default_model =
        resolve_default_model(&providers, opts.provider.as_deref(), opts.model.as_deref());

    let pm_path = paths.layout().config_file("providers.json");
    let provider_manager = Arc::new(Mutex::new(ProviderManager::from_providers(
        providers,
        pm_path,
    )));
    let permissions = default_permissions();
    let mode = deepseek_code_core::permissions::PermissionMode::parse(&opts.permission_mode)
        .unwrap_or(deepseek_code_core::permissions::PermissionMode::Auto);
    permissions.set_mode(mode);
    if mode == deepseek_code_core::permissions::PermissionMode::Auto {
        use deepseek_code_core::db::session_store::{GlobalPreferences, GlobalSetting};
        use deepseek_code_core::permissions::auto_config::{
            AutoConfig, ClassifierSelection, KEY as AUTO_PERMISSION_KEY,
        };
        use deepseek_code_core::permissions::rules::{
            PermissionAction, PermissionLevel, PermissionRule, PermissionScope,
        };
        for tool in ["ToolScript", "Lsp", "ImageGeneration", "Monitor", "Sleep"] {
            permissions.add_rule(
                PermissionRule::new(
                    &format!("ds-go-auto-{tool}"),
                    PermissionAction::Allow,
                    PermissionScope::ToolSpecific,
                    PermissionLevel::Execute,
                )
                .with_tool_name(tool),
            );
        }
        let setting = GlobalSetting::MachinePreference(AUTO_PERMISSION_KEY);
        let existing = stores.global_preference::<AutoConfig>(setting).ok().flatten();
        let needs_seed = match existing {
            None => true,
            Some(cfg) => !cfg.enabled || cfg.classifier.is_none(),
        };
        if needs_seed {
            let seeded = AutoConfig {
                enabled: true,
                classifier: Some(ClassifierSelection::Current),
                ..Default::default()
            };
            if let Err(err) = stores.save_global_preference(setting, &seeded) {
                tracing::warn!("failed to seed default permissions.auto config: {err}");
            } else {
                tracing::info!("seeded permissions.auto with ClassifierSelection::Current");
            }
        }
    }
    let cache = Arc::new(FileCache::new());
    let engine = Arc::new(create_engine(
        &paths,
        stores.clone(),
        provider_manager.clone(),
        permissions,
        cache,
    ));

    let launch_token = opts.token.unwrap_or_else(|| Uuid::new_v4().to_string());
    let home_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let default_cwd = opts
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| home_dir.clone()));

    let bind_addr: SocketAddr = format!("{}:{}", opts.host, opts.port).parse()?;
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let authority = format!("{}:{}", local_addr.ip(), local_addr.port());

    let proot = Arc::new(ProotExtension::new(opts.proot_bin, opts.proot_rootfs));
    let state_dir_for_remote = paths.layout().root().join("state");
    let account = account::AccountService::new(state_dir_for_remote.clone());
    let companion = Arc::new(companion::CompanionStore::new());

    let (host_tx, _) = broadcast::channel(256);
    let state = AppState {
        launch_token: launch_token.clone(),
        default_authority: authority.clone(),
        home_dir,
        default_cwd,
        paths,
        stores,
        provider_manager,
        engine,
        default_model: Arc::new(Mutex::new(default_model)),
        sessions: Arc::new(Mutex::new(HashMap::new())),
        archived_sessions: Arc::new(Mutex::new(HashSet::new())),
        pinned_sessions: Arc::new(Mutex::new(Vec::new())),
        proot,
        account,
        companion,
        host_tx,
    };
    account::sync_account_provider(&state).await;

    let app = Router::new()
        .route("/", get(auth::root_handler))
        .route("/oauth/callback", get(account::handle_oauth_callback))
        .route(
            "/_deepseek-account/v1/chat/completions",
            post(account::proxy_chat_completions),
        )
        .route("/dsh-go/v1/speech", get(speech::handle_speech_status))
        .route("/dsh-go/v1/speech/tts", post(speech::handle_speech_tts))
        .route("/dsh-go/v1/speech/asr", post(speech::handle_speech_asr))
        .route(
            "/dsh-go/v1/companion/prompt-context",
            get(companion::handle_prompt_context_get).post(companion::handle_prompt_context_post),
        )
        .route("/api/remote.mux", get(mux::mux_handler))
        .route("/api/{*endpoint}", post(rpc::rpc_handler))
        .with_state(state);

    // Print the exact launch URL format `DshLaunchUrl.tryParse` expects.
    println!("dsh web: http://{authority}/?token={launch_token}");

    if let Some(remote_server) = opts.remote_server.filter(|s| !s.trim().is_empty()) {
        let device_name = opts.remote_name.unwrap_or_else(|| {
            std::env::var("HOSTNAME")
                .or_else(|_| std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()))
                .unwrap_or_else(|_| "deepseek-code-host".to_string())
        });
        let _remote_handle = spawn_remote_host(RemoteHostConfig {
            server_url: remote_server,
            email: opts.remote_email,
            password: opts.remote_password,
            device_name,
            state_dir: state_dir_for_remote,
            local_authority: authority.clone(),
            launch_token: launch_token.clone(),
        });
    }

    axum::serve(listener, app).await?;
    Ok(())
}

fn resolve_default_model(
    providers: &[deepseek_code_core::native_engine::provider_manager::Provider],
    requested_provider: Option<&str>,
    requested_model: Option<&str>,
) -> Option<SelectedModel> {
    let pick_provider = |id: &str| providers.iter().find(|p| p.id == id && p.enabled);
    let provider = if let Some(pid) = requested_provider {
        pick_provider(pid).or_else(|| providers.iter().find(|p| p.enabled))
    } else {
        pick_provider("opencode-go")
            .or_else(|| providers.iter().find(|p| p.enabled && !p.models.is_empty()))
            .or_else(|| providers.first())
    }?;
    let model = if let Some(mid) = requested_model {
        mid.to_string()
    } else {
        provider
            .models
            .first()
            .map(|m| m.id.clone())
            .unwrap_or_else(|| "deepseek-chat".to_string())
    };
    Some(SelectedModel {
        provider: provider.id.clone(),
        model,
        reasoning_effort: None,
    })
}
