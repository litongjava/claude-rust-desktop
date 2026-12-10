//! A multi-user server: accounts sign in with a username and password and
//! each one is served from its own data directory, so sessions, model
//! configuration, memory, MCP servers and skills never mix.
//!
//! Every account gets a [tenant](Tenant): the ordinary single-user Bridge API
//! built over that account's directory, running on a runtime whose threads are
//! bound to the directory. Code that looks the data directory up instead of
//! receiving it therefore sees the account's directory, even in tasks a request
//! spawns. The holder of the server's access key is the server owner and keeps
//! the server's own data directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use deepseek_code_users::{is_session_token, Role, User, UserError, UserStore};
use serde::Deserialize;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::routes::mcp_endpoint::{self, McpEndpoint, VerifiedAccount};
use super::server_mode::{self, AccessPolicy};

/// Settings of a multi-user server.
pub struct AccountsOptions {
    /// The server's data directory: the owner's data, and under `accounts/`
    /// the account store and every account's data.
    pub root: PathBuf,
    pub https: bool,
    /// The login page offers signing in with the access key. API clients may
    /// still send the key as a bearer token when this is off.
    pub key_login: bool,
    pub static_dir: Option<PathBuf>,
    /// Access keys of the server owner and the origin rules for browsers.
    pub policy: AccessPolicy,
    /// Launch flags such as `--dangerously-skip-permissions`, for every account.
    pub permissions: crate::launch_permissions::LaunchPermissions,
    /// The remote MCP endpoint (`--enable-mcp-server`): each account approves
    /// its own clients and their tools run in that account.
    pub mcp_server: bool,
    pub mcp_public_url: Option<String>,
}

/// The Bridge API of one account.
struct Tenant {
    scope: deepseek_code_core::runtime::AccountScope,
    runtime: tokio::runtime::Handle,
    router: Router,
}

/// Who a request comes from.
#[derive(Clone)]
enum Identity {
    /// The access-key holder; uses the server's data directory.
    Owner,
    User(User),
}

impl Identity {
    fn is_admin(&self) -> bool {
        match self {
            Identity::Owner => true,
            Identity::User(user) => user.is_admin(),
        }
    }

    fn tenant_key(&self) -> String {
        match self {
            Identity::Owner => String::new(),
            Identity::User(user) => user.id.clone(),
        }
    }
}

pub struct AccountsHost {
    users: Arc<UserStore>,
    /// One OAuth client and grant store for the server; each grant names the
    /// account that approved it.
    mcp: Option<Arc<McpEndpoint>>,
    tenants: tokio::sync::Mutex<HashMap<String, Arc<Tenant>>>,
    options: AccountsOptions,
}

type Host = Arc<AccountsHost>;

impl AccountsHost {
    pub fn open(options: AccountsOptions) -> anyhow::Result<Host> {
        let users = UserStore::open(&options.root.join("accounts"))
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        // Accounts sign in through the host, which marks verified requests;
        // the endpoint's own policy accepts no keys.
        let mcp = options.mcp_server.then(|| {
            Arc::new(McpEndpoint::new(
                &options.root,
                options.mcp_public_url.clone(),
                Arc::new(AccessPolicy {
                    keys: Vec::new(),
                    server_mode: true,
                    allowed_origins: options.policy.allowed_origins.clone(),
                    mcp_server: true,
                }),
            ))
        });
        Ok(Arc::new(Self {
            mcp,
            users: Arc::new(users),
            tenants: Default::default(),
            options,
        }))
    }

    /// The complete router: account routes, the web UI and every account's API.
    pub fn router(self: &Host) -> Router {
        Router::new()
            .route("/api/auth/status", get(status))
            .route("/api/auth/register", post(register))
            .route("/api/auth/login", post(login))
            .route("/api/auth/logout", post(logout))
            .route("/api/auth/password", post(change_password))
            .route("/api/admin/users", get(list_users).post(create_user))
            .route("/api/admin/users/{id}", patch(update_user))
            .route(
                "/api/admin/settings",
                get(admin_settings).put(update_admin_settings),
            )
            .route("/health", get(health))
            .fallback(dispatch)
            .layer(axum::middleware::from_fn_with_state(self.clone(), guard))
            .with_state(self.clone())
    }

    /// Opens the owner's data, starting its scheduler.
    pub async fn start_owner(&self) -> anyhow::Result<()> {
        self.tenant(&Identity::Owner).await.map(|_| ())
    }

    /// Ends the MCP clients an account approved.
    fn revoke_mcp(&self, account: &str) {
        if let Some(endpoint) = &self.mcp {
            if let Err(error) = endpoint.oauth.revoke_account(account) {
                tracing::error!(module = "Accounts", "Revoking MCP grants failed: {error:#}");
            }
        }
    }

    fn identify(&self, headers: &HeaderMap) -> Option<Identity> {
        for credential in server_mode::request_credentials(headers) {
            if is_session_token(&credential) {
                if let Ok(Some(user)) = self.users.authenticate(&credential) {
                    return Some(Identity::User(user));
                }
            } else if self.options.policy.accepts(credential.trim()) {
                return Some(Identity::Owner);
            }
        }
        None
    }

    /// The owner keeps the server's data and is not confined; an account
    /// gets its own directory and stays in its workspace.
    fn scope(&self, identity: &Identity) -> deepseek_code_core::runtime::AccountScope {
        match identity {
            Identity::Owner => deepseek_code_core::runtime::AccountScope {
                data_dir: self.options.root.clone(),
                confined: false,
            },
            Identity::User(user) => deepseek_code_core::runtime::AccountScope {
                data_dir: self.users.user_dir(&user.id),
                confined: true,
            },
        }
    }

    async fn tenant(&self, identity: &Identity) -> anyhow::Result<Arc<Tenant>> {
        let key = identity.tenant_key();
        let mut tenants = self.tenants.lock().await;
        if let Some(tenant) = tenants.get(&key) {
            return Ok(tenant.clone());
        }
        let tenant = Arc::new(
            build_tenant(
                self.scope(identity),
                self.options.https,
                self.options.permissions,
                self.mcp.clone(),
            )
            .await?,
        );
        tenants.insert(key, tenant.clone());
        Ok(tenant)
    }
}

/// Starts an account's Bridge on its own runtime. Tenants live as long as the
/// server: the runtime is leaked because dropping one inside another runtime
/// panics, and accounts are few.
async fn build_tenant(
    scope: deepseek_code_core::runtime::AccountScope,
    https: bool,
    permissions: crate::launch_permissions::LaunchPermissions,
    mcp: Option<Arc<McpEndpoint>>,
) -> anyhow::Result<Tenant> {
    std::fs::create_dir_all(&scope.data_dir)?;
    if scope.confined {
        std::fs::create_dir_all(scope.workspace())?;
    }
    let bound = scope.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .thread_stack_size(crate::WORKER_STACK_SIZE)
        .thread_name("dc-account")
        .on_thread_start(move || {
            deepseek_code_core::runtime::bind_thread_account_scope(Some(bound.clone()))
        })
        .build()?;
    let runtime: &'static tokio::runtime::Runtime = Box::leak(Box::new(runtime));
    let dir = scope.data_dir.clone();
    let router = runtime
        .spawn(async move {
            let paths = deepseek_code_core::runtime::RuntimePaths::new(dir.clone())?;
            paths.layout().migrate_if_needed()?;
            let db = paths.open_database()?;
            let scheduler_db = db.clone();
            let scheduler_dir = dir.clone();
            tokio::spawn(async move {
                crate::scheduler::ScheduledTaskScheduler::new(scheduler_db)
                    .with_data_dir(scheduler_dir)
                    .start()
                    .await;
            });
            let bridge = super::BridgeServer::new(dir, db).with_launch_permissions(permissions);
            anyhow::Ok(bridge.tenant_router(https, mcp).await)
        })
        .await??;
    Ok(Tenant {
        scope,
        runtime: runtime.handle().clone(),
        router,
    })
}

/// Clients wait for a healthy server with a working database; here that is
/// the account store, since each account's own data opens when it signs in.
async fn health(State(host): State<Host>) -> Response {
    let database = host.users.has_users().is_ok();
    let status = if database {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body =
        json!({"status": if database { "healthy" } else { "unhealthy" }, "database": database});
    (status, Json(body)).into_response()
}

fn is_api_path(path: &str) -> bool {
    path.starts_with("/api/")
        || path == "/metrics"
        || path.starts_with("/data/")
        || path.starts_with("/custom/")
}

/// Rejects other sites' browsers, then lets account routes and the web UI
/// through; API requests are authenticated in `dispatch`.
async fn guard(
    State(host): State<Host>,
    mut request: Request,
    next: axum::middleware::Next,
) -> Response {
    let uri = request.uri().clone();
    server_mode::fill_host_from_authority(request.headers_mut(), &uri);
    if request.method() != Method::OPTIONS && !host.options.policy.origin_allowed(request.headers())
    {
        return failure(
            StatusCode::FORBIDDEN,
            "cross_origin",
            "Cross-origin request rejected",
        );
    }
    next.run(request).await
}

/// Sends an API request to the caller's account, or serves the web UI.
async fn dispatch(State(host): State<Host>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    if !is_api_path(&path) {
        return match &host.options.static_dir {
            Some(static_dir) => serve_static(static_dir, request).await,
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if let Some(endpoint) = host.mcp.clone() {
        if mcp_endpoint::is_public(&path) {
            return dispatch_mcp(&host, &endpoint, request).await;
        }
    }
    let Some(identity) = host.identify(request.headers()) else {
        return failure(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Sign in to continue",
        );
    };
    run_as(&host, &identity, request).await
}

/// Runs a request in an account's Bridge, inside that account's workspace.
async fn run_as(host: &AccountsHost, identity: &Identity, request: Request) -> Response {
    let tenant = match host.tenant(identity).await {
        Ok(tenant) => tenant,
        Err(error) => {
            tracing::error!(
                module = "Accounts",
                "Opening account data failed: {error:#}"
            );
            return failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "account_unavailable",
                "Your account data could not be opened; ask the server administrator to check the server log",
            );
        }
    };
    let request = if tenant.scope.confined {
        match confine(&tenant.scope, request).await {
            Ok(request) => request,
            Err(response) => return response,
        }
    } else {
        request
    };
    let router = tenant.router.clone();
    let scope = tenant.scope.clone();
    let run = deepseek_code_core::runtime::with_account_scope(scope, async move {
        router.oneshot(request).await.into_response()
    });
    match tenant.runtime.spawn(run).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(module = "Accounts", "Request task failed: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

impl Identity {
    fn verified(&self) -> VerifiedAccount {
        match self {
            Identity::Owner => VerifiedAccount {
                account: None,
                name: "the server owner".into(),
            },
            Identity::User(user) => VerifiedAccount {
                account: Some(user.id.clone()),
                name: user.username.clone(),
            },
        }
    }
}

/// The remote MCP endpoint's public paths. A tool request runs in the account
/// whose grant its bearer token carries; the consent page signs the account
/// in first; metadata and the token endpoint need no account and are answered
/// by the owner's Bridge.
async fn dispatch_mcp(host: &Host, endpoint: &McpEndpoint, mut request: Request) -> Response {
    let path = request.uri().path().to_owned();
    if path == "/api/mcp/oauth/authorize" {
        return mcp_authorize(host, request).await;
    }
    if path.starts_with("/api/mcp/") && path != "/api/mcp/oauth/token" {
        let grant = server_mode::request_credentials(request.headers())
            .into_iter()
            .find_map(|token| endpoint.oauth.validate_access(token.trim()));
        if let Some(grant) = grant {
            let identity = match grant.account {
                None => Identity::Owner,
                Some(id) => match host.users.get(&id) {
                    Ok(user) if !user.disabled => Identity::User(user),
                    // Disabling revokes grants; this covers a store that was not reachable.
                    _ => {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "invalid_token"})),
                        )
                            .into_response()
                    }
                },
            };
            request.extensions_mut().insert(identity.verified());
            return run_as(host, &identity, request).await;
        }
        // The owner's endpoint answers an unknown token with the OAuth challenge.
    }
    run_as(host, &Identity::Owner, request).await
}

/// Largest consent form accepted.
const MAX_FORM: usize = 64 * 1024;

async fn mcp_authorize(host: &Host, request: Request) -> Response {
    let identity = host.identify(request.headers());
    if request.method() == Method::GET {
        let query = request.uri().query().unwrap_or_default().to_owned();
        return match identity {
            Some(identity) => {
                let mut request = request;
                request.extensions_mut().insert(identity.verified());
                run_as(host, &identity, request).await
            }
            None => mcp_sign_in_page(host, &query, None, StatusCode::OK),
        };
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_FORM).await else {
        return mcp_endpoint::bad_request("The form is too large");
    };
    let form: HashMap<String, String> =
        form_urlencoded_pairs(std::str::from_utf8(&bytes).unwrap_or_default())
            .into_iter()
            .collect();
    let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    if field("decision") == "signin" {
        return mcp_sign_in(host, &form).await;
    }
    let Some(identity) = identity else {
        return mcp_sign_in_page(
            host,
            "",
            Some("Your sign-in ended. Start connecting from the MCP client again."),
            StatusCode::UNAUTHORIZED,
        );
    };
    let mut request = Request::from_parts(parts, Body::from(bytes));
    request.extensions_mut().insert(identity.verified());
    run_as(host, &identity, request).await
}

/// Signs the browser in for the consent page, then returns to it.
async fn mcp_sign_in(host: &Host, form: &HashMap<String, String>) -> Response {
    let field = |name: &str| {
        form.get(name)
            .map(|v| v.trim().to_owned())
            .unwrap_or_default()
    };
    let query = field("query");
    let key = field("access_token");
    let token = if !key.is_empty() && host.options.key_login {
        host.options.policy.accepts(&key).then_some(key)
    } else {
        let users = host.users.clone();
        let (username, password) = (
            field("username"),
            form.get("password").cloned().unwrap_or_default(),
        );
        match blocking(move || users.login(&username, &password)).await {
            Ok(login) => Some(login.token),
            Err(UserError::Disabled) => {
                return mcp_sign_in_page(
                    host,
                    &query,
                    Some("This account is disabled. Ask an administrator to enable it."),
                    StatusCode::FORBIDDEN,
                )
            }
            Err(_) => None,
        }
    };
    let Some(token) = token else {
        tokio::time::sleep(Duration::from_millis(800)).await;
        return mcp_sign_in_page(
            host,
            &query,
            Some("Wrong username or password."),
            StatusCode::UNAUTHORIZED,
        );
    };
    let location = format!("/api/mcp/oauth/authorize?{query}");
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location),
            (
                header::SET_COOKIE,
                server_mode::session_cookie(&token, host.options.https),
            ),
        ],
    )
        .into_response()
}

fn mcp_sign_in_page(
    host: &AccountsHost,
    query: &str,
    error: Option<&str>,
    status: StatusCode,
) -> Response {
    use mcp_endpoint::escape;
    let error = error
        .map(|message| format!("<p role=\"alert\"><strong>{}</strong></p>", escape(message)))
        .unwrap_or_default();
    let key = if host.options.key_login {
        "<details><summary>Use the server access token</summary>\
         <label for=\"t\">Access token</label><input id=\"t\" name=\"access_token\" type=\"password\" autocomplete=\"off\"></details>"
    } else {
        ""
    };
    let body = format!(
        "<p>Sign in with your account on this server to connect an MCP client. Its tools will run in your account.</p>{error}\
         <form method=\"post\"><input type=\"hidden\" name=\"query\" value=\"{query}\">\
         <label for=\"u\">Username</label><input id=\"u\" name=\"username\" autocomplete=\"username\">\
         <label for=\"p\">Password</label><input id=\"p\" name=\"password\" type=\"password\" autocomplete=\"current-password\">\
         {key}<div class=\"row\"><button name=\"decision\" value=\"signin\">Sign in</button></div></form>",
        query = escape(query),
    );
    let mut response = (
        status,
        axum::response::Html(mcp_endpoint::page("Sign in to DeepSeek Code", &body)),
    )
        .into_response();
    response.headers_mut().insert(
        header::X_FRAME_OPTIONS,
        axum::http::HeaderValue::from_static("DENY"),
    );
    response
}

/// Request fields that name a file or directory on the server.
const PATH_FIELDS: &[&str] = &[
    "path",
    "paths",
    "cwd",
    "dir",
    "directory",
    "root",
    "workspace",
    "workspace_path",
    "workspacePath",
    "working_dir",
    "workingDir",
    "project_path",
    "projectPath",
    "repo_path",
    "repoPath",
    "file_path",
    "filePath",
    "file",
    "files",
    "target",
    "destination",
    "dest",
    "source",
    "folder",
    "base",
    "location",
];

/// JSON bodies larger than this are not inspected; none of the requests that
/// carry paths come close.
const MAX_INSPECTED_BODY: usize = 32 * 1024 * 1024;

/// Refuses a confined account's request when a path it names leaves the
/// account's workspace and data directory.
async fn confine(
    scope: &deepseek_code_core::runtime::AccountScope,
    request: Request,
) -> Result<Request, Response> {
    let outside = |value: &str| -> Option<String> {
        let path = path_value(value, &scope.workspace())?;
        let allowed = deepseek_code_core::runtime::with_scope_sync(scope.clone(), || {
            deepseek_code_core::runtime::account_allows(&path)
        });
        (!allowed).then(|| value.to_owned())
    };
    let refuse = |value: String| {
        failure(
            StatusCode::FORBIDDEN,
            "outside_workspace",
            &format!(
                "{value} is outside your workspace; on this server your projects live in {}",
                scope.workspace().display()
            ),
        )
    };
    if let Some(query) = request.uri().query() {
        for (key, value) in form_urlencoded_pairs(query) {
            if PATH_FIELDS.contains(&key.as_str()) {
                if let Some(value) = outside(&value) {
                    return Err(refuse(value));
                }
            }
        }
    }
    let is_json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if !is_json {
        return Ok(request);
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_INSPECTED_BODY)
        .await
        .map_err(|_| {
            failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "Request body is too large",
            )
        })?;
    if let Ok(json) = serde_json::from_slice::<Value>(&bytes) {
        let mut found = None;
        find_paths(&json, &mut |value| {
            if found.is_none() {
                found = outside(value);
            }
        });
        if let Some(value) = found {
            return Err(refuse(value));
        }
    }
    Ok(Request::from_parts(parts, Body::from(bytes)))
}

/// Calls `visit` with every string under a path field, at any depth.
fn find_paths(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if PATH_FIELDS.contains(&key.as_str()) {
                    match value {
                        Value::String(text) => visit(text),
                        Value::Array(items) => {
                            items.iter().filter_map(Value::as_str).for_each(&mut *visit)
                        }
                        _ => {}
                    }
                }
                find_paths(value, visit);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| find_paths(item, visit)),
        _ => {}
    }
}

/// The filesystem path a request value names, if it names one that could
/// leave the workspace: absolute, home-relative or climbing with `..`.
fn path_value(value: &str, workspace: &Path) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() || value.contains("://") {
        return None;
    }
    if let Some(rest) = value.strip_prefix('~') {
        let home = dirs::home_dir()?;
        return Some(home.join(rest.trim_start_matches(['/', '\\'])));
    }
    let path = Path::new(value);
    if path.is_absolute()
        || value.starts_with('\\')
        || value.get(1..3).is_some_and(|s| s.starts_with(":"))
    {
        return Some(path.to_path_buf());
    }
    path.components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
        .then(|| workspace.join(path))
}

fn form_urlencoded_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let decode = |text: &str| {
                let text = text.replace('+', " ");
                urlencoding::decode(&text)
                    .map(|decoded| decoded.into_owned())
                    .unwrap_or(text)
            };
            (decode(key), decode(value))
        })
        .collect()
}

async fn serve_static(static_dir: &Path, request: Request) -> Response {
    let files = tower_http::services::ServeDir::new(static_dir).fallback(
        tower_http::services::ServeFile::new(static_dir.join("index.html")),
    );
    let path = request.uri().path().to_owned();
    let mut response = match files.oneshot(request).await {
        Ok(response) => response.map(Body::new),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if let Ok(value) = header::HeaderValue::from_str(server_mode::static_cache_control(&path)) {
        response.headers_mut().insert(header::CACHE_CONTROL, value);
    }
    response
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"error": message, "code": code}))).into_response()
}

fn user_failure(error: UserError) -> Response {
    let status = match &error {
        UserError::InvalidCredentials => StatusCode::UNAUTHORIZED,
        UserError::Disabled | UserError::RegistrationClosed => StatusCode::FORBIDDEN,
        UserError::UsernameTaken | UserError::LastAdmin => StatusCode::CONFLICT,
        UserError::NotFound => StatusCode::NOT_FOUND,
        UserError::Storage(inner) => {
            tracing::error!(module = "Accounts", "User store failed: {inner:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
        UserError::InvalidUsername | UserError::WeakPassword => StatusCode::BAD_REQUEST,
    };
    failure(status, error.code(), &error.to_string())
}

/// Password hashing takes tens of milliseconds of CPU; keep it off the
/// request threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, UserError> + Send + 'static,
) -> Result<T, UserError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| UserError::Storage(anyhow::anyhow!("{error}")))?
}

fn signed_in(host: &AccountsHost, token: &str, body: Value) -> Response {
    let cookie = server_mode::session_cookie(token, host.options.https);
    ([(header::SET_COOKIE, cookie)], Json(body)).into_response()
}

async fn status(State(host): State<Host>, headers: HeaderMap) -> Response {
    let identity = host.identify(&headers);
    let user = match &identity {
        Some(Identity::User(user)) => json!(user),
        _ => Value::Null,
    };
    Json(json!({
        "server_mode": true,
        "accounts": true,
        "authenticated": identity.is_some(),
        "owner": matches!(identity, Some(Identity::Owner)),
        "admin": identity.as_ref().is_some_and(Identity::is_admin),
        "user": user,
        "registration_open": host.users.registration_open().unwrap_or(false),
        "has_users": host.users.has_users().unwrap_or(true),
        "key_login": host.options.key_login,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

async fn register(State(host): State<Host>, Json(body): Json<Credentials>) -> Response {
    let users = host.users.clone();
    let result = blocking(move || {
        users.register(&body.username, &body.password)?;
        users.login(&body.username, &body.password)
    })
    .await;
    match result {
        Ok(login) => signed_in(
            &host,
            &login.token,
            json!({"user": login.user, "token": login.token, "expires_at": login.expires_at}),
        ),
        Err(error) => user_failure(error),
    }
}

#[derive(Deserialize)]
struct LoginBody {
    username: Option<String>,
    password: Option<String>,
    /// The server access key, for the owner.
    token: Option<String>,
}

async fn login(State(host): State<Host>, Json(body): Json<LoginBody>) -> Response {
    if let Some(key) = body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        if !host.options.key_login {
            return failure(
                StatusCode::FORBIDDEN,
                "key_login_disabled",
                "Signing in with the access key is turned off on this server; use your username and password",
            );
        }
        if !host.options.policy.accepts(key) {
            // Slow down guessing; keys are long random strings.
            tokio::time::sleep(Duration::from_millis(800)).await;
            return failure(
                StatusCode::UNAUTHORIZED,
                "invalid_key",
                "Invalid access key",
            );
        }
        return signed_in(&host, key, json!({"owner": true}));
    }
    let (Some(username), Some(password)) = (body.username, body.password) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "missing_credentials",
            "Enter a username and password",
        );
    };
    let users = host.users.clone();
    match blocking(move || users.login(&username, &password)).await {
        Ok(login) => signed_in(
            &host,
            &login.token,
            json!({"user": login.user, "token": login.token, "expires_at": login.expires_at}),
        ),
        Err(error) => {
            if matches!(error, UserError::InvalidCredentials) {
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
            user_failure(error)
        }
    }
}

async fn logout(State(host): State<Host>, headers: HeaderMap) -> Response {
    for credential in server_mode::request_credentials(&headers) {
        if is_session_token(&credential) {
            let _ = host.users.logout(&credential);
        }
    }
    let cookie = server_mode::clear_session_cookie(host.options.https);
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

#[derive(Deserialize)]
struct PasswordChange {
    current: String,
    new: String,
}

async fn change_password(
    State(host): State<Host>,
    headers: HeaderMap,
    Json(body): Json<PasswordChange>,
) -> Response {
    let Some(Identity::User(user)) = host.identify(&headers) else {
        return failure(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Sign in with your account to change its password",
        );
    };
    let users = host.users.clone();
    let username = user.username.clone();
    let account = user.id.clone();
    let result = blocking(move || {
        users.change_password(&user.id, &body.current, &body.new)?;
        users.login(&username, &body.new)
    })
    .await;
    if result.is_ok() {
        host.revoke_mcp(&account);
    }
    match result {
        // Changing the password ends every login, so sign this browser in again.
        Ok(login) => signed_in(
            &host,
            &login.token,
            json!({"ok": true, "token": login.token}),
        ),
        Err(error) => user_failure(error),
    }
}

fn require_admin(host: &AccountsHost, headers: &HeaderMap) -> Result<Identity, Response> {
    match host.identify(headers) {
        Some(identity) if identity.is_admin() => Ok(identity),
        Some(_) => Err(failure(
            StatusCode::FORBIDDEN,
            "admin_required",
            "Only administrators can manage accounts",
        )),
        None => Err(failure(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Sign in to continue",
        )),
    }
}

async fn list_users(State(host): State<Host>, headers: HeaderMap) -> Response {
    if let Err(response) = require_admin(&host, &headers) {
        return response;
    }
    match host.users.list() {
        Ok(users) => Json(json!({"users": users})).into_response(),
        Err(error) => user_failure(error),
    }
}

#[derive(Deserialize)]
struct NewUser {
    username: String,
    password: String,
    #[serde(default)]
    admin: bool,
}

async fn create_user(
    State(host): State<Host>,
    headers: HeaderMap,
    Json(body): Json<NewUser>,
) -> Response {
    if let Err(response) = require_admin(&host, &headers) {
        return response;
    }
    let users = host.users.clone();
    let role = if body.admin {
        Role::Admin
    } else {
        Role::Member
    };
    match blocking(move || users.create_user(&body.username, &body.password, role)).await {
        Ok(user) => (StatusCode::CREATED, Json(json!({"user": user}))).into_response(),
        Err(error) => user_failure(error),
    }
}

#[derive(Deserialize)]
struct UserUpdate {
    disabled: Option<bool>,
    admin: Option<bool>,
    password: Option<String>,
}

async fn update_user(
    State(host): State<Host>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<UserUpdate>,
) -> Response {
    if let Err(response) = require_admin(&host, &headers) {
        return response;
    }
    let users = host.users.clone();
    let ends_access = body.password.is_some() || body.disabled == Some(true);
    let account = id.clone();
    let result = blocking(move || {
        if let Some(password) = body.password.as_deref() {
            users.set_password(&id, password)?;
        }
        if let Some(admin) = body.admin {
            users.set_role(&id, if admin { Role::Admin } else { Role::Member })?;
        }
        if let Some(disabled) = body.disabled {
            users.set_disabled(&id, disabled)?;
        }
        users.get(&id)
    })
    .await;
    if ends_access && result.is_ok() {
        host.revoke_mcp(&account);
    }
    match result {
        Ok(user) => Json(json!({"user": user})).into_response(),
        Err(error) => user_failure(error),
    }
}

async fn admin_settings(State(host): State<Host>, headers: HeaderMap) -> Response {
    if let Err(response) = require_admin(&host, &headers) {
        return response;
    }
    Json(json!({"registration_open": host.users.registration_open().unwrap_or(false)}))
        .into_response()
}

#[derive(Deserialize)]
struct SettingsUpdate {
    registration_open: bool,
}

async fn update_admin_settings(
    State(host): State<Host>,
    headers: HeaderMap,
    Json(body): Json<SettingsUpdate>,
) -> Response {
    if let Err(response) = require_admin(&host, &headers) {
        return response;
    }
    match host.users.set_registration_open(body.registration_open) {
        Ok(()) => Json(json!({"registration_open": body.registration_open})).into_response(),
        Err(error) => user_failure(error),
    }
}
