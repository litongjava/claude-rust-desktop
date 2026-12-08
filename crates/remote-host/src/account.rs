//! DeepSeek Platform PKCE browser sign-in (`account/*` RPCs + `/oauth/callback`).
//!
//! Protocol matches `@deepseek-ai/dsh-deepseek-account-platform` and
//! `@deepseek-ai/dsh-api-account-controller`:
//! - `POST https://platform.deepseek.com/auth-api/v0/dsh/auth_init`
//! - `GET  http://127.0.0.1:<port>/oauth/callback?code=...&state=...`
//! - `POST https://platform.deepseek.com/auth-api/v0/dsh/auth_exchange`
//! - `POST https://platform.deepseek.com/auth-api/v0/dsh/auth_cancel`
//! - `GET  https://platform.deepseek.com/auth-api/v0/users/current`
//! - `GET  https://platform.deepseek.com/api/v0/users/get_user_summary`
//! - `POST https://platform.deepseek.com/auth-api/v0/users/logout`

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use deepseek_code_core::native_engine::provider_manager::{ApiFormat, ModelConfig, Provider};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, Mutex};
use uuid::Uuid;

use crate::state::{AppState, SelectedModel};

const PLATFORM_ORIGIN: &str = "https://platform.deepseek.com";
const DEEPSEEK_API_BASE: &str = "https://api.deepseek.com";
pub const DEEPSEEK_ACCOUNT_PROVIDER_ID: &str = "deepseek-account";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const ATTEMPT_TIMEOUT_MS: i64 = 600_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredAccount {
    version: u32,
    token: Option<String>,
    issuer: String,
    device_id: String,
}

#[derive(Clone, Debug)]
struct ActiveAttempt {
    id: String,
    phase: String,
    authorize_url: Option<String>,
    expires_at: Option<i64>,
    error_code: Option<String>,
    // Internal PKCE state
    state: String,
    verifier: String,
    redirect_uri: String,
    locale: String,
    login_source: String,
    authorize_id: Option<String>,
    callback_used: bool,
    cancelled: bool,
}

impl ActiveAttempt {
    fn is_active(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "initializing" | "waiting-browser" | "exchanging" | "committing"
        )
    }

    fn view_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("phase".into(), json!(self.phase));
        if let Some(u) = &self.authorize_url {
            if self.phase == "waiting-browser" {
                obj.insert("authorizeUrl".into(), json!(u));
            }
        }
        if let Some(exp) = self.expires_at {
            obj.insert("expiresAt".into(), json!(exp));
        }
        if let Some(code) = &self.error_code {
            obj.insert("errorCode".into(), json!(code));
        }
        Value::Object(obj)
    }
}

pub struct AccountService {
    store_path: PathBuf,
    http: reqwest::Client,
    inner: Mutex<AccountInner>,
    tx: broadcast::Sender<Value>,
}

struct AccountInner {
    stored: StoredAccount,
    attempt: Option<ActiveAttempt>,
    initial_profile: Option<(String, Value)>,
    last_profile: Option<Value>,
}

impl AccountService {
    pub fn new(state_dir: PathBuf) -> Arc<Self> {
        let _ = std::fs::create_dir_all(&state_dir);
        let store_path = state_dir.join("deepseek_account.json");
        let stored = load_stored(&store_path);
        let (tx, _) = broadcast::channel(64);
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build reqwest client");
        Arc::new(Self {
            store_path,
            http,
            inner: Mutex::new(AccountInner {
                stored,
                attempt: None,
                initial_profile: None,
                last_profile: None,
            }),
            tx,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.tx.subscribe()
    }

    pub async fn get_state(&self) -> Value {
        let inner = self.inner.lock().await;
        build_view(&inner)
    }

    pub async fn current_token(&self) -> Option<String> {
        let inner = self.inner.lock().await;
        inner.stored.token.clone()
    }

    fn notify(&self, inner: &AccountInner) {
        let _ = self.tx.send(build_view(inner));
    }

    pub async fn start_sign_in(
        self: &Arc<Self>,
        locale_raw: &str,
        callback_origin_raw: &str,
        login_source_raw: &str,
    ) -> Result<Value, String> {
        let origin = validate_loopback_origin(callback_origin_raw)?;
        let login_source = if login_source_raw == "desktop" {
            "desktop"
        } else {
            "web"
        }
        .to_string();
        let locale = if locale_raw.to_ascii_lowercase().starts_with("zh") {
            "zh_CN"
        } else {
            "en_US"
        }
        .to_string();

        let (attempt_id, state_param, verifier, challenge, redirect_uri, view) = {
            let mut inner = self.inner.lock().await;
            if let Some(existing) = &inner.attempt {
                if existing.is_active() {
                    return Ok(build_view(&inner));
                }
            }
            let verifier = random_base64url_32();
            let state_param = random_base64url_32();
            let mut hasher = Sha256::new();
            hasher.update(verifier.as_bytes());
            let challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());
            let redirect_uri = format!("{origin}/oauth/callback");
            let attempt_id = Uuid::new_v4().to_string();
            let attempt = ActiveAttempt {
                id: attempt_id.clone(),
                phase: "initializing".into(),
                authorize_url: None,
                expires_at: None,
                error_code: None,
                state: state_param.clone(),
                verifier: verifier.clone(),
                redirect_uri: redirect_uri.clone(),
                locale: locale.clone(),
                login_source: login_source.clone(),
                authorize_id: None,
                callback_used: false,
                cancelled: false,
            };
            inner.attempt = Some(attempt);
            let view = build_view(&inner);
            self.notify(&inner);
            (
                attempt_id,
                state_param,
                verifier,
                challenge,
                redirect_uri,
                view,
            )
        };

        // Run auth_init asynchronously so startSignIn returns immediately with phase=initializing
        // and watch() streams waiting-browser with authorizeUrl.
        let svc = Arc::clone(self);
        tokio::spawn(async move {
            let body = json!({
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": state_param,
                "redirect_uri": redirect_uri,
                "locale": locale,
                "login_source": login_source,
            });
            match svc.platform_post("/auth-api/v0/dsh/auth_init", body, None).await {
                Ok(biz_data) => {
                    let authorize_url = biz_data
                        .get("authorize_url")
                        .and_then(Value::as_str)
                        .map(String::from);
                    let authorize_id = biz_data
                        .get("authorize_id")
                        .and_then(Value::as_str)
                        .map(String::from);
                    let expires_in = biz_data
                        .get("expires_in")
                        .and_then(Value::as_f64)
                        .unwrap_or(600.0);

                    let mut inner = svc.inner.lock().await;
                    let Some(att) = inner.attempt.as_mut() else {
                        return;
                    };
                    if att.id != attempt_id || att.cancelled {
                        if let Some(aid) = authorize_id {
                            let svc2 = Arc::clone(&svc);
                            tokio::spawn(async move {
                                let _ = svc2
                                    .platform_post(
                                        "/auth-api/v0/dsh/auth_cancel",
                                        json!({ "authorize_id": aid, "code_verifier": verifier }),
                                        None,
                                    )
                                    .await;
                            });
                        }
                        return;
                    }
                    let Some(url) = authorize_url.filter(|u| {
                        u.starts_with(&format!("{PLATFORM_ORIGIN}/dsh/authorize"))
                    }) else {
                        att.phase = "failed".into();
                        att.error_code = Some("protocol".into());
                        svc.notify(&inner);
                        return;
                    };
                    let now = now_ms();
                    let expires_at = (now + (expires_in * 1000.0) as i64).min(now + ATTEMPT_TIMEOUT_MS);
                    att.authorize_id = authorize_id;
                    att.authorize_url = Some(url);
                    att.expires_at = Some(expires_at);
                    att.phase = "waiting-browser".into();
                    svc.notify(&inner);
                }
                Err(code) => {
                    tracing::warn!("[deepseek-account] auth_init failed: {code}");
                    let mut inner = svc.inner.lock().await;
                    if let Some(att) = inner.attempt.as_mut() {
                        if att.id == attempt_id && !att.cancelled {
                            att.phase = "failed".into();
                            att.error_code = Some(code);
                            svc.notify(&inner);
                        }
                    }
                }
            }
        });

        Ok(view)
    }

    pub async fn cancel_sign_in(self: &Arc<Self>, attempt_id: &str) -> Value {
        let cancel_info = {
            let mut inner = self.inner.lock().await;
            let mut info = None;
            if let Some(att) = inner.attempt.as_mut() {
                if att.id == attempt_id && att.phase != "committing" {
                    att.cancelled = true;
                    att.phase = "cancelled".into();
                    att.authorize_url = None;
                    if let Some(aid) = att.authorize_id.clone() {
                        info = Some((aid, att.verifier.clone()));
                    }
                }
            }
            self.notify(&inner);
            (info, build_view(&inner))
        };
        if let Some((aid, verifier)) = cancel_info.0 {
            let svc = Arc::clone(self);
            tokio::spawn(async move {
                let _ = svc
                    .platform_post(
                        "/auth-api/v0/dsh/auth_cancel",
                        json!({ "authorize_id": aid, "code_verifier": verifier }),
                        None,
                    )
                    .await;
            });
        }
        cancel_info.1
    }

    pub async fn sign_out(self: &Arc<Self>) -> Value {
        let (old_token, view) = {
            let mut inner = self.inner.lock().await;
            let old_token = inner.stored.token.take();
            inner.attempt = None;
            inner.initial_profile = None;
            inner.last_profile = None;
            let _ = save_stored(&self.store_path, &inner.stored);
            self.notify(&inner);
            (old_token, build_view(&inner))
        };
        if let Some(token) = old_token {
            let svc = Arc::clone(self);
            tokio::spawn(async move {
                let _ = svc
                    .platform_post("/auth-api/v0/users/logout", json!({}), Some(&token))
                    .await;
            });
        }
        view
    }

    pub async fn get_profile(&self) -> Value {
        let (token, cached_initial) = {
            let mut inner = self.inner.lock().await;
            let Some(token) = inner.stored.token.clone() else {
                return Value::Null;
            };
            let initial = if inner
                .initial_profile
                .as_ref()
                .is_some_and(|(t, _)| t == &token)
            {
                inner.initial_profile.take().map(|(_, v)| v)
            } else {
                None
            };
            (token, initial)
        };
        if let Some(v) = cached_initial {
            let mut inner = self.inner.lock().await;
            inner.last_profile = Some(v.clone());
            return v;
        }
        match self.platform_get("/auth-api/v0/users/current", &token).await {
            Ok(biz_data) => {
                let projected = project_profile(&biz_data);
                let res = json!({ "status": "ready", "value": projected });
                let mut inner = self.inner.lock().await;
                if inner.stored.token.as_deref() != Some(token.as_str()) {
                    return Value::Null;
                }
                inner.last_profile = Some(res.clone());
                res
            }
            Err(_) => {
                let inner = self.inner.lock().await;
                if inner.stored.token.as_deref() != Some(token.as_str()) {
                    return Value::Null;
                }
                inner
                    .last_profile
                    .clone()
                    .unwrap_or_else(|| json!({ "status": "failed" }))
            }
        }
    }

    pub async fn get_balance(&self) -> Value {
        let token = {
            let inner = self.inner.lock().await;
            match inner.stored.token.clone() {
                Some(t) => t,
                None => return Value::Null,
            }
        };
        match self
            .platform_get("/api/v0/users/get_user_summary", &token)
            .await
        {
            Ok(biz_data) => {
                let normal = biz_data
                    .get("normal_wallets")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let bonus = biz_data
                    .get("bonus_wallets")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                json!({
                    "status": "ready",
                    "value": normal,
                    "bonusWallets": bonus,
                })
            }
            Err(_) => json!({ "status": "failed" }),
        }
    }

    async fn platform_post(
        &self,
        path: &str,
        body: Value,
        token: Option<&str>,
    ) -> Result<Value, String> {
        let url = format!("{PLATFORM_ORIGIN}{path}");
        tracing::info!("[deepseek-account] POST {path}");
        let mut req = self
            .http
            .post(&url)
            .header("accept", "application/json")
            .header("x-client-platform", "web")
            .json(&body);
        if let Some(t) = token {
            req = req.header("x-dsh-auth-token", t);
        }
        let resp = req.send().await.map_err(|err| {
            tracing::warn!("[deepseek-account] POST {path} network error: {err}");
            "network".to_string()
        })?;
        let status = resp.status();
        tracing::info!("[deepseek-account] POST {path} -> HTTP {status}");
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            tracing::warn!(
                "[deepseek-account] POST {path} non-2xx ({status}): {}",
                err_body.chars().take(300).collect::<String>()
            );
            return Err("network".into());
        }
        let payload: Value = resp.json().await.map_err(|err| {
            tracing::warn!("[deepseek-account] POST {path} invalid json: {err}");
            "protocol".to_string()
        })?;
        parse_envelope(path, payload)
    }

    async fn platform_get(&self, path: &str, token: &str) -> Result<Value, String> {
        let url = format!("{PLATFORM_ORIGIN}{path}");
        tracing::info!("[deepseek-account] GET {path}");
        let resp = self
            .http
            .get(&url)
            .header("accept", "application/json")
            .header("x-client-platform", "web")
            .header("x-dsh-auth-token", token)
            .send()
            .await
            .map_err(|err| {
                tracing::warn!("[deepseek-account] GET {path} network error: {err}");
                "network".to_string()
            })?;
        let status = resp.status();
        tracing::info!("[deepseek-account] GET {path} -> HTTP {status}");
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            tracing::warn!(
                "[deepseek-account] GET {path} non-2xx ({status}): {}",
                err_body.chars().take(300).collect::<String>()
            );
            return Err("network".into());
        }
        let payload: Value = resp.json().await.map_err(|err| {
            tracing::warn!("[deepseek-account] GET {path} invalid json: {err}");
            "protocol".to_string()
        })?;
        parse_envelope(path, payload)
    }
}

#[derive(Deserialize)]
pub struct OAuthCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
}

/// `GET /oauth/callback?code=...&state=...` — browser redirect target after DeepSeek Platform login.
pub async fn handle_oauth_callback(
    State(state): State<AppState>,
    Query(query): Query<OAuthCallbackQuery>,
) -> Response {
    let Some(code) = query.code.filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            "Missing authorization code",
        )
            .into_response();
    };
    let Some(received_state) = query.state.filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            "Missing state",
        )
            .into_response();
    };

    let svc = state.account.clone();
    let (attempt_id, verifier, redirect_uri, device_id, locale, login_source) = {
        let mut inner = svc.inner.lock().await;
        let device_id = inner.stored.device_id.clone();
        let Some(att) = inner.attempt.as_mut() else {
            return (
                StatusCode::GONE,
                [(header::CACHE_CONTROL, "no-store")],
                "No active sign-in attempt",
            )
                .into_response();
        };
        if att.state != received_state {
            return (
                StatusCode::BAD_REQUEST,
                [(header::CACHE_CONTROL, "no-store")],
                "Invalid OAuth state",
            )
                .into_response();
        }
        if att.cancelled || att.callback_used || att.phase != "waiting-browser" {
            return (
                StatusCode::GONE,
                [(header::CACHE_CONTROL, "no-store")],
                "Sign-in attempt expired or already used",
            )
                .into_response();
        }
        att.callback_used = true;
        att.phase = "exchanging".into();
        att.authorize_url = None;
        let out = (
            att.id.clone(),
            att.verifier.clone(),
            att.redirect_uri.clone(),
            device_id,
            att.locale.clone(),
            att.login_source.clone(),
        );
        svc.notify(&inner);
        out
    };

    let exchange_body = json!({
        "code": code,
        "code_verifier": verifier,
        "redirect_uri": redirect_uri,
        "device_id": device_id,
        "device_model": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "os_version": format!("{} 16", std::env::consts::OS),
    });

    match svc
        .platform_post("/auth-api/v0/dsh/auth_exchange", exchange_body, None)
        .await
    {
        Ok(biz_data) => {
            let Some(token) = biz_data
                .get("token")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(String::from)
            else {
                return fail_callback(&svc, &attempt_id, "protocol", &locale, &login_source).await;
            };
            let authorized_url = biz_data
                .get("authorized_url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with(&format!("{PLATFORM_ORIGIN}/dsh/authorized")))
                .map(|u| {
                    let sep = if u.contains('?') { '&' } else { '?' };
                    format!("{u}{sep}login_source={login_source}")
                });

            let initial_profile = biz_data.get("user").map(|u| {
                json!({ "status": "ready", "value": project_profile(u) })
            });

            {
                let mut inner = svc.inner.lock().await;
                if inner
                    .attempt
                    .as_ref()
                    .is_some_and(|a| a.id == attempt_id && a.cancelled)
                {
                    return (StatusCode::NO_CONTENT, [(header::CACHE_CONTROL, "no-store")])
                        .into_response();
                }
                inner.stored.token = Some(token.clone());
                inner.stored.issuer = PLATFORM_ORIGIN.into();
                if let Err(err) = save_stored(&svc.store_path, &inner.stored) {
                    tracing::warn!("[deepseek-account] failed to persist grant: {err}");
                }
                if let Some(prof) = initial_profile {
                    inner.initial_profile = Some((token, prof));
                }
                if let Some(att) = inner.attempt.as_mut() {
                    if att.id == attempt_id {
                        att.phase = "succeeded".into();
                        att.error_code = None;
                    }
                }
                svc.notify(&inner);
            }
            sync_account_provider(&state).await;

            if let Some(dest) = authorized_url {
                return (
                    StatusCode::FOUND,
                    [
                        (header::LOCATION, dest),
                        (header::CACHE_CONTROL, "no-store".into()),
                    ],
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Html("<!doctype html><html><body><p>Sign-in succeeded. You can close this tab.</p><script>window.close()</script></body></html>"),
            )
                .into_response()
        }
        Err(code) => fail_callback(&svc, &attempt_id, &code, &locale, &login_source).await,
    }
}

async fn fail_callback(
    svc: &AccountService,
    attempt_id: &str,
    error_code: &str,
    locale: &str,
    login_source: &str,
) -> Response {
    let mut inner = svc.inner.lock().await;
    if let Some(att) = inner.attempt.as_mut() {
        if att.id == attempt_id {
            att.phase = if error_code == "expired" {
                "expired".into()
            } else {
                "failed".into()
            };
            att.error_code = Some(error_code.into());
        }
    }
    svc.notify(&inner);
    if login_source == "web" {
        let msg = if locale == "zh_CN" {
            "登录失败，请关闭此标签页并在原页面重试。"
        } else {
            "Sign-in failed. Close this tab and try again in the original tab."
        };
        let html = format!(
            "<!doctype html><html><meta charset=\"utf-8\"><title>{msg}</title><body><p>{msg}</p><script>window.close()</script></body></html>"
        );
        (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Html(html),
        )
            .into_response()
    } else {
        (StatusCode::NO_CONTENT, [(header::CACHE_CONTROL, "no-store")]).into_response()
    }
}

fn build_view(inner: &AccountInner) -> Value {
    let status = if inner.stored.token.is_some() {
        "credential-stored"
    } else {
        "signed-out"
    };
    json!({
        "status": status,
        "attempt": inner.attempt.as_ref().map(ActiveAttempt::view_json),
        "links": {
            "usageUrl": format!("{PLATFORM_ORIGIN}/usage"),
            "topUpUrl": format!("{PLATFORM_ORIGIN}/top_up"),
        },
    })
}

fn parse_envelope(path: &str, payload: Value) -> Result<Value, String> {
    let code = payload.get("code").and_then(Value::as_i64);
    let msg = payload.get("msg").and_then(Value::as_str);
    let biz_code = payload
        .get("data")
        .and_then(|d| d.get("biz_code"))
        .and_then(Value::as_i64);
    let biz_msg = payload
        .get("data")
        .and_then(|d| d.get("biz_msg"))
        .and_then(Value::as_str);
    if code != Some(0) || biz_code != Some(0) {
        tracing::warn!(
            path,
            ?code,
            ?msg,
            ?biz_code,
            ?biz_msg,
            "[deepseek-account] platform envelope rejected"
        );
        return Err("protocol".into());
    }
    payload
        .get("data")
        .and_then(|d| d.get("biz_data"))
        .cloned()
        .ok_or_else(|| "protocol".into())
}

fn project_profile(user: &Value) -> Value {
    let id = user.get("id").and_then(Value::as_str);
    let identity = user.get("id_profile");
    let name = identity
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let avatar_url = identity
        .and_then(|p| p.get("picture"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let contact = user
        .get("mobile")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            user.get("mobile_number")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            user.get("email")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        });
    json!({
        "id": id,
        "avatarUrl": avatar_url,
        "name": name,
        "contact": contact,
    })
}

fn validate_loopback_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| "callbackOrigin must be loopback http://<host>:<port>".to_string())?;
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return Err("callbackOrigin must not contain path, query, fragment or credentials".into());
    }
    let (host, port_str) = rest
        .rsplit_once(':')
        .ok_or_else(|| "callbackOrigin must include an explicit port".to_string())?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Err("callbackOrigin host must be loopback".into());
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| "callbackOrigin port is invalid".to_string())?;
    if port == 0 {
        return Err("callbackOrigin port must be non-zero".into());
    }
    Ok(format!("http://{host}:{port}"))
}

fn random_base64url_32() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn load_stored(path: &PathBuf) -> StoredAccount {
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(mut parsed) = serde_json::from_str::<StoredAccount>(&text) {
            if parsed.issuer != PLATFORM_ORIGIN {
                parsed.token = None;
                parsed.issuer = PLATFORM_ORIGIN.into();
            }
            return parsed;
        }
    }
    let fresh = StoredAccount {
        version: 1,
        token: None,
        issuer: PLATFORM_ORIGIN.into(),
        device_id: Uuid::new_v4().to_string(),
    };
    let _ = save_stored(path, &fresh);
    fresh
}

fn save_stored(path: &PathBuf, stored: &StoredAccount) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(stored)?;
    std::fs::write(path, json)?;
    Ok(())
}

fn account_model(id: &str, name: &str, context_window: u32, max_tokens: u32) -> ModelConfig {
    ModelConfig {
        id: id.into(),
        name: name.into(),
        enabled: true,
        max_tokens: Some(max_tokens),
        supports_vision: Some(false),
        image_mode: None,
        supports_web_search: false,
        context_window: Some(context_window),
        supports_text: true,
        api: None,
        effort: None,
        fast: false,
        reasoning_replay: None,
    }
}

pub fn build_deepseek_account_provider(authority: &str) -> Provider {
    Provider {
        lease: None,
        id: DEEPSEEK_ACCOUNT_PROVIDER_ID.into(),
        name: "DeepSeek Account".into(),
        base_url: format!("http://{authority}/_deepseek-account/v1"),
        api_key: "deepseek-account-oauth".into(),
        api_format: ApiFormat::OpenAI,
        builtin_id: Some("deepseek".into()),
        models: vec![
            account_model("deepseek-v4-flash", "DeepSeek-V4-Flash", 1_000_000, 65_536),
            account_model("deepseek-v4-pro", "DeepSeek-V4-Pro", 1_000_000, 65_536),
            account_model("deepseek-chat", "DeepSeek-Chat", 128_000, 8_192),
            account_model("deepseek-reasoner", "DeepSeek-Reasoner", 128_000, 65_536),
        ],
        enabled: true,
        web_search_strategy: None,
    }
}

/// Registers or removes the `deepseek-account` provider in `ProviderManager`
/// according to whether an OAuth token is currently stored.
pub async fn sync_account_provider(state: &AppState) {
    let signed_in = state.account.current_token().await.is_some();
    let mut pm = state.provider_manager.lock().await;
    if signed_in {
        pm.update_provider(
            DEEPSEEK_ACCOUNT_PROVIDER_ID,
            build_deepseek_account_provider(&state.default_authority),
        );
        drop(pm);
        let mut def = state.default_model.lock().await;
        if def.is_none() {
            *def = Some(SelectedModel {
                provider: DEEPSEEK_ACCOUNT_PROVIDER_ID.into(),
                model: "deepseek-v4-flash".into(),
                reasoning_effort: None,
            });
        }
        tracing::info!("[deepseek-account] registered deepseek-account provider in ProviderManager");
    } else {
        pm.delete_provider(DEEPSEEK_ACCOUNT_PROVIDER_ID);
        drop(pm);
        let mut def = state.default_model.lock().await;
        if def
            .as_ref()
            .is_some_and(|d| d.provider == DEEPSEEK_ACCOUNT_PROVIDER_ID)
        {
            *def = None;
        }
    }
}

/// Loopback OpenAI-compatible proxy that injects `x-dsh-auth-token` and forwards
/// streaming/non-streaming chat completions to `https://api.deepseek.com/chat/completions`.
pub async fn proxy_chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(token) = state.account.current_token().await else {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":{"message":"Sign in to DeepSeek to use the account provider.","type":"authentication_error"}}"#,
        )
            .into_response();
    };

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("proxy client error: {err}"),
            )
                .into_response();
        }
    };

    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/event-stream");

    let upstream = client
        .post(format!("{DEEPSEEK_API_BASE}/chat/completions"))
        .header("content-type", "application/json")
        .header("accept", accept)
        .header("x-dsh-auth-token", token)
        .header("x-client-platform", "web")
        .body(body)
        .send()
        .await;

    match upstream {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("text/event-stream")
                .to_string();
            let stream = resp.bytes_stream();
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from_stream(stream))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(err) => {
            tracing::warn!("[deepseek-account] upstream chat/completions failed: {err}");
            (
                StatusCode::BAD_GATEWAY,
                [(header::CONTENT_TYPE, "application/json")],
                format!(r#"{{"error":{{"message":"Upstream DeepSeek API error: {err}"}}}}"#),
            )
                .into_response()
        }
    }
}
