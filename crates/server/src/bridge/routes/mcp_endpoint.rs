//! Remote MCP endpoint for `dc-server --enable-mcp-server`.
//!
//! `/api/mcp/{mode}/gemini` speaks MCP over Streamable HTTP (JSON responses only) and
//! accepts only OAuth access tokens issued here, bound to that mode. The OAuth
//! 2.1 authorization-code flow with PKCE signs in with the server access token
//! on the consent page. HTTPS is terminated in front of this server (for
//! example by a Cloudflare tunnel); the public URL comes from the forwarding
//! headers or `--mcp-public-url`.

use super::super::server_mode::AccessPolicy;
use super::super::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Form, Json, Router,
};
use deepseek_code_core::db::session_store::Projects;
use deepseek_code_core::mcp::server::oauth::{AuthorizationRequest, OAuthStore};
use deepseek_code_core::mcp::server::session::{McpSession, ServerConfig, SessionOptions};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

const SESSION_HEADER: &str = "mcp-session-id";
/// Path segments under `/api/mcp/` that are not modes.
pub const RESERVED: &[&str] = &["servers", "oauth"];
/// The client segment after the mode: the endpoint is shaped for Gemini's
/// Developer Mode (a session per tool call, the portable schema subset).
pub const CLIENT: &str = "gemini";

/// The MCP endpoint path of one mode.
pub fn endpoint_path(mode: &str) -> String {
    format!("/api/mcp/{mode}/{CLIENT}")
}

/// Sessions idle this long are dropped. Clients that open a session per
/// prompt (Gemini) never close the old ones; the per-client state survives.
const SESSION_IDLE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

struct LiveSession {
    session: Arc<McpSession>,
    last_used: std::time::Instant,
}

/// Set by a multi-user server's host after it signed the caller in: the
/// account the request belongs to (`None` for the server owner). Clients
/// cannot set request extensions, so its presence is the proof.
#[derive(Clone, Debug)]
pub struct VerifiedAccount {
    pub account: Option<String>,
    /// Shown on the consent page so people see whose tools a client gets.
    pub name: String,
}

pub struct McpEndpoint {
    pub(crate) oauth: OAuthStore,
    /// Where the server's one OAuth client lives: the server's data directory,
    /// also on a multi-user server where requests run in account directories.
    client_dir: std::path::PathBuf,
    sessions: Mutex<HashMap<String, LiveSession>>,
    hosts: Arc<deepseek_code_core::mcp::server::session::HostCache>,
    public_url: Option<String>,
    policy: Arc<AccessPolicy>,
}

impl McpEndpoint {
    pub fn new(
        data_dir: &std::path::Path,
        public_url: Option<String>,
        policy: Arc<AccessPolicy>,
    ) -> Self {
        Self {
            oauth: OAuthStore::new(data_dir.to_path_buf()),
            client_dir: data_dir.to_path_buf(),
            sessions: Mutex::default(),
            hosts: Arc::default(),
            public_url: public_url.map(|url| url.trim_end_matches('/').to_owned()),
            policy,
        }
    }

    /// The URL clients use to reach this server.
    fn base_url(&self, headers: &HeaderMap) -> String {
        if let Some(url) = &self.public_url {
            return url.clone();
        }
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let proto = header("x-forwarded-proto")
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .unwrap_or("http");
        let host = header("x-forwarded-host")
            .or_else(|| header(header::HOST.as_str()))
            .unwrap_or("localhost");
        format!("{proto}://{host}")
    }
}

/// Whether `path` is one of this endpoint's unauthenticated paths (the MCP
/// endpoint itself checks its own OAuth bearer token).
pub fn is_public(path: &str) -> bool {
    if path.starts_with("/.well-known/oauth-protected-resource")
        || path == "/.well-known/oauth-authorization-server"
        || path == "/.well-known/openid-configuration"
        || path == "/api/mcp/oauth/authorize"
        || path == "/api/mcp/oauth/token"
    {
        return true;
    }
    match path
        .strip_prefix("/api/mcp/")
        .and_then(|rest| rest.strip_suffix(&format!("/{CLIENT}")))
    {
        Some(mode) => !mode.is_empty() && !mode.contains('/') && !RESERVED.contains(&mode),
        None => false,
    }
}

pub fn routes(endpoint: Arc<McpEndpoint>) -> Router<AppState> {
    let resource = endpoint.clone();
    let resource_for_mode = endpoint.clone();
    let metadata = endpoint.clone();
    let metadata_oidc = endpoint.clone();
    let consent = endpoint.clone();
    let approve = endpoint.clone();
    let token = endpoint.clone();
    let post_mcp = endpoint.clone();
    let delete_mcp = endpoint;
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(move |headers: HeaderMap| async move { protected_resource(&resource, &headers, None) }),
        )
        .route(
            "/.well-known/oauth-protected-resource/api/mcp/{mode}/gemini",
            get(move |Path(mode): Path<String>, headers: HeaderMap| async move {
                protected_resource(&resource_for_mode, &headers, Some(&mode))
            }),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(move |headers: HeaderMap| async move { authorization_server(&metadata, &headers) }),
        )
        .route(
            "/.well-known/openid-configuration",
            get(move |headers: HeaderMap| async move { authorization_server(&metadata_oidc, &headers) }),
        )
        .route(
            "/api/mcp/oauth/authorize",
            get(move |State(state): State<AppState>, verified: Option<axum::Extension<VerifiedAccount>>, headers: HeaderMap, Query(query): Query<AuthorizeQuery>| async move {
                let mode = requested_mode(&query);
                let response = consent_page(&consent, &state, verified.map(|v| v.0), &headers, query).await;
                tracing::info!(module = "McpEndpoint", mode, status = response.status().as_u16(), "OAuth consent page");
                response
            })
            .post(move |State(state): State<AppState>, verified: Option<axum::Extension<VerifiedAccount>>, headers: HeaderMap, Form(form): Form<AuthorizeForm>| async move {
                let (mode, decision) = (form.mode.clone(), form.decision.clone());
                let response = authorize(&approve, &state, verified.map(|v| v.0), &headers, form).await;
                tracing::info!(module = "McpEndpoint", mode, decision, status = response.status().as_u16(), "OAuth authorization");
                response
            }),
        )
        .route(
            "/api/mcp/oauth/token",
            post(move |headers: HeaderMap, Form(form): Form<TokenForm>| async move {
                let grant_type = form.grant_type.clone();
                let response = token_endpoint(&token, &headers, form).await;
                tracing::info!(module = "McpEndpoint", grant_type, status = response.status().as_u16(), "OAuth token request");
                response
            }),
        )
        .route(
            "/api/mcp/{mode}/gemini",
            post(move |Path(mode): Path<String>, State(state): State<AppState>, verified: Option<axum::Extension<VerifiedAccount>>, headers: HeaderMap, body: axum::body::Bytes| async move {
                mcp_post(&post_mcp, &state, &mode, verified.map(|v| v.0), &headers, &body).await
            })
            .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
            .delete(move |Path(_mode): Path<String>, headers: HeaderMap| async move {
                if let Some(id) = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()) {
                    delete_mcp.sessions.lock().await.remove(id);
                }
                StatusCode::NO_CONTENT
            }),
        )
        .layer(axum::middleware::from_fn(access_log))
}

/// Every request to the endpoint's routes, including ones rejected before a
/// handler runs (a form that does not parse), with its status.
async fn access_log(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_owned();
    let response = next.run(request).await;
    tracing::info!(
        module = "McpEndpoint",
        %method,
        path,
        content_type,
        status = response.status().as_u16(),
        "HTTP"
    );
    response
}

fn protected_resource(
    endpoint: &McpEndpoint,
    headers: &HeaderMap,
    mode: Option<&str>,
) -> Json<Value> {
    let base = endpoint.base_url(headers);
    let resource = match mode {
        Some(mode) => format!("{base}{}", endpoint_path(mode)),
        None => format!("{base}/api/mcp"),
    };
    Json(json!({
        "resource": resource,
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
    }))
}

fn authorization_server(endpoint: &McpEndpoint, headers: &HeaderMap) -> Json<Value> {
    let base = endpoint.base_url(headers);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/api/mcp/oauth/authorize"),
        "token_endpoint": format!("{base}/api/mcp/oauth/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic"],
    }))
}

#[derive(Deserialize, Default)]
struct AuthorizeQuery {
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Deserialize)]
struct AuthorizeForm {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    code_challenge_method: String,
    #[serde(default)]
    state: Option<String>,
    mode: String,
    #[serde(default)]
    workspace: String,
    #[serde(default)]
    access_token: String,
    decision: String,
}

/// The mode a request asks for: the segment before `/gemini` in the
/// `resource` URL, a `mode:<id>` scope, or the default mode.
fn requested_mode(query: &AuthorizeQuery) -> String {
    if let Some(mode) = query
        .resource
        .as_deref()
        .and_then(|resource| resource.split_once("/api/mcp/"))
        .and_then(|(_, rest)| {
            rest.trim_end_matches('/')
                .strip_suffix(&format!("/{CLIENT}"))
        })
        .filter(|mode| !mode.is_empty() && !mode.contains('/'))
    {
        return mode.to_owned();
    }
    if let Some(mode) = query.scope.as_deref().and_then(|scope| {
        scope
            .split_whitespace()
            .find_map(|item| item.strip_prefix("mode:"))
    }) {
        return mode.to_owned();
    }
    deepseek_code_core::modes::DEFAULT_MODE_ID.to_owned()
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub(crate) fn bad_request(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Html(page(
            "Authorization failed",
            &format!("<p>{}</p>", escape(message)),
        )),
    )
        .into_response()
}

pub(crate) fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{}</title>\
         <style>body{{font-family:system-ui,sans-serif;max-width:560px;margin:40px auto;padding:0 16px;color:#222;background:#fff}}\
         label{{display:block;margin:14px 0 4px;font-weight:600}}input,select{{width:100%;padding:8px;box-sizing:border-box;font-size:15px}}\
         code{{word-break:break-all}}.row{{display:flex;gap:12px;margin-top:20px}}button{{flex:1;padding:10px;font-size:15px}}\
         @media (prefers-color-scheme:dark){{body{{color:#ddd;background:#181818}}input,select{{background:#222;color:#ddd;border:1px solid #444}}}}</style>\
         </head><body><h2>{}</h2>{}</body></html>",
        escape(title),
        escape(title),
        body
    )
}

async fn consent_page(
    endpoint: &McpEndpoint,
    state: &AppState,
    verified: Option<VerifiedAccount>,
    headers: &HeaderMap,
    query: AuthorizeQuery,
) -> Response {
    if query.response_type != "code" {
        return bad_request("response_type must be code");
    }
    if query.code_challenge.is_empty() || query.code_challenge_method != "S256" {
        return bad_request("PKCE with code_challenge_method=S256 is required");
    }
    if reqwest::Url::parse(&query.redirect_uri).is_err() {
        return bad_request("redirect_uri is not a valid URL");
    }
    let client =
        match deepseek_code_core::mcp::server::oauth::load_or_create_client(&endpoint.client_dir) {
            Ok(client) => client,
            Err(error) => return bad_request(&format!("{error:#}")),
        };
    if client.client_id != query.client_id {
        return bad_request(
            "Unknown client_id. Use the Client ID printed by dc-server --print-mcp-client.",
        );
    }
    let mode = requested_mode(&query);
    if deepseek_code_core::modes::load(&state.data_dir)
        .get(&mode)
        .is_none()
    {
        return bad_request(&format!("Unknown mode: {mode}"));
    }
    let signed_in = verified.is_some() || endpoint.policy.authenticated(headers);
    let db = state.db_manager.clone();
    let projects = tokio::task::spawn_blocking(move || db.projects())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let config = ServerConfig::load(&state.data_dir).unwrap_or_default();
    let mut options = String::new();
    for project in projects.iter().filter(|project| !project.is_archived) {
        for folder in project.folders.iter().filter(|folder| folder.trusted) {
            options.push_str(&format!(
                "<option value=\"{}\">{} — {}</option>",
                escape(&folder.path),
                escape(&project.name),
                escape(&folder.path)
            ));
        }
    }
    for root in config.roots() {
        let root = root.to_string_lossy();
        options.push_str(&format!(
            "<option value=\"{}\">{}</option>",
            escape(&root),
            escape(&root)
        ));
    }
    let hidden = |name: &str, value: &str| {
        format!(
            "<input type=\"hidden\" name=\"{name}\" value=\"{}\">",
            escape(value)
        )
    };
    let token_field = if signed_in {
        String::new()
    } else {
        "<label for=\"t\">Server access token</label><input id=\"t\" name=\"access_token\" type=\"password\" autocomplete=\"current-password\" required>\
         <p><small>Shown by <code>dc-server --print-token</code>.</small></p>"
            .to_owned()
    };
    let body = format!(
        "{who}<p>Return address: <code>{redirect}</code></p><p>Mode: <code>{mode}</code></p>\
         <form method=\"post\">{h1}{h2}{h3}{h4}{h5}{h6}\
         <label for=\"w\">Starting workspace</label><select id=\"w\" name=\"workspace\">{options}</select>\
         {token_field}<div class=\"row\"><button name=\"decision\" value=\"deny\">Deny</button>\
         <button name=\"decision\" value=\"allow\">Allow</button></div></form>",
        who = match &verified {
            Some(VerifiedAccount { account: Some(_), name }) => format!(
                "<p>An MCP client asks to run DeepSeek Code tools in your account <strong>{}</strong> on this server.</p>",
                escape(name)
            ),
            _ => "<p>An MCP client asks to run DeepSeek Code tools on this computer.</p>".to_owned(),
        },
        redirect = escape(&query.redirect_uri),
        mode = escape(&mode),
        h1 = hidden("client_id", &query.client_id),
        h2 = hidden("redirect_uri", &query.redirect_uri),
        h3 = hidden("code_challenge", &query.code_challenge),
        h4 = hidden("code_challenge_method", &query.code_challenge_method),
        h5 = hidden("state", query.state.as_deref().unwrap_or_default()),
        h6 = hidden("mode", &mode),
    );
    let mut response = Html(page("Connect DeepSeek Code", &body)).into_response();
    // The consent page must not be framed by another site.
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}

fn redirect_with(redirect_uri: &str, params: &[(&str, &str)]) -> Response {
    let Ok(mut url) = reqwest::Url::parse(redirect_uri) else {
        return bad_request("redirect_uri is not a valid URL");
    };
    {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in params {
            pairs.append_pair(name, value);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

async fn authorize(
    endpoint: &McpEndpoint,
    state: &AppState,
    verified: Option<VerifiedAccount>,
    headers: &HeaderMap,
    form: AuthorizeForm,
) -> Response {
    let state_param = form.state.clone().unwrap_or_default();
    let with_state = |mut params: Vec<(&'static str, String)>| {
        if !state_param.is_empty() {
            params.push(("state", state_param.clone()));
        }
        params
    };
    if form.decision != "allow" {
        let params = with_state(vec![("error", "access_denied".to_owned())]);
        let borrowed: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        return redirect_with(&form.redirect_uri, &borrowed);
    }
    let signed_in = verified.is_some()
        || endpoint.policy.authenticated(headers)
        || endpoint.policy.accepts(form.access_token.trim());
    if !signed_in {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        return (
            StatusCode::UNAUTHORIZED,
            Html(page(
                "Authorization failed",
                "<p>Invalid access token. Go back and try again.</p>",
            )),
        )
            .into_response();
    }
    if deepseek_code_core::modes::load(&state.data_dir)
        .get(&form.mode)
        .is_none()
    {
        return bad_request(&format!("Unknown mode: {}", form.mode));
    }
    let mut workspace = form.workspace.trim().to_owned();
    if let Some(own) = deepseek_code_core::runtime::confined_workspace() {
        if workspace.is_empty() {
            workspace = own.to_string_lossy().into_owned();
        } else if !std::path::Path::new(&workspace).is_absolute()
            || !deepseek_code_core::runtime::account_allows(std::path::Path::new(&workspace))
        {
            return (
                StatusCode::FORBIDDEN,
                Html(page(
                    "Authorization failed",
                    &format!(
                        "<p>{} is outside your workspace. Pick a folder in {}.</p>",
                        escape(&workspace),
                        escape(&own.to_string_lossy())
                    ),
                )),
            )
                .into_response();
        }
    }
    let workspace = workspace.as_str();
    let request = AuthorizationRequest {
        client_id: form.client_id,
        redirect_uri: form.redirect_uri.clone(),
        code_challenge: form.code_challenge,
        code_challenge_method: form.code_challenge_method,
        mode: form.mode,
        workspace: (!workspace.is_empty()).then(|| workspace.to_owned()),
        account: verified.and_then(|verified| verified.account),
    };
    match endpoint.oauth.issue_code(request) {
        Ok(code) => {
            let params = with_state(vec![("code", code)]);
            let borrowed: Vec<(&str, &str)> =
                params.iter().map(|(k, v)| (*k, v.as_str())).collect();
            redirect_with(&form.redirect_uri, &borrowed)
        }
        Err(error) => bad_request(&format!("{error:#}")),
    }
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    code_verifier: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
}

/// `client_secret_basic` credentials, if present.
fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    use base64::Engine;
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let encoded = value.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (id, secret) = text.split_once(':')?;
    let unescape = |s: &str| {
        reqwest::Url::parse(&format!("http://x/?v={s}"))
            .ok()
            .and_then(|url| url.query_pairs().next().map(|(_, v)| v.into_owned()))
            .unwrap_or_else(|| s.to_owned())
    };
    Some((unescape(id), unescape(secret)))
}

fn oauth_error(status: StatusCode, error: &str) -> Response {
    let mut response = (status, Json(json!({"error": error}))).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn token_endpoint(endpoint: &McpEndpoint, headers: &HeaderMap, form: TokenForm) -> Response {
    let (client_id, client_secret) =
        basic_credentials(headers).unwrap_or((form.client_id.clone(), form.client_secret.clone()));
    let result = match form.grant_type.as_str() {
        "authorization_code" => endpoint.oauth.exchange_code(
            &client_id,
            &client_secret,
            &form.code,
            &form.redirect_uri,
            &form.code_verifier,
        ),
        "refresh_token" => endpoint
            .oauth
            .refresh(&client_id, &client_secret, &form.refresh_token),
        _ => return oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type"),
    };
    match result {
        Ok(tokens) => {
            let mut response = Json(json!({
                "access_token": tokens.access_token,
                "token_type": "Bearer",
                "expires_in": tokens.expires_in,
                "refresh_token": tokens.refresh_token,
            }))
            .into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(error) => {
            let code = error.to_string();
            let status = if code == "invalid_client" {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::BAD_REQUEST
            };
            let code = if matches!(
                code.as_str(),
                "invalid_client" | "invalid_grant" | "invalid_request"
            ) {
                code
            } else {
                "invalid_request".to_owned()
            };
            oauth_error(status, &code)
        }
    }
}

fn unauthorized(endpoint: &McpEndpoint, headers: &HeaderMap, mode: &str) -> Response {
    let metadata = format!(
        "{}/.well-known/oauth-protected-resource{}",
        endpoint.base_url(headers),
        endpoint_path(mode)
    );
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error": "invalid_token"})),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&format!("Bearer resource_metadata=\"{metadata}\"")) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

/// One line per MCP request: the JSON-RPC methods (and tool names) it carried
/// and the HTTP status it got, so a client's failures can be traced.
async fn mcp_post(
    endpoint: &McpEndpoint,
    state: &AppState,
    mode: &str,
    verified: Option<VerifiedAccount>,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let summary = serde_json::from_slice::<Value>(body)
        .map(|message| {
            let items = match message {
                Value::Array(items) => items,
                other => vec![other],
            };
            items
                .iter()
                .map(|item| match item["params"]["name"].as_str() {
                    Some(name) if item["method"] == "tools/call" => format!("tools/call:{name}"),
                    _ => item["method"].as_str().unwrap_or("response").to_owned(),
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_else(|_| "unparsable".to_owned());
    let response = handle_mcp_post(endpoint, state, mode, verified, headers, body).await;
    tracing::info!(
        module = "McpEndpoint",
        mode,
        methods = %summary,
        session = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("-"),
        status = response.status().as_u16(),
        "MCP request"
    );
    response
}

async fn handle_mcp_post(
    endpoint: &McpEndpoint,
    state: &AppState,
    mode: &str,
    verified: Option<VerifiedAccount>,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    // The scheme is case-insensitive (RFC 9110).
    let token = authorization
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.trim());
    // On a multi-user server the host routed the request by its grant; a grant
    // of another account never runs in this one.
    let grant = token
        .and_then(|token| endpoint.oauth.validate_access(token))
        .filter(|grant| verified.as_ref().is_none_or(|v| v.account == grant.account));
    let Some(grant) = grant else {
        let reason = match (authorization, token) {
            (None, _) => "no Authorization header",
            (Some(_), None) => "not a bearer token",
            (Some(_), Some(_)) => "unknown or expired token",
        };
        tracing::info!(
            module = "McpEndpoint",
            mode,
            reason,
            "MCP request unauthorized"
        );
        return unauthorized(endpoint, headers, mode);
    };
    if grant.mode != mode {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": format!("This token is for mode {}", grant.mode)})),
        )
            .into_response();
    }
    let message: Value = match serde_json::from_slice(body) {
        Ok(message) => message,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}))).into_response();
        }
    };
    let messages: Vec<Value> = match &message {
        Value::Array(items) => items.clone(),
        _ => vec![message.clone()],
    };
    let initializing = messages.iter().any(|m| m["method"] == "initialize");
    let requested = headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let existing = match &requested {
        Some(id) => endpoint.sessions.lock().await.get_mut(id).map(|live| {
            live.last_used = std::time::Instant::now();
            live.session.clone()
        }),
        None => None,
    };
    let session = match (existing, &requested, initializing) {
        (Some(session), _, _) if session.mode() == mode => session,
        (Some(_), _, _) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Unknown MCP session"})),
            )
                .into_response()
        }
        // A valid token with a session this server no longer has (restart,
        // idle eviction) gets that session back: the client's state is kept
        // per grant. Answering 404 instead strands Gemini, which re-initializes
        // without its token and gives up.
        (None, Some(id), _) if valid_session_id(id) => {
            match open_session(endpoint, state, mode, &grant, Some(id.clone())).await {
                Ok(session) => session,
                Err(response) => return response,
            }
        }
        (None, Some(_), _) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Unknown MCP session"})),
            )
                .into_response()
        }
        (None, None, true) => match open_session(endpoint, state, mode, &grant, None).await {
            Ok(session) => session,
            Err(response) => return response,
        },
        (None, None, false) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Missing Mcp-Session-Id; send initialize first"})),
            )
                .into_response();
        }
    };
    let mut replies = Vec::new();
    for message in messages {
        let tool = (message["method"] == "tools/call")
            .then(|| message["params"]["name"].as_str().unwrap_or("").to_owned());
        if let Some(reply) = session.handle(message).await {
            if let Some(tool) =
                tool.filter(|_| reply["result"]["isError"] == true || reply.get("error").is_some())
            {
                let text = reply["result"]["content"][0]["text"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| reply["error"].to_string());
                tracing::info!(module = "McpEndpoint", tool, error = %text.chars().take(300).collect::<String>(), "MCP tool call failed");
            }
            replies.push(reply);
        }
    }
    let mut response = if replies.is_empty() {
        StatusCode::ACCEPTED.into_response()
    } else if message.is_array() {
        Json(Value::Array(replies)).into_response()
    } else {
        Json(replies.remove(0)).into_response()
    };
    if let Ok(value) = HeaderValue::from_str(session.id()) {
        response.headers_mut().insert(SESSION_HEADER, value);
    }
    response
}

/// Session ids this server issues are UUIDs; one adopted from a client must
/// look the same.
fn valid_session_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok()
}

/// Opens a session for `grant` in `mode`, under `id` when it resumes one.
async fn open_session(
    endpoint: &McpEndpoint,
    state: &AppState,
    mode: &str,
    grant: &deepseek_code_core::mcp::server::oauth::Grant,
    id: Option<String>,
) -> Result<Arc<McpSession>, Response> {
    let error = |status: StatusCode, message: String| {
        (status, Json(json!({"error": message}))).into_response()
    };
    let Some(mode_config) = deepseek_code_core::modes::load(&state.data_dir)
        .get(mode)
        .cloned()
    else {
        return Err(error(
            StatusCode::NOT_FOUND,
            format!("Unknown mode: {mode}"),
        ));
    };
    let config = ServerConfig::load(&state.data_dir)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let options = SessionOptions {
        data_dir: state.data_dir.as_ref().clone(),
        stores: state.db_manager.clone(),
        mode: mode_config,
        config,
        workspace: grant.workspace.clone().map(Into::into),
        client: (!grant.id.is_empty()).then(|| grant.id.clone()),
        id,
        hosts: Some(endpoint.hosts.clone()),
    };
    let session = tokio::task::spawn_blocking(move || McpSession::open(options))
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let session = Arc::new(session);
    let now = std::time::Instant::now();
    let mut sessions = endpoint.sessions.lock().await;
    sessions.retain(|_, live| now.duration_since(live.last_used) < SESSION_IDLE);
    sessions.insert(
        session.id().to_owned(),
        LiveSession {
            session: session.clone(),
            last_used: now,
        },
    );
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_paths_cover_oauth_and_modes_but_not_server_management() {
        for path in [
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-protected-resource/api/mcp/code/gemini",
            "/.well-known/oauth-authorization-server",
            "/api/mcp/oauth/authorize",
            "/api/mcp/oauth/token",
            "/api/mcp/code/gemini",
        ] {
            assert!(is_public(path), "{path}");
        }
        for path in [
            "/api/mcp/servers",
            "/api/mcp/servers/x/tools",
            "/api/mcp/oauth",
            "/api/mcp/",
            "/api/mcp/code/extra",
            "/api/mcp/code",
            "/api/mcp/servers/gemini",
            "/api/mcp/oauth/gemini",
            "/api/mcp/a/b/gemini",
            "/api/conversations",
        ] {
            assert!(!is_public(path), "{path}");
        }
    }

    #[test]
    fn the_mode_comes_from_resource_then_scope_then_default() {
        let query = |resource: Option<&str>, scope: Option<&str>| AuthorizeQuery {
            resource: resource.map(str::to_owned),
            scope: scope.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(
            requested_mode(&query(Some("https://h/api/mcp/pi/gemini"), None)),
            "pi"
        );
        assert_eq!(
            requested_mode(&query(Some("https://h/api/mcp/pi/gemini/"), None)),
            "pi"
        );
        assert_eq!(
            requested_mode(&query(None, Some("openid mode:bash"))),
            "bash"
        );
        assert_eq!(requested_mode(&query(None, None)), "code");
    }
}
