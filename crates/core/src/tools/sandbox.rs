//! Bash sandboxing, as in the reference CLI: bubblewrap on Linux and
//! sandbox-exec on macOS keep commands from writing outside the project
//! (plus temp and configured paths) and can cut network access.
//!
//! `sandbox.mode` picks one of three modes, as in Codex: `read-only`,
//! `workspace-write` (the default) and `danger-full-access`. The legacy
//! `sandbox.enabled` maps to `workspace-write` (true) and
//! `danger-full-access` (false); `--sandbox <mode>` overrides both for one
//! launch. When the mode was only defaulted and the platform has no usable
//! backend, commands run unwrapped and the session start warns once.
//!
//! `sandbox.network.allowedDomains` / `deniedDomains` limit network access to
//! named domains, as in the reference CLI: the command runs without a network
//! of its own and reaches the outside only through a filtering HTTP proxy on
//! the host. On Linux a small bridge inside the sandbox (this executable,
//! started as `__sandbox-bridge`) carries the proxy's Unix socket to a local
//! port; on macOS the profile allows only the proxy's local port.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The project directory holding sandbox settings: `settings.json` (shared)
/// and `settings.local.json` (this machine; "don't ask again" answers).
pub const PROJECT_SETTINGS_DIR: &str = ".agents";

/// The project file where remembered sandbox hosts are saved.
pub fn local_settings_file(workspace: &Path) -> PathBuf {
    workspace
        .join(PROJECT_SETTINGS_DIR)
        .join("settings.local.json")
}

/// The effective `sandbox` settings: user `config/settings.json`, then the
/// project's `.agents/settings.json`, then `.agents/settings.local.json`.
/// Domains from `WebFetch(domain:...)` allow rules in these files are
/// collected as well, since the reference CLI merges them into the network
/// allowlist.
pub fn settings(data_dir: &Path, workspace: &Path) -> Value {
    let mut merged = json!({});
    let mut web_fetch_domains = Vec::new();
    for source in [
        crate::data_layout::DataLayout::from_root(&data_dir).config_file("settings.json"),
        workspace.join(PROJECT_SETTINGS_DIR).join("settings.json"),
        local_settings_file(workspace),
    ] {
        let Some(file) = std::fs::read(&source)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        for rule in file["permissions"]["allow"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(domain) = rule
                .strip_prefix("WebFetch(domain:")
                .and_then(|rest| rest.strip_suffix(')'))
            {
                web_fetch_domains.push(json!(domain));
            }
        }
        if let (Some(target), Some(layer)) = (merged.as_object_mut(), file["sandbox"].as_object()) {
            for (key, value) in layer {
                // Network lists add up across sources; other keys override.
                if key == "network"
                    && value.is_object()
                    && target.get("network").is_some_and(Value::is_object)
                {
                    let network = target.get_mut("network").unwrap().as_object_mut().unwrap();
                    for (name, item) in value.as_object().unwrap() {
                        match (
                            network.get_mut(name).and_then(Value::as_array_mut),
                            item.as_array(),
                        ) {
                            (Some(existing), Some(more)) => existing.extend(more.iter().cloned()),
                            _ => {
                                network.insert(name.clone(), item.clone());
                            }
                        }
                    }
                } else {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    }
    merged["webFetchDomains"] = Value::Array(web_fetch_domains);
    merged
}

/// What sandboxed commands may do; independent of the permission mode,
/// which decides when to ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::ReadOnly, Mode::WorkspaceWrite, Mode::DangerFullAccess];

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "read-only" => Some(Self::ReadOnly),
            "workspace-write" => Some(Self::WorkspaceWrite),
            "danger-full-access" => Some(Self::DangerFullAccess),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where the effective mode came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeSource {
    /// Neither `sandbox.mode` nor `sandbox.enabled` is set.
    Default,
    Settings,
    /// `--sandbox` for this launch.
    Launch,
}

/// The variable carrying `--sandbox` to the processes this launch starts
/// (workers, background sessions), so they use the same mode.
pub const MODE_ENV: &str = "DEEPSEEK_CODE_SANDBOX_MODE";

static MODE_OVERRIDE: std::sync::RwLock<Option<Mode>> = std::sync::RwLock::new(None);

/// Applies `--sandbox <mode>` to this process and the processes it starts.
pub fn set_mode_override(mode: Option<Mode>) {
    *MODE_OVERRIDE.write().unwrap_or_else(|e| e.into_inner()) = mode;
    match mode {
        Some(mode) => std::env::set_var(MODE_ENV, mode.as_str()),
        None => std::env::remove_var(MODE_ENV),
    }
}

fn mode_override() -> Option<Mode> {
    let set = *MODE_OVERRIDE.read().unwrap_or_else(|e| e.into_inner());
    set.or_else(|| std::env::var(MODE_ENV).ok().as_deref().and_then(Mode::parse))
}

/// The effective mode for these merged settings and where it came from.
/// An unknown `sandbox.mode` value is treated as `read-only`, the strictest.
pub fn resolve_mode(settings: &Value) -> (Mode, ModeSource) {
    resolve_mode_with(settings, mode_override())
}

fn resolve_mode_with(settings: &Value, launch: Option<Mode>) -> (Mode, ModeSource) {
    if let Some(mode) = launch {
        return (mode, ModeSource::Launch);
    }
    if let Some(mode) = settings["mode"].as_str() {
        return (Mode::parse(mode).unwrap_or(Mode::ReadOnly), ModeSource::Settings);
    }
    match settings["enabled"].as_bool() {
        Some(true) => (Mode::WorkspaceWrite, ModeSource::Settings),
        Some(false) => (Mode::DangerFullAccess, ModeSource::Settings),
        None => (Mode::WorkspaceWrite, ModeSource::Default),
    }
}

/// The mode commands actually run with: Full Access in bypass mode turns the
/// sandbox off, as does a defaulted mode without a usable backend.
pub fn effective_mode(
    settings: &Value,
    mode: crate::permissions::PermissionMode,
) -> Mode {
    if mode == crate::permissions::PermissionMode::BypassPermissions
        && crate::permissions::full_access()
    {
        return Mode::DangerFullAccess;
    }
    match resolve_mode(settings) {
        (_, ModeSource::Default) if !backend_usable() => Mode::DangerFullAccess,
        (sandbox, _) => sandbox,
    }
}

/// A one-line warning for the session start when the sandbox is on only by
/// default and cannot run here; `None` when there is nothing to say.
pub fn startup_warning(data_dir: &Path, workspace: &Path) -> Option<String> {
    let settings = settings(data_dir, workspace);
    let (mode, source) = resolve_mode(&settings);
    if source != ModeSource::Default || mode == Mode::DangerFullAccess || backend_usable() {
        return None;
    }
    let fix = if cfg!(target_os = "linux") {
        "install bubblewrap (bwrap) and allow unprivileged user namespaces"
    } else if cfg!(target_os = "macos") {
        "sandbox-exec is unavailable"
    } else {
        "this platform has no sandbox yet"
    };
    Some(format!(
        "Sandbox not active: {fix}. Commands run without isolation; set sandbox.mode to danger-full-access to silence this."
    ))
}

/// The sandbox line for `/status` and `/config`: the mode commands run with
/// and, when it is not simply the configured one, why.
pub fn describe(
    data_dir: &Path,
    workspace: &Path,
    mode: crate::permissions::PermissionMode,
) -> String {
    if mode == crate::permissions::PermissionMode::BypassPermissions
        && crate::permissions::full_access()
    {
        return "danger-full-access (Full Access)".into();
    }
    match resolve_mode(&settings(data_dir, workspace)) {
        (sandbox, ModeSource::Launch) => format!("{sandbox} (--sandbox)"),
        (Mode::DangerFullAccess, _) => Mode::DangerFullAccess.to_string(),
        (sandbox, ModeSource::Default) if !backend_usable() => {
            format!("{sandbox} (default, not active: no sandbox backend)")
        }
        (sandbox, ModeSource::Default) => format!("{sandbox} (default)"),
        (sandbox, ModeSource::Settings) => sandbox.to_string(),
    }
}

/// Whether this machine can run sandboxed commands, probed once per process.
pub fn backend_usable() -> bool {
    static USABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *USABLE.get_or_init(|| available_backend(&json!({"network": false})).is_some())
}

/// Whether the sandbox forbids dcl's own file tools (Write, Edit and the
/// like) from changing files: true in `read-only` mode.
pub fn forbids_file_changes(
    data_dir: &Path,
    workspace: &Path,
    mode: crate::permissions::PermissionMode,
) -> bool {
    effective_mode(&settings(data_dir, workspace), mode) == Mode::ReadOnly
}

/// Package-manager caches that `workspace-write` keeps writable, so builds
/// and installs inside the project still work. Only download caches: no
/// directory that holds programs on the PATH (such as `~/.cargo/bin`).
fn package_caches() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let cargo = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    vec![
        home.join(".cache"),
        home.join(".npm"),
        cargo.join("registry"),
        cargo.join("git"),
        cargo.join(".package-cache"),
        cargo.join(".package-cache-mutate"),
        cargo.join(".global-cache"),
        home.join("go").join("pkg").join("mod"),
        home.join(".m2").join("repository"),
        home.join(".gradle").join("caches"),
    ]
}

/// Apply Full Access only to the current executor's bypass mode.
pub fn effective_policy(
    settings: &Value,
    workspace: &Path,
    data_dir: &Path,
    extra_writable: &[PathBuf],
    mode: crate::permissions::PermissionMode,
) -> Option<Value> {
    if mode == crate::permissions::PermissionMode::BypassPermissions
        && crate::permissions::full_access()
    {
        return None;
    }
    policy(settings, workspace, data_dir, extra_writable)
}

/// What the tool receives when the sandbox is on: writable paths and network.
pub fn policy(
    settings: &Value,
    workspace: &Path,
    data_dir: &Path,
    extra_writable: &[PathBuf],
) -> Option<Value> {
    let (mode, source) = resolve_mode(settings);
    if mode == Mode::DangerFullAccess || (source == ModeSource::Default && !backend_usable()) {
        return None;
    }
    let read_only = mode == Mode::ReadOnly;
    // Read-only still allows the system temp directory: the Python tool
    // writes its script there, and many tools need scratch space.
    let mut writable: Vec<String> = Vec::new();
    if !read_only {
        writable.push(workspace.to_string_lossy().into_owned());
    }
    writable.push(std::env::temp_dir().to_string_lossy().into_owned());
    writable.extend(
        extra_writable
            .iter()
            .map(|path| path.to_string_lossy().into_owned()),
    );
    if !read_only {
        writable.extend(
            package_caches()
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned()),
        );
        writable.extend(
            settings["filesystem"]["allowWrite"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    let network = &settings["network"];
    let strings = |value: &Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    // Domain filtering applies once either list is configured.
    let rules = (network.get("allowedDomains").is_some() || network.get("deniedDomains").is_some()).then(|| {
        let mut allowed = strings(&network["allowedDomains"]);
        if network.get("allowedDomains").is_some() { allowed.extend(strings(&settings["webFetchDomains"])); }
        json!({"allowed": allowed, "denied": strings(&network["deniedDomains"]), "restricted": network.get("allowedDomains").is_some(), "dir": data_dir.join("sp")})
    });
    // Read-only has no network unless sandbox.network is configured.
    let network_on = network != "deny" && !(read_only && network.is_null());
    Some(json!({
        "mode": mode.as_str(),
        // Only an explicit choice makes an unusable backend an error, and
        // keeps PTY and WSL commands from running unwrapped.
        "explicit": source != ModeSource::Default,
        "writable": writable,
        "network": network_on,
        "network_rules": rules,
        "allow_unsandboxed": settings["allowUnsandboxedCommands"] != false,
    }))
}

/// Domain rules for the filtering proxy.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct NetworkRules {
    allowed: Vec<String>,
    denied: Vec<String>,
    /// Only listed domains may be reached (allowedDomains is set).
    restricted: bool,
}

fn domain_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(suffix) => host.len() > suffix.len() && host.ends_with(&format!(".{suffix}")),
        None => pattern == host,
    }
}

impl NetworkRules {
    fn from_policy(rules: &Value) -> Self {
        let list = |key: &str| {
            rules[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        Self {
            allowed: list("allowed"),
            denied: list("denied"),
            restricted: rules["restricted"] == true,
        }
    }

    /// A denied match always wins; otherwise the host must be listed when
    /// allowedDomains is set.
    fn allows(&self, host: &str) -> bool {
        !self
            .denied
            .iter()
            .any(|pattern| domain_matches(pattern, host))
            && (!self.restricted
                || self
                    .allowed
                    .iter()
                    .any(|pattern| domain_matches(pattern, host)))
    }
}

const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Serve one proxy client: CONNECT tunnels and absolute-URI HTTP requests to
/// allowed hosts; everything else gets a 403 naming the setting.
async fn serve<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut client: S,
    rules: Arc<NetworkRules>,
    blocked: Arc<Mutex<Vec<String>>>,
) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buffer = Vec::new();
    let end = loop {
        let mut chunk = [0u8; 4096];
        let read = client.read(&mut chunk).await?;
        anyhow::ensure!(read > 0, "client closed before sending a request");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
        anyhow::ensure!(buffer.len() <= MAX_HEAD_BYTES, "request head too large");
    };
    let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
    let rest = buffer[end..].to_vec();
    let first = head.lines().next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let (method, target, version) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or("HTTP/1.1"),
    );
    let (host, port, forwarded) = if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = target
            .rsplit_once(':')
            .context("CONNECT target needs host:port")?;
        (
            host.trim_matches(['[', ']']).to_owned(),
            port.parse::<u16>()?,
            None,
        )
    } else {
        let url = reqwest::Url::parse(target).context("proxy requests need an absolute URL")?;
        anyhow::ensure!(
            url.scheme() == "http",
            "only http:// URLs can be proxied without CONNECT"
        );
        let host = url
            .host_str()
            .context("URL has no host")?
            .trim_matches(['[', ']'])
            .to_owned();
        let path = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let head = head.replacen(first, &format!("{method} {path} {version}"), 1);
        (host, url.port_or_known_default().unwrap_or(80), Some(head))
    };
    // A host outside allowedDomains (and not denied) is the user's call.
    let denied = rules
        .denied
        .iter()
        .any(|pattern| domain_matches(pattern, &host));
    if !rules.allows(&host)
        && (denied || !ask_about(&rules, &request_url(&host, port, forwarded.is_none())).await)
    {
        blocked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(host.clone());
        let body = format!("Connection to {host} blocked by the sandbox network allowlist (sandbox.network.allowedDomains / deniedDomains in .agents/settings.json).\n");
        client.write_all(format!("HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await?;
        return Ok(());
    }
    let mut upstream = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await
    .context("connect timed out")??;
    match forwarded {
        None => {
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?
        }
        Some(head) => upstream.write_all(head.as_bytes()).await?,
    }
    upstream.write_all(&rest).await?;
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

struct Proxy {
    endpoint: String,
    /// Hosts refused so far, in order, so a command's result can name them.
    blocked: Arc<Mutex<Vec<String>>>,
}

/// What a sandboxed command asks to reach, as a URL: `https://host/` for a
/// tunnel to port 443, `http://host:port/` for a proxied plaintext request,
/// and `tcp://host:port` for a tunnel to any other port.
fn request_url(host: &str, port: u16, tunnel: bool) -> String {
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    match (tunnel, port) {
        (true, 443) => format!("https://{host}/"),
        (true, _) => format!("tcp://{host}:{port}"),
        (false, 80) => format!("http://{host}/"),
        (false, _) => format!("http://{host}:{port}/"),
    }
}

/// A question for the user: may a sandboxed command reach this URL (see
/// [`request_url`])?
pub type HostQuestion = (String, tokio::sync::oneshot::Sender<bool>);

/// Who answers host questions for a rule set: the turn running a sandboxed
/// command, while it runs. Without one, unlisted hosts are refused.
static ASKERS: std::sync::LazyLock<
    Mutex<HashMap<NetworkRules, tokio::sync::mpsc::Sender<HostQuestion>>>,
> = std::sync::LazyLock::new(Default::default);

/// Removes its asker when the command finishes.
pub struct AskerGuard {
    rules: NetworkRules,
    sender: tokio::sync::mpsc::Sender<HostQuestion>,
}

impl Drop for AskerGuard {
    fn drop(&mut self) {
        let mut askers = ASKERS.lock().unwrap_or_else(|e| e.into_inner());
        if askers
            .get(&self.rules)
            .is_some_and(|current| current.same_channel(&self.sender))
        {
            askers.remove(&self.rules);
        }
    }
}

/// Lets the caller answer host questions while a command with this policy
/// runs, as the reference CLI asks about hosts outside allowedDomains.
pub fn register_asker(
    policy: &Value,
) -> Option<(AskerGuard, tokio::sync::mpsc::Receiver<HostQuestion>)> {
    if policy["network"] == false
        || !policy["network_rules"].is_object()
        || policy["network_rules"]["restricted"] != true
    {
        return None;
    }
    let rules = NetworkRules::from_policy(&policy["network_rules"]);
    let (sender, receiver) = tokio::sync::mpsc::channel(8);
    ASKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(rules.clone(), sender.clone());
    Some((AskerGuard { rules, sender }, receiver))
}

/// Asks the registered caller about `url`; false when nobody can answer.
async fn ask_about(rules: &NetworkRules, url: &str) -> bool {
    let sender = ASKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(rules)
        .cloned();
    let Some(sender) = sender else { return false };
    let (reply, answer) = tokio::sync::oneshot::channel();
    if sender.send((url.to_owned(), reply)).await.is_err() {
        return false;
    }
    tokio::time::timeout(std::time::Duration::from_secs(600), answer)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false)
}

/// Running proxies, one per distinct rule set.
static PROXIES: std::sync::LazyLock<Mutex<HashMap<NetworkRules, Proxy>>> =
    std::sync::LazyLock::new(Default::default);

/// How many hosts the proxy for this policy has refused so far.
pub fn blocked_mark(policy: &Value) -> usize {
    let rules = NetworkRules::from_policy(&policy["network_rules"]);
    PROXIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&rules)
        .map_or(0, |proxy| {
            proxy
                .blocked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len()
        })
}

/// Hosts refused since `mark`, without repeats.
pub fn blocked_since(policy: &Value, mark: usize) -> Vec<String> {
    let rules = NetworkRules::from_policy(&policy["network_rules"]);
    let proxies = PROXIES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(proxy) = proxies.get(&rules) else {
        return Vec::new();
    };
    let blocked = proxy.blocked.lock().unwrap_or_else(|e| e.into_inner());
    let mut hosts: Vec<String> = Vec::new();
    for host in blocked.iter().skip(mark) {
        if !hosts.contains(host) {
            hosts.push(host.clone());
        }
    }
    hosts
}

/// The proxy for `rules`, started on the current runtime when first needed:
/// a Unix socket path on Linux, a local TCP port on other platforms.
fn ensure_proxy(rules: &Value) -> Result<String> {
    let parsed = NetworkRules::from_policy(rules);
    let mut proxies = PROXIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(proxy) = proxies.get(&parsed) {
        return Ok(proxy.endpoint.clone());
    }
    let runtime = tokio::runtime::Handle::try_current()
        .context("The sandbox network proxy needs an async runtime")?;
    let shared = Arc::new(parsed.clone());
    let blocked = Arc::new(Mutex::new(Vec::new()));
    let log = blocked.clone();
    let endpoint;
    #[cfg(unix)]
    if cfg!(target_os = "linux") {
        // Socket paths are limited to about 100 bytes; prefer the data
        // directory, falling back to the temp directory for long paths.
        let name = format!("{}-{}.sock", std::process::id(), proxies.len());
        let dir = PathBuf::from(rules["dir"].as_str().unwrap_or_default());
        let path =
            if dir.join(&name).as_os_str().len() < 100 && std::fs::create_dir_all(&dir).is_ok() {
                dir.join(&name)
            } else {
                std::env::temp_dir().join(format!("dcl-{name}"))
            };
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path)
            .with_context(|| format!("Starting the sandbox proxy at {}", path.display()))?;
        listener.set_nonblocking(true)?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::UnixListener::from_std(listener)?
        };
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (rules, log) = (shared.clone(), log.clone());
                tokio::spawn(async move {
                    if let Err(error) = serve(stream, rules, log).await {
                        tracing::debug!("sandbox proxy: {error:#}");
                    }
                });
            }
        });
        endpoint = path.to_string_lossy().into_owned();
        proxies.insert(
            parsed,
            Proxy {
                endpoint: endpoint.clone(),
                blocked,
            },
        );
        return Ok(endpoint);
    }
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").context("Starting the sandbox proxy")?;
    listener.set_nonblocking(true)?;
    endpoint = listener.local_addr()?.port().to_string();
    let listener = {
        let _guard = runtime.enter();
        tokio::net::TcpListener::from_std(listener)?
    };
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (rules, log) = (shared.clone(), log.clone());
            tokio::spawn(async move {
                if let Err(error) = serve(stream, rules, log).await {
                    tracing::debug!("sandbox proxy: {error:#}");
                }
            });
        }
    });
    proxies.insert(
        parsed,
        Proxy {
            endpoint: endpoint.clone(),
            blocked,
        },
    );
    Ok(endpoint)
}

fn proxy_env(port: &str) -> Vec<(String, String)> {
    let url = format!("http://127.0.0.1:{port}");
    let mut env: Vec<(String, String)> = ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"]
        .iter()
        .map(|name| (name.to_string(), url.clone()))
        .collect();
    env.extend(
        ["NO_PROXY", "no_proxy"]
            .iter()
            .map(|name| (name.to_string(), "localhost,127.0.0.1,::1".to_string())),
    );
    env
}

/// Run as `__sandbox-bridge SOCKET -- COMMAND...` inside the sandbox: listen
/// on a local port, carry each connection to the proxy's socket, and run the
/// command with the proxy variables set. Returns None for any other argv.
pub fn run_bridge_from_args() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    // The role is compared as an OS string and before anything is decoded:
    // ordinary startup must never read unrelated native arguments as UTF-8.
    if args.next().as_deref() != Some(std::ffi::OsStr::new("__sandbox-bridge")) {
        return None;
    }
    let bridge_args = args
        .map(std::ffi::OsString::into_string)
        .collect::<std::result::Result<Vec<String>, _>>()
        .map_err(|_| anyhow::anyhow!("sandbox bridge arguments must be UTF-8"))
        .and_then(|args| bridge(&args));
    Some(bridge_args.unwrap_or_else(|error| {
        eprintln!("sandbox bridge: {error:#}");
        126
    }))
}

#[cfg(unix)]
fn bridge(args: &[String]) -> Result<i32> {
    use std::os::unix::net::UnixStream;
    let socket = PathBuf::from(args.first().context("socket path missing")?);
    anyhow::ensure!(
        args.get(1).map(String::as_str) == Some("--") && args.len() > 2,
        "usage: __sandbox-bridge SOCKET -- COMMAND..."
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port().to_string();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let Ok(upstream) = UnixStream::connect(&socket) else {
                continue;
            };
            let (Ok(mut client_read), Ok(mut upstream_write)) =
                (client.try_clone(), upstream.try_clone())
            else {
                continue;
            };
            let (mut client_write, mut upstream_read) = (client, upstream);
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut client_read, &mut upstream_write);
                let _ = upstream_write.shutdown(std::net::Shutdown::Write);
            });
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut upstream_read, &mut client_write);
                let _ = client_write.shutdown(std::net::Shutdown::Write);
            });
        }
    });
    let status = std::process::Command::new(&args[2])
        .args(&args[3..])
        .envs(proxy_env(&port))
        .status()
        .with_context(|| format!("starting {}", args[2]))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(not(unix))]
fn bridge(_args: &[String]) -> Result<i32> {
    bail!("the sandbox bridge runs only on Unix")
}

/// The executable that runs the bridge: this one, unless a test names another.
fn bridge_executable() -> Result<PathBuf> {
    match std::env::var_os("DCL_SANDBOX_BRIDGE") {
        Some(path) => Ok(PathBuf::from(path)),
        None => std::env::current_exe().context("Locating the executable for the sandbox bridge"),
    }
}

fn bubblewrap() -> Option<PathBuf> {
    super::lsp_servers::find_on_path("bwrap")
}

/// Probe the OS facility before asking permission for a pinned shell. Never
/// retry the member command outside a sandbox after it has been dispatched.
pub(crate) fn available_backend(_policy: &Value) -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        let mut probe = std::process::Command::new(bubblewrap()?);
        probe.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        if _policy["network"] == false || _policy["network_rules"].is_object() {
            probe.arg("--unshare-net");
        }
        let status = probe.args(["--", "/bin/true"]).output().ok()?;
        return status.status.success().then_some("bubblewrap");
    }
    #[cfg(target_os = "macos")]
    {
        return std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output()
            .ok()?
            .status
            .success()
            .then_some("sandbox-exec");
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    None
}

/// The program and leading arguments that run `shell` inside the sandbox.
pub fn wrap(policy: &Value, shell: &str) -> Result<(String, Vec<String>)> {
    // Mount real paths: a writable directory reached through a symbolic link
    // (a linked TMPDIR, or /tmp on macOS) cannot be bound or matched as is.
    let mut writable: Vec<String> = Vec::new();
    for path in policy["writable"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if let Ok(real) = std::fs::canonicalize(path) {
            let real = real.to_string_lossy().into_owned();
            if !writable.contains(&real) {
                writable.push(real);
            }
        }
    }
    let writable: Vec<&str> = writable.iter().map(String::as_str).collect();
    let network = policy["network"] != false;
    let filtered = network && policy["network_rules"].is_object();
    if cfg!(target_os = "linux") {
        let bwrap = bubblewrap().context("The sandbox is enabled but bubblewrap (bwrap) is not installed; install it or set sandbox.mode to danger-full-access")?;
        let mut args: Vec<String> = [
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--die-with-parent",
        ]
        .map(String::from)
        .to_vec();
        for path in writable {
            args.extend(["--bind".into(), path.into(), path.into()]);
        }
        if !network || filtered {
            args.push("--unshare-net".into());
        }
        args.push("--".into());
        if filtered {
            let socket = ensure_proxy(&policy["network_rules"])?;
            args.extend([
                bridge_executable()?.to_string_lossy().into_owned(),
                "__sandbox-bridge".into(),
                socket,
                "--".into(),
            ]);
        }
        args.push(shell.into());
        return Ok((bwrap.to_string_lossy().into_owned(), args));
    }
    if cfg!(target_os = "macos") {
        let quote = |path: &str| format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""));
        let mut profile = String::from("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write* (literal \"/dev/null\") (subpath \"/private/tmp\") (subpath \"/private/var/folders\")");
        for path in writable {
            profile.push_str(&format!(" (subpath {})", quote(path)));
        }
        profile.push_str(")\n");
        if !network {
            profile.push_str("(deny network*)\n");
        }
        if filtered {
            // Untested here: only the proxy's local port is reachable.
            let port = ensure_proxy(&policy["network_rules"])?;
            profile.push_str(&format!("(deny network-outbound)\n(allow network-outbound (remote ip \"localhost:{port}\"))\n(allow network-outbound (remote unix-socket))\n"));
            let mut args = vec!["-p".into(), profile, "/usr/bin/env".into()];
            args.extend(
                proxy_env(&port)
                    .into_iter()
                    .map(|(name, value)| format!("{name}={value}")),
            );
            args.push(shell.into());
            return Ok(("/usr/bin/sandbox-exec".into(), args));
        }
        return Ok((
            "/usr/bin/sandbox-exec".into(),
            vec!["-p".into(), profile, shell.into()],
        ));
    }
    bail!("The sandbox is enabled but is not supported on this platform; set sandbox.mode to danger-full-access")
}

#[cfg(test)]
mod network_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn domain_rules_match_wildcards_and_deny_wins() {
        assert!(
            domain_matches("*.example.com", "api.example.com")
                && !domain_matches("*.example.com", "example.com")
        );
        assert!(
            domain_matches("GitHub.com.", "github.com")
                && !domain_matches("github.com", "evilgithub.com")
        );
        let rules = NetworkRules {
            allowed: vec!["*.npmjs.org".into(), "github.com".into()],
            denied: vec!["bad.npmjs.org".into()],
            restricted: true,
        };
        assert!(rules.allows("registry.npmjs.org") && rules.allows("github.com"));
        assert!(!rules.allows("bad.npmjs.org") && !rules.allows("example.com"));
        let deny_only = NetworkRules {
            allowed: vec![],
            denied: vec!["example.com".into()],
            restricted: false,
        };
        assert!(deny_only.allows("github.com") && !deny_only.allows("example.com"));
    }

    #[test]
    fn network_lists_add_up_across_sources_with_web_fetch_rules() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join(".agents")).unwrap();
        crate::data_layout::write_config_file(data.path().join("config/settings.json"), r#"{"sandbox":{"enabled":true,"network":{"allowedDomains":["github.com"]}},"permissions":{"allow":["WebFetch(domain:docs.rs)","Bash(ls)"]}}"#).unwrap();
        std::fs::write(workspace.path().join(".agents/settings.json"), r#"{"sandbox":{"network":{"allowedDomains":["*.npmjs.org"],"deniedDomains":["x.npmjs.org"]}}}"#).unwrap();
        let policy = policy(
            &settings(data.path(), workspace.path()),
            workspace.path(),
            data.path(),
            &[],
        )
        .unwrap();
        let rules = &policy["network_rules"];
        assert_eq!(
            rules["allowed"],
            json!(["github.com", "*.npmjs.org", "docs.rs"])
        );
        assert_eq!(rules["denied"], json!(["x.npmjs.org"]));
        assert_eq!(policy["network"], true);
        // Without either list, the network stays open as before.
        assert!(
            super::policy(&json!({"enabled":true}), workspace.path(), data.path(), &[]).unwrap()
                ["network_rules"]
                .is_null()
        );
    }

    #[test]
    fn host_questions_name_the_scheme() {
        assert_eq!(request_url("pypi.org", 443, true), "https://pypi.org/");
        assert_eq!(request_url("pypi.org", 22, true), "tcp://pypi.org:22");
        assert_eq!(request_url("pypi.org", 80, false), "http://pypi.org/");
        assert_eq!(
            request_url("pypi.org", 8080, false),
            "http://pypi.org:8080/"
        );
        assert_eq!(request_url("::1", 443, true), "https://[::1]/");
    }

    #[tokio::test]
    async fn unlisted_hosts_are_put_to_the_registered_asker() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = server.accept().await {
                let _ = stream.write_all(b"pong").await;
            }
        });
        // A rule set of its own, so other tests' askers never interfere.
        let policy = json!({"network": true, "network_rules": {"allowed": ["only.example.test"], "denied": ["blocked.example.test"], "restricted": true}});
        let rules = Arc::new(NetworkRules::from_policy(&policy["network_rules"]));
        let (_guard, mut questions) = register_asker(&policy).unwrap();
        let connect = |host: &'static str, rules: Arc<NetworkRules>| async move {
            let (mut client, proxy_side) = tokio::io::duplex(8192);
            tokio::spawn(serve(proxy_side, rules, Default::default()));
            client
                .write_all(format!("CONNECT {host}:{port} HTTP/1.1\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut reply = vec![0u8; 256];
            let read = client.read(&mut reply).await.unwrap();
            String::from_utf8_lossy(&reply[..read]).into_owned()
        };
        // Approved: the tunnel opens.
        let pending = tokio::spawn(connect("localhost", rules.clone()));
        let (url, reply) = questions.recv().await.unwrap();
        assert_eq!(url, format!("tcp://localhost:{port}"));
        reply.send(true).unwrap();
        assert!(pending.await.unwrap().starts_with("HTTP/1.1 200"));
        // Refused: a 403.
        let pending = tokio::spawn(connect("localhost", rules.clone()));
        questions.recv().await.unwrap().1.send(false).unwrap();
        assert!(pending.await.unwrap().starts_with("HTTP/1.1 403"));
        // A denied host is refused without asking.
        assert!(connect("blocked.example.test", rules.clone())
            .await
            .starts_with("HTTP/1.1 403"));
        assert!(questions.try_recv().is_err());
    }

    #[tokio::test]
    async fn proxy_tunnels_allowed_hosts_and_refuses_others() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = server.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let read = stream.read(&mut buf).await.unwrap_or(0);
                    let _ = stream
                        .write_all(
                            format!("echo:{}", String::from_utf8_lossy(&buf[..read])).as_bytes(),
                        )
                        .await;
                });
            }
        });
        let rules = Arc::new(NetworkRules {
            allowed: vec!["localhost".into()],
            denied: vec![],
            restricted: true,
        });
        let (mut client, proxy_side) = tokio::io::duplex(8192);
        tokio::spawn(serve(proxy_side, rules.clone(), Default::default()));
        client
            .write_all(
                format!("CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost\r\n\r\nping")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut reply = vec![0u8; 256];
        let mut got = String::new();
        while !got.contains("echo:ping") {
            let read = client.read(&mut reply).await.unwrap();
            assert!(read > 0, "{got}");
            got.push_str(&String::from_utf8_lossy(&reply[..read]));
        }
        assert!(got.starts_with("HTTP/1.1 200 Connection Established"));
        let (mut client, proxy_side) = tokio::io::duplex(8192);
        let blocked: Arc<Mutex<Vec<String>>> = Default::default();
        tokio::spawn(serve(proxy_side, rules, blocked.clone()));
        client
            .write_all(
                format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut refused = String::new();
        client.read_to_string(&mut refused).await.unwrap();
        assert!(
            refused.starts_with("HTTP/1.1 403") && refused.contains("allowedDomains"),
            "{refused}"
        );
        assert_eq!(*blocked.lock().unwrap(), ["127.0.0.1"]);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn settings_merge_and_policy_lists_writable_paths() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join(".agents")).unwrap();
        std::fs::create_dir_all(workspace.path().join(".claude")).unwrap();
        crate::data_layout::write_config_file(
            data.path().join("config/settings.json"),
            r#"{"sandbox":{"enabled":true,"network":"deny"}}"#,
        )
        .unwrap();
        // The project file sets a value; the local file overrides it.
        std::fs::write(
            workspace.path().join(".agents/settings.json"),
            r#"{"sandbox":{"allowUnsandboxedCommands":false,"filesystem":{"allowWrite":["/var/cache/shared"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            workspace.path().join(".agents/settings.local.json"),
            r#"{"sandbox":{"filesystem":{"allowWrite":["/var/cache/x"]}}}"#,
        )
        .unwrap();
        // `.claude` settings no longer configure the sandbox.
        std::fs::write(
            workspace.path().join(".claude/settings.json"),
            r#"{"sandbox":{"network":"allow","filesystem":{"allowWrite":["/claude"]}},"permissions":{"allow":["WebFetch(domain:claude.example)"]}}"#,
        )
        .unwrap();
        let merged = settings(data.path(), workspace.path());
        assert_eq!(merged["webFetchDomains"], json!([]));
        let policy = policy(&merged, workspace.path(), data.path(), &[]).unwrap();
        assert_eq!(policy["network"], false);
        assert_eq!(policy["allow_unsandboxed"], false);
        let writable = policy["writable"].as_array().unwrap();
        assert!(writable.iter().any(|p| p == "/var/cache/x"));
        assert!(!writable.iter().any(|p| p == "/var/cache/shared" || p == "/claude"));
        assert!(super::policy(
            &json!({"enabled":false}),
            workspace.path(),
            data.path(),
            &[]
        )
        .is_none());
    }

    #[test]
    fn mode_comes_from_launch_then_mode_then_the_legacy_switch() {
        use ModeSource::*;
        let resolve = resolve_mode_with;
        assert_eq!(resolve(&json!({}), None), (Mode::WorkspaceWrite, Default));
        assert_eq!(resolve(&json!({"enabled":true}), None), (Mode::WorkspaceWrite, Settings));
        assert_eq!(resolve(&json!({"enabled":false}), None), (Mode::DangerFullAccess, Settings));
        assert_eq!(
            resolve(&json!({"enabled":false,"mode":"read-only"}), None),
            (Mode::ReadOnly, Settings)
        );
        // An unknown value is the strictest mode, never no sandbox.
        assert_eq!(resolve(&json!({"mode":"typo"}), None), (Mode::ReadOnly, Settings));
        assert_eq!(
            resolve(&json!({"mode":"read-only"}), Some(Mode::DangerFullAccess)),
            (Mode::DangerFullAccess, Launch)
        );
        for mode in Mode::ALL {
            assert_eq!(Mode::parse(mode.as_str()), Some(mode));
        }
    }

    #[test]
    fn read_only_policy_writes_only_temp_and_keeps_network_off_by_default() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let extra = data.path().join("state");
        let read_only = policy(
            &json!({"mode":"read-only","filesystem":{"allowWrite":["/var/cache/x"]}}),
            workspace.path(),
            data.path(),
            &[extra.clone()],
        )
        .unwrap();
        assert_eq!(read_only["mode"], "read-only");
        assert_eq!(read_only["explicit"], true);
        assert_eq!(read_only["network"], false);
        let writable: Vec<_> = read_only["writable"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(
            writable,
            [std::env::temp_dir().to_string_lossy().as_ref(), extra.to_string_lossy().as_ref()]
        );
        // A configured network setting applies in read-only too.
        let online = policy(&json!({"mode":"read-only","network":"allow"}), workspace.path(), data.path(), &[]).unwrap();
        assert_eq!(online["network"], true);
        assert!(policy(&json!({"mode":"danger-full-access"}), workspace.path(), data.path(), &[]).is_none());
        let write = policy(&json!({"mode":"workspace-write"}), workspace.path(), data.path(), &[]).unwrap();
        assert_eq!(write["writable"][0], workspace.path().to_string_lossy().as_ref());
        assert_eq!(write["network"], true);
        // Defaulted: present only where a backend runs, and marked implicit.
        match policy(&json!({}), workspace.path(), data.path(), &[]) {
            Some(default) => {
                assert!(backend_usable());
                assert_eq!(default["explicit"], false);
            }
            None => assert!(!backend_usable()),
        }
    }

    #[tokio::test]
    async fn sandboxed_commands_write_only_to_allowed_paths_and_can_lose_network() {
        if super::super::lsp_servers::find_on_path("bwrap").is_none() {
            return;
        }
        crate::config::OrchestrationConfig::init_global().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
        let cwd = workspace.path().to_str().unwrap();
        let policy = policy(
            &json!({"enabled":true,"network":"deny"}),
            workspace.path(),
            workspace.path(),
            &[],
        )
        .unwrap();
        let run = |command: String| {
            super::super::tool_bash_async(
                json!({"command":command,"__sandbox":policy.clone()}),
                cwd,
            )
        };
        let inside = run("echo ok > inside.txt && cat inside.txt".into())
            .await
            .unwrap();
        assert_eq!(inside["stdout"].as_str().unwrap().trim(), "ok");
        let blocked = run(format!("echo no > {}/x.txt", outside.path().display())).await;
        assert!(blocked.is_err() || blocked.unwrap()["exit_code"] != 0);
        assert!(!outside.path().join("x.txt").exists());
        let escaped = super::super::tool_bash_async(json!({"command":format!("echo yes > {}/y.txt", outside.path().display()),"__sandbox":policy.clone(),"dangerouslyDisableSandbox":true}), cwd).await.unwrap();
        assert_eq!(escaped["exit_code"], 0);
        assert!(outside.path().join("y.txt").exists());
    }

    #[tokio::test]
    async fn read_only_commands_cannot_write_the_workspace_but_use_temp() {
        if super::super::lsp_servers::find_on_path("bwrap").is_none() {
            return;
        }
        crate::config::OrchestrationConfig::init_global().unwrap();
        // The workspace must sit outside the temp directory, which stays writable.
        let workspace = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
        let cwd = workspace.path().to_str().unwrap();
        let policy = policy(&json!({"mode":"read-only"}), workspace.path(), workspace.path(), &[]).unwrap();
        let run = |command: String| {
            super::super::tool_bash_async(json!({"command":command,"__sandbox":policy.clone()}), cwd)
        };
        let blocked = run("echo no > inside.txt".into()).await;
        assert!(blocked.is_err() || blocked.unwrap()["exit_code"] != 0);
        assert!(!workspace.path().join("inside.txt").exists());
        let scratch = std::env::temp_dir().join(format!("dcl-ro-{}", uuid::Uuid::new_v4()));
        let temp = run(format!("echo ok > {0} && cat {0} && rm {0}", scratch.display())).await.unwrap();
        assert_eq!(temp["stdout"].as_str().unwrap().trim(), "ok");
        let reads = run("ls -a".into()).await.unwrap();
        assert_eq!(reads["exit_code"], 0);
    }
}
