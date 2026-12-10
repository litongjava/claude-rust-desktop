//! Standalone Bridge server: the Desktop backend and its web UI without a window.
//!
//! Browsers, the mobile apps and other clients connect over HTTP(S). It listens on
//! loopback by default; listening on a network address requires HTTPS (or an
//! explicit `--allow-http`), and every
//! API request needs the access token stored in `<data dir>/server-token`.

use deepseek_code_server::bridge::server_mode::{self, ServeOptions, TlsFiles};
use deepseek_code_server::bridge::BridgeServer;
use deepseek_code_server::launch_permissions::LaunchPermissions;
use std::path::PathBuf;

const USAGE: &str = "Usage: dc-server [options]

Serves the DeepSeek Code web UI and API.

  --host <addr>              Listen address (default 127.0.0.1)
  --port <port>              Listen port (default 30085)
  --web-dir <dir>            Built web UI to serve (default: web/ or dist/ next to
                             the executable, then ./dist)
  --no-web                   Serve the API only
  --token-file <file>        Access token file (default <data dir>/server-token)
  --print-token              Print the access token and exit
  --tls-cert <file>          PEM certificate chain for HTTPS
  --tls-key <file>           PEM private key for HTTPS
  --behind-https-proxy       A reverse proxy terminates HTTPS in front of this server
  --allow-http               Allow plain HTTP on a network address (the token is
                             sent unencrypted; clipboard and microphone need HTTPS)
  --allow-origin <origin>    Also accept API calls from this origin (repeatable)
  --enable-metrics           Serve GET /metrics (also DEEPSEEK_CODE_ENABLE_METRICS=1)
  --enable-mcp-server        Serve the remote MCP endpoint /api/mcp/<mode>/gemini with OAuth
                             (put HTTPS in front, for example a Cloudflare tunnel)
  --mcp-public-url <url>     Public base URL for OAuth metadata (default: from the
                             X-Forwarded-Proto and Host headers)
  --print-mcp-client         Print the MCP OAuth Client ID and secret and exit
  --remote-server <url>      Connect to a deepseek-remote-server URL (env: DS_REMOTE_SERVER)
  --remote-email <email>     Account email for deepseek-remote-server (env: DS_REMOTE_EMAIL)
  --remote-password <pass>   Account password for deepseek-remote-server (env: DS_REMOTE_PASSWORD)
  --remote-name <name>       Host display name on deepseek-remote-server (env: DS_REMOTE_NAME)
  --dangerously-skip-permissions
                             Start in bypass mode
  --no-accounts              Turn off user accounts: everyone signs in with the access
                             key and shares one data directory
  --hide-key-login           Do not offer signing in with the access key on the login
                             page (API clients may still send it)

Data is stored in DEEPSEEK_CODE_DATA_DIR or ~/.deepseek-code, shared with Desktop.
Run only one of Desktop and dc-server on the same data directory at a time.";

struct Args {
    options: ServeOptions,
    web_dir: Option<PathBuf>,
    no_web: bool,
    token_file: Option<PathBuf>,
    print_token: bool,
    print_mcp_client: bool,
    permissions: Vec<String>,
    remote_server: Option<String>,
    remote_email: Option<String>,
    remote_password: Option<String>,
    remote_name: Option<String>,
    accounts: bool,
    key_login: bool,
}

fn parse_args(args: Vec<String>) -> anyhow::Result<Args> {
    let mut parsed = Args {
        options: ServeOptions::local(30085),
        web_dir: None,
        no_web: false,
        token_file: None,
        print_token: false,
        print_mcp_client: false,
        permissions: Vec::new(),
        remote_server: std::env::var("DS_REMOTE_SERVER").ok(),
        remote_email: std::env::var("DS_REMOTE_EMAIL").ok(),
        remote_password: std::env::var("DS_REMOTE_PASSWORD").ok(),
        remote_name: std::env::var("DS_REMOTE_NAME").ok(),
        accounts: true,
        key_login: true,
    };
    parsed.options.try_next_ports = false;
    // App origins cannot be produced by web pages, so mobile clients work by default.
    parsed.options.allowed_origins = vec![
        "tauri://localhost".into(),
        "http://tauri.localhost".into(),
        "https://tauri.localhost".into(),
    ];
    let (mut cert, mut key) = (None, None);
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| {
            iter.next()
                .ok_or_else(|| anyhow::anyhow!("{name} needs a value"))
        };
        match arg.as_str() {
            "--host" => parsed.options.host = value("--host")?.parse()?,
            "--port" => parsed.options.port = value("--port")?.parse()?,
            "--web-dir" => parsed.web_dir = Some(value("--web-dir")?.into()),
            "--no-web" => parsed.no_web = true,
            "--token-file" => parsed.token_file = Some(value("--token-file")?.into()),
            "--print-token" => parsed.print_token = true,
            "--tls-cert" => cert = Some(PathBuf::from(value("--tls-cert")?)),
            "--tls-key" => key = Some(PathBuf::from(value("--tls-key")?)),
            "--behind-https-proxy" => parsed.options.behind_https_proxy = true,
            "--allow-http" => parsed.options.allow_http = true,
            "--allow-origin" => parsed
                .options
                .allowed_origins
                .push(value("--allow-origin")?),
            "--enable-metrics" => parsed.options.enable_metrics = true,
            "--enable-mcp-server" => parsed.options.enable_mcp_server = true,
            "--mcp-public-url" => parsed.options.mcp_public_url = Some(value("--mcp-public-url")?),
            "--print-mcp-client" => parsed.print_mcp_client = true,
            "--remote-server" => parsed.remote_server = Some(value("--remote-server")?),
            "--remote-email" => parsed.remote_email = Some(value("--remote-email")?),
            "--remote-password" => parsed.remote_password = Some(value("--remote-password")?),
            "--remote-name" => parsed.remote_name = Some(value("--remote-name")?),
            "--dangerously-skip-permissions" | "--allow-dangerously-skip-permissions" => {
                parsed.permissions.push(arg)
            }
            "--no-accounts" => parsed.accounts = false,
            "--hide-key-login" => parsed.key_login = false,
            other => anyhow::bail!("Unknown option: {other}"),
        }
    }
    parsed.options.tls = match (cert, key) {
        (Some(cert), Some(key)) => Some(TlsFiles { cert, key }),
        (None, None) => None,
        _ => anyhow::bail!("--tls-cert and --tls-key must be given together"),
    };
    Ok(parsed)
}

fn default_web_dir() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    [
        exe_dir.join("web"),
        exe_dir.join("dist"),
        PathBuf::from("dist"),
    ]
    .into_iter()
    .find(|dir| dir.join("index.html").is_file())
}

fn main() {
    // The ssh client starts this executable to read a saved password.
    if let Some(code) = deepseek_code_core::tools::run_ssh_askpass_role() {
        std::process::exit(code);
    }
    // Detached and sandboxed Bash calls re-enter this executable as `brush`
    // (and its `tool`/`applet` helpers); those roles must run before startup.
    if let Some(code) = deepseek_code_core::tools::brush_shell::run_internal_role_from_args() {
        std::process::exit(code);
    }
    deepseek_code_core::tools::brush_shell::enable_bundled_coreutils();
    // Sandboxed commands re-enter this executable to carry the network proxy.
    if let Some(code) = deepseek_code_core::tools::sandbox::run_bridge_from_args() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!("{USAGE}");
        return;
    }
    let args = parse_args(args).unwrap_or_else(|error| {
        eprintln!("{error}. Use dc-server --help for supported options.");
        std::process::exit(2)
    });
    if let Err(error) = run(args) {
        eprintln!("dc-server: {error}");
        std::process::exit(1);
    }
}

fn run(mut args: Args) -> anyhow::Result<()> {
    let data_dir = deepseek_code_core::runtime::RuntimePaths::default_data_dir()?;
    let paths = deepseek_code_core::runtime::RuntimePaths::new(std::path::absolute(&data_dir)?)?;
    paths.layout().migrate_if_needed()?;
    let token_file = args
        .token_file
        .clone()
        .unwrap_or_else(|| paths.layout().server_token());
    let (token, created) = server_mode::load_or_create_token(&token_file)?;
    if args.print_token {
        println!("{token}");
        return Ok(());
    }
    if args.print_mcp_client {
        let client =
            deepseek_code_core::mcp::server::oauth::load_or_create_client(&paths.data_dir)?;
        println!("Client ID:     {}", client.client_id);
        println!("Client secret: {}", client.client_secret);
        println!("MCP URL:       https://<your public host>/api/mcp/<mode>/gemini  (mode: code, pi, bash or your own)");
        return Ok(());
    }
    args.options.access_token = Some(token.clone());
    if !args.no_web {
        args.options.static_dir = args.web_dir.clone().or_else(default_web_dir);
        if args.options.static_dir.is_none() {
            eprintln!("No web UI found (build it with `npm run build`, or pass --web-dir); serving the API only.");
        }
    }
    args.options.validate()?;
    let permissions = LaunchPermissions::parse(args.permissions.clone())?;

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,Bridge=info")),
        )
        .init();

    // With accounts every account, the owner included, opens its own data
    // and scheduler when its tenant starts.
    let db = if args.accounts {
        None
    } else {
        Some(paths.open_database()?)
    };

    let runtime = deepseek_code_server::build_runtime()?;
    runtime.block_on(async move {
        if let Some(db) = db.clone() {
            let scheduler_dir = data_dir.clone();
            tokio::spawn(async move {
                deepseek_code_server::scheduler::ScheduledTaskScheduler::new(db)
                    .with_data_dir(scheduler_dir)
                    .start()
                    .await;
            });
        }
        let scheme = if args.options.is_https() {
            "https"
        } else {
            "http"
        };
        let host = match args.options.host {
            std::net::IpAddr::V4(ip) if ip.is_unspecified() => "<this host>".to_string(),
            std::net::IpAddr::V6(ip) if ip.is_unspecified() => "<this host>".to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
            ip => ip.to_string(),
        };
        println!(
            "DeepSeek Code server: {scheme}://{host}:{}",
            args.options.port
        );
        if args.options.is_plain_http_on_network() {
            eprintln!(
                "Warning: serving plain HTTP on a network address. The access token and session \
                 cookie are sent unencrypted; use HTTPS outside trusted networks."
            );
        }
        if created {
            println!("Access token (saved in {}): {token}", token_file.display());
        } else {
            println!(
                "Access token: {} (dc-server --print-token)",
                token_file.display()
            );
        }
        let remote_state_dir = paths.layout().root().join("state");
        if let Some(remote_server) = args.remote_server.clone().filter(|s| !s.trim().is_empty()) {
            let device_name = args.remote_name.clone().unwrap_or_else(|| {
                std::env::var("HOSTNAME")
                    .or_else(|_| {
                        std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string())
                    })
                    .unwrap_or_else(|_| "dc-server".to_string())
            });
            let local_host = if args.options.host.is_unspecified() {
                "127.0.0.1".to_string()
            } else {
                args.options.host.to_string()
            };
            let local_authority = format!("{local_host}:{}", args.options.port);
            println!(
                "Remote Host: connecting to {remote_server} as `{device_name}` (local {local_authority})"
            );
            let _remote_handle = deepseek_code_remote_host::spawn_remote_host(
                deepseek_code_remote_host::RemoteHostConfig {
                    server_url: remote_server,
                    email: args.remote_email.clone(),
                    password: args.remote_password.clone(),
                    device_name,
                    state_dir: remote_state_dir,
                    local_authority,
                    launch_token: token.clone(),
                },
            );
        }
        let Some(db) = db else {
            return serve_accounts(args, data_dir, token, permissions).await;
        };
        let bridge = BridgeServer::new(data_dir, db).with_launch_permissions(permissions);
        bridge.serve(args.options).await
    })
}

/// Serves user accounts: each account signs in with a username and password
/// and gets its own data directory; the access key opens the owner's data.
async fn serve_accounts(
    args: Args,
    data_dir: PathBuf,
    token: String,
    permissions: LaunchPermissions,
) -> anyhow::Result<()> {
    use deepseek_code_server::bridge::accounts::{AccountsHost, AccountsOptions};
    let options = args.options;
    let host = AccountsHost::open(AccountsOptions {
        root: data_dir,
        https: options.is_https(),
        key_login: args.key_login,
        static_dir: options.static_dir.clone(),
        policy: server_mode::AccessPolicy {
            keys: vec![token],
            server_mode: true,
            allowed_origins: options.allowed_origins.clone(),
            mcp_server: false,
        },
        permissions,
        mcp_server: options.enable_mcp_server,
        mcp_public_url: options.mcp_public_url.clone(),
    })?;
    if options.enable_mcp_server {
        tracing::info!(module = "Bridge", "Remote MCP endpoint enabled at /api/mcp/{{mode}}/gemini; accounts approve their own clients");
    }
    // Start the owner's data now so its scheduled tasks run before anyone signs in.
    host.start_owner().await?;
    let origins: Vec<axum::http::HeaderValue> = options
        .allowed_origins
        .iter()
        .filter_map(|origin| origin.parse().ok())
        .collect();
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(tower_http::cors::AllowOrigin::list(origins))
        .allow_credentials(true)
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::PATCH,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            axum::http::header::ACCEPT,
            axum::http::HeaderName::from_static("x-conversation-id"),
            axum::http::HeaderName::from_static("x-api-key"),
        ]);
    let app = host.router().layer(cors);
    deepseek_code_server::bridge::serve_app(app, &options, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> anyhow::Result<Args> {
        parse_args(args.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn defaults_listen_on_loopback_without_port_fallback() {
        let args = parse(&[]).unwrap();
        assert!(args.options.host.is_loopback());
        assert_eq!(args.options.port, 30085);
        assert!(!args.options.try_next_ports);
        assert!(args
            .options
            .allowed_origins
            .contains(&"tauri://localhost".to_string()));
    }

    #[test]
    fn parses_network_and_tls_options() {
        let args = parse(&[
            "--host",
            "0.0.0.0",
            "--port",
            "8443",
            "--tls-cert",
            "c.pem",
            "--tls-key",
            "k.pem",
            "--allow-origin",
            "https://app.example",
        ])
        .unwrap();
        assert_eq!(args.options.port, 8443);
        assert!(args.options.is_https());
        assert!(args
            .options
            .allowed_origins
            .contains(&"https://app.example".to_string()));
    }

    #[test]
    fn allow_http_permits_plain_http_on_a_network_address() {
        let mut args = parse(&["--host", "0.0.0.0", "--allow-http"]).unwrap();
        args.options.access_token = Some("access-token-0123456789".into());
        assert!(!args.options.is_https());
        assert!(args.options.validate().is_ok());
        let mut args = parse(&["--host", "0.0.0.0"]).unwrap();
        args.options.access_token = Some("access-token-0123456789".into());
        assert!(args.options.validate().is_err());
    }

    #[test]
    fn metrics_require_an_explicit_opt_in() {
        assert!(!parse(&[]).unwrap().options.enable_metrics);
        assert!(parse(&["--enable-metrics"]).unwrap().options.enable_metrics);
    }

    #[test]
    fn mcp_server_options_are_opt_in() {
        let args = parse(&[]).unwrap();
        assert!(!args.options.enable_mcp_server && !args.print_mcp_client);
        let args = parse(&[
            "--enable-mcp-server",
            "--mcp-public-url",
            "https://mcp.example",
            "--print-mcp-client",
        ])
        .unwrap();
        assert!(args.options.enable_mcp_server && args.print_mcp_client);
        assert_eq!(
            args.options.mcp_public_url.as_deref(),
            Some("https://mcp.example")
        );
        assert!(parse(&["--mcp-public-url"]).is_err());
    }

    #[test]
    fn rejects_incomplete_or_unknown_options() {
        assert!(parse(&["--tls-cert", "c.pem"]).is_err());
        assert!(parse(&["--port"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
    }
}
