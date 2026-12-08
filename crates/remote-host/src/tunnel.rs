//! Native `ds-harness-remote` Host engine built directly into `deepseek-code-core`.
//!
//! Enables any `deepseek-code` / `ds-go` instance to register as a `ds-harness-remote`
//! Host on a self-hosted LAN server, a Cloudflare Workers server (`ds-remote-cf`), or
//! the hosted server (`https://dsh.r2049.cn`) — with zero dependency on `@deepseek-ai/dsh`.
//!
//! Wire protocol:
//! - REST auth & device registration: `/api/v1/auth/login`, `/api/v1/devices/register`, `/api/v1/auth/refresh`
//! - Control & Relay WebSocket: `ws(s)://<server>/ws/v1/connect`
//! - End-to-end encryption: `Noise_IK_25519_ChaChaPoly_SHA256` with prologue
//!   `DSH-REMOTE\0v=1\0connection=<cid>\0host=<hostId>\0client=<clientId>`
//! - Inner JSON-RPC forwarding: `harness.remote.call` -> local `http://<authority>/api/<endpoint>`

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use snow::{Builder, HandshakeState, TransportState};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
use uuid::Uuid;

const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
const MAX_NOISE_MSG: usize = 65_535;
const FRAGMENT_CHUNK_BYTES: usize = 48 * 1024;
const FRAGMENT_MAGIC: &[u8; 4] = b"DSHF";

#[derive(Clone, Debug)]
pub struct RemoteHostConfig {
    pub server_url: String,
    pub email: Option<String>,
    pub password: Option<String>,
    pub device_name: String,
    pub state_dir: PathBuf,
    pub local_authority: String,
    pub launch_token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistedHostState {
    pub version: u32,
    pub server_url: String,
    pub device_id: String,
    pub private_key: String,
    pub public_key: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub access_expires_at: i64,
    pub refresh_expires_at: i64,
}

impl PersistedHostState {
    pub fn fingerprint(&self) -> String {
        let pub_bytes = URL_SAFE_NO_PAD
            .decode(&self.public_key)
            .unwrap_or_default();
        let digest = Sha256::digest(&pub_bytes);
        format!(
            "{:02X}{:02X} {:02X}{:02X} {:02X}{:02X}",
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
        )
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn state_file_path(state_dir: &PathBuf) -> PathBuf {
    state_dir.join("ds_remote_host.json")
}

fn load_or_create_state(state_dir: &PathBuf, server_url: &str) -> Result<PersistedHostState> {
    let path = state_file_path(state_dir);
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(parsed) = serde_json::from_str::<PersistedHostState>(&text) {
            if parsed.server_url == server_url && !parsed.private_key.is_empty() {
                return Ok(parsed);
            }
        }
    }
    let kp = Builder::new(NOISE_PATTERN.parse()?)
        .generate_keypair()
        .map_err(|e| anyhow!("generate X25519 keypair: {e}"))?;
    let fresh = PersistedHostState {
        version: 1,
        server_url: server_url.to_string(),
        device_id: Uuid::new_v4().to_string(),
        private_key: URL_SAFE_NO_PAD.encode(&kp.private),
        public_key: URL_SAFE_NO_PAD.encode(&kp.public),
        access_token: None,
        refresh_token: None,
        access_expires_at: 0,
        refresh_expires_at: 0,
    };
    save_state(state_dir, &fresh)?;
    Ok(fresh)
}

fn save_state(state_dir: &PathBuf, state: &PersistedHostState) -> Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let path = state_file_path(state_dir);
    let data = serde_json::to_string_pretty(state)?;
    std::fs::write(&path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

async fn oauth_qr_login(http: &reqwest::Client, base: &str) -> Result<String> {
    let prov_resp = http
        .get(format!("{base}/api/v1/auth/oauth/providers"))
        .send()
        .await
        .context("GET /api/v1/auth/oauth/providers")?;
    if !prov_resp.status().is_success() {
        return Err(anyhow!(
            "--remote-email and --remote-password are required (server does not advertise OAuth providers: HTTP {})",
            prov_resp.status()
        ));
    }
    let prov_json: Value = prov_resp.json().await?;
    let items = prov_json
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("invalid /api/v1/auth/oauth/providers response"))?;

    let preferred = std::env::var("DS_REMOTE_PROVIDER").ok();
    let chosen = items
        .iter()
        .find(|p| {
            let has_qr = p.get("qrStartUrl").and_then(Value::as_str).is_some();
            if !has_qr {
                return false;
            }
            if let Some(pref) = preferred.as_deref().filter(|s| !s.is_empty()) {
                p.get("id").and_then(Value::as_str) == Some(pref)
            } else {
                true
            }
        })
        .ok_or_else(|| {
            anyhow!(
                "no QR/browser OAuth provider available on {base} (set --remote-email/--remote-password or DS_REMOTE_PROVIDER)"
            )
        })?;

    let provider_name = chosen
        .get("displayName")
        .or_else(|| chosen.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("OAuth");
    let qr_start = chosen
        .get("qrStartUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing qrStartUrl"))?;
    let start_url = if qr_start.starts_with("http://") || qr_start.starts_with("https://") {
        qr_start.to_string()
    } else {
        format!("{base}{qr_start}")
    };

    let start_resp = http
        .post(&start_url)
        .json(&json!({}))
        .send()
        .await
        .context("POST oauth qr start")?;
    if !start_resp.status().is_success() {
        let status = start_resp.status();
        let body = start_resp.text().await.unwrap_or_default();
        return Err(anyhow!("OAuth QR start failed: HTTP {status} ({body})"));
    }
    let start_json: Value = start_resp.json().await?;
    let qr_id = start_json
        .get("qrId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing qrId in OAuth QR start response"))?;
    let scan_url = start_json
        .get("scanUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing scanUrl in OAuth QR start response"))?;
    let full_scan_url = if scan_url.starts_with("http://") || scan_url.starts_with("https://") {
        scan_url.to_string()
    } else {
        format!("{base}{scan_url}")
    };
    let expires_in = start_json
        .get("expiresIn")
        .and_then(Value::as_u64)
        .unwrap_or(300);

    eprintln!(
        "\n============================================================\n\
         [remote-host] 请在浏览器中打开以下链接完成登录（{provider_name}）:\n\
         {full_scan_url}\n\
         (如需切换登录方式，可设置环境变量 DS_REMOTE_PROVIDER=github|google|qq|zhihu)\n\
         ============================================================\n"
    );
    tracing::info!(
        provider = %provider_name,
        url = %full_scan_url,
        "[remote-host] waiting for browser OAuth login"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(expires_in);
    let poll_url = format!("{base}/api/v1/auth/oauth/qr/{qr_id}");
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let Ok(resp) = http.get(&poll_url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(body) = resp.json::<Value>().await else {
            continue;
        };
        match body.get("status").and_then(Value::as_str) {
            Some("complete") => {
                if let Some(token) = body.get("token").and_then(Value::as_str) {
                    tracing::info!("[remote-host] browser OAuth login succeeded");
                    return Ok(token.to_string());
                }
            }
            Some("expired") => return Err(anyhow!("OAuth login session expired")),
            _ => continue,
        }
    }
    Err(anyhow!("OAuth login timed out after {expires_in}s"))
}

pub fn create_noise_prologue(
    connection_id: &str,
    host_device_id: &str,
    client_device_id: &str,
) -> Vec<u8> {
    format!(
        "DSH-REMOTE\0v=1\0connection={connection_id}\0host={host_device_id}\0client={client_device_id}"
    )
    .into_bytes()
}

async fn ensure_credentials(
    http: &reqwest::Client,
    cfg: &RemoteHostConfig,
    persisted: &mut PersistedHostState,
) -> Result<String> {
    let now = now_ms();
    if let Some(tok) = &persisted.access_token {
        if persisted.access_expires_at > now + 60_000 {
            return Ok(tok.clone());
        }
    }

    let base = cfg.server_url.trim_end_matches('/');

    // Try refresh token first
    if let Some(ref_tok) = &persisted.refresh_token {
        if persisted.refresh_expires_at > now + 30_000 {
            let resp = http
                .post(format!("{base}/api/v1/auth/refresh"))
                .json(&json!({
                    "deviceId": persisted.device_id,
                    "refreshToken": ref_tok,
                }))
                .send()
                .await;
            if let Ok(r) = resp {
                if r.status().is_success() {
                    if let Ok(v) = r.json::<Value>().await {
                        if let Some(acc) = v.get("accessToken").and_then(Value::as_str) {
                            persisted.access_token = Some(acc.to_string());
                            if let Some(rf) = v.get("refreshToken").and_then(Value::as_str) {
                                persisted.refresh_token = Some(rf.to_string());
                            }
                            persisted.access_expires_at = v
                                .get("accessTokenExpiresAt")
                                .and_then(Value::as_i64)
                                .unwrap_or(now + 3_600_000);
                            persisted.refresh_expires_at = v
                                .get("refreshTokenExpiresAt")
                                .and_then(Value::as_i64)
                                .unwrap_or(now + 30 * 86_400_000);
                            let _ = save_state(&cfg.state_dir, persisted);
                            return Ok(acc.to_string());
                        }
                    }
                }
            }
        }
    }

    // Otherwise obtain an account token via email+password (self-hosted) or OAuth QR/browser login (hosted e.g. dsh.r2049.cn)
    let email = cfg.email.as_deref().filter(|s| !s.is_empty());
    let password = cfg.password.as_deref().filter(|s| !s.is_empty());

    let account_token: String = match (email, password) {
        (Some(email), Some(password)) => {
            let login_resp = http
                .post(format!("{base}/api/v1/auth/login"))
                .json(&json!({ "email": email, "password": password }))
                .send()
                .await
                .context("POST /api/v1/auth/login")?;
            if !login_resp.status().is_success() {
                let status = login_resp.status();
                let body = login_resp.text().await.unwrap_or_default();
                return Err(anyhow!(
                    "remote server login failed: HTTP {status} ({body})"
                ));
            }
            let login_json: Value = login_resp.json().await?;
            login_json
                .get("token")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing token in /api/v1/auth/login response"))?
                .to_string()
        }
        _ => oauth_qr_login(http, base).await?,
    };

    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let reg_resp = http
        .post(format!("{base}/api/v1/devices/register"))
        .header("authorization", format!("Bearer {account_token}"))
        .json(&json!({
            "v": 1,
            "device": {
                "deviceId": persisted.device_id,
                "name": cfg.device_name,
                "role": "host",
                "platform": platform,
                "identityKey": persisted.public_key,
                "clientVersion": "0.6.10",
            }
        }))
        .send()
        .await
        .context("POST /api/v1/devices/register")?;
    if !reg_resp.status().is_success() {
        let status = reg_resp.status();
        let body = reg_resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "remote device register failed: HTTP {status} ({body})"
        ));
    }
    let reg_json: Value = reg_resp.json().await?;
    let access_token = reg_json
        .get("accessToken")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing accessToken in register response"))?
        .to_string();
    persisted.access_token = Some(access_token.clone());
    persisted.refresh_token = reg_json
        .get("refreshToken")
        .and_then(Value::as_str)
        .map(String::from);
    persisted.access_expires_at = reg_json
        .get("accessTokenExpiresAt")
        .and_then(Value::as_i64)
        .unwrap_or(now + 3_600_000);
    persisted.refresh_expires_at = reg_json
        .get("refreshTokenExpiresAt")
        .and_then(Value::as_i64)
        .unwrap_or(now + 30 * 86_400_000);
    save_state(&cfg.state_dir, persisted)?;
    Ok(access_token)
}

enum NoiseTunnel {
    Handshake(Box<HandshakeState>),
    Transport {
        state: Box<TransportState>,
        send_counter: u64,
        recv_counter: u64,
    },
}

struct PeerTunnel {
    client_device_id: String,
    noise: NoiseTunnel,
    mux_tx: Option<mpsc::UnboundedSender<String>>,
    mux_task: Option<tokio::task::JoinHandle<()>>,
}

fn ws_url_for(server_url: &str) -> String {
    let trimmed = server_url.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}/ws/v1/connect")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}/ws/v1/connect")
    } else {
        format!("wss://{trimmed}/ws/v1/connect")
    }
}

fn encode_control_frame(frame_type: &str, payload: Value, id: Option<&str>) -> String {
    json!({
        "v": 1,
        "type": frame_type,
        "id": id.map(String::from).unwrap_or_else(|| Uuid::new_v4().to_string()),
        "timestamp": now_ms(),
        "payload": payload,
    })
    .to_string()
}

/// Obtain a local `dsh` session cookie from `http://<authority>/?token=<launch_token>`.
async fn acquire_local_cookie(_http: &reqwest::Client, cfg: &RemoteHostConfig) -> Option<String> {
    if let Ok(no_redirect) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()
    {
        let url = format!("http://{}/?token={}", cfg.local_authority, cfg.launch_token);
        if let Ok(resp) = no_redirect.get(&url).send().await {
            for val in resp.headers().get_all("set-cookie") {
                if let Ok(s) = val.to_str() {
                    if let Some(pair) = s.split(';').next() {
                        if !pair.is_empty() {
                            return Some(pair.to_string());
                        }
                    }
                }
            }
        }
    }
    // Deterministic fallback matching ds-go auth.rs (`dsh-auth-<b64url(sha256(authority))>=v1.<token>`)
    let digest = Sha256::digest(cfg.local_authority.as_bytes());
    Some(format!(
        "dsh-auth-{}=v1.{}",
        URL_SAFE_NO_PAD.encode(digest),
        cfg.launch_token
    ))
}

async fn get_or_acquire_cookie(
    cache: &Mutex<Option<String>>,
    http: &reqwest::Client,
    cfg: &RemoteHostConfig,
) -> Option<String> {
    {
        let guard = cache.lock().await;
        if let Some(c) = guard.as_ref() {
            return Some(c.clone());
        }
    }
    let fresh = acquire_local_cookie(http, cfg).await;
    if let Some(c) = &fresh {
        *cache.lock().await = Some(c.clone());
    }
    fresh
}

async fn forward_harness_rpc(
    http: &reqwest::Client,
    cfg: &RemoteHostConfig,
    cookie: &Option<String>,
    endpoint: &str,
    args: Value,
) -> Value {
    let url = format!("http://{}/api/{}", cfg.local_authority, endpoint);
    let mut req = http
        .post(&url)
        .header("origin", format!("http://{}", cfg.local_authority))
        .json(&json!({
            "type": "client-request",
            "rpcId": Uuid::new_v4().to_string(),
            "method": endpoint,
            "payload": args,
        }));
    if let Some(c) = cookie {
        req = req.header("cookie", c);
    }
    match req.send().await {
        Ok(resp) => match resp.json::<Value>().await {
            Ok(v) => v
                .get("result")
                .cloned()
                .unwrap_or_else(|| json!({ "ok": true, "value": v })),
            Err(e) => json!({
                "ok": false,
                "error": { "code": "gateway/internal", "message": e.to_string() }
            }),
        },
        Err(e) => json!({
            "ok": false,
            "error": { "code": "gateway/internal", "message": e.to_string() }
        }),
    }
}

fn encrypt_and_build_relay_frames(
    tunnel: &mut PeerTunnel,
    connection_id: &str,
    plaintext: &[u8],
) -> Result<Vec<String>> {
    let NoiseTunnel::Transport {
        state,
        send_counter,
        ..
    } = &mut tunnel.noise
    else {
        return Err(anyhow!("Noise tunnel not in transport state"));
    };

    let chunks: Vec<Vec<u8>> = if plaintext.len() <= FRAGMENT_CHUNK_BYTES {
        vec![plaintext.to_vec()]
    } else {
        // DSHF v1 fragmentation: 4B magic + 1B version + 4B msgId + 2B index + 2B total + 4B totalBytes
        let msg_id: u32 = Uuid::new_v4().as_u128() as u32;
        let total = ((plaintext.len() + FRAGMENT_CHUNK_BYTES - 1) / FRAGMENT_CHUNK_BYTES) as u16;
        let total_bytes = plaintext.len() as u32;
        plaintext
            .chunks(FRAGMENT_CHUNK_BYTES)
            .enumerate()
            .map(|(idx, slice)| {
                let mut buf = Vec::with_capacity(17 + slice.len());
                buf.extend_from_slice(FRAGMENT_MAGIC);
                buf.push(1u8);
                buf.extend_from_slice(&msg_id.to_be_bytes());
                buf.extend_from_slice(&(idx as u16).to_be_bytes());
                buf.extend_from_slice(&total.to_be_bytes());
                buf.extend_from_slice(&total_bytes.to_be_bytes());
                buf.extend_from_slice(slice);
                buf
            })
            .collect()
    };

    let mut frames = Vec::with_capacity(chunks.len());
    let mut out_buf = vec![0u8; MAX_NOISE_MSG];
    for chunk in chunks {
        let len = state
            .write_message(&chunk, &mut out_buf)
            .map_err(|e| anyhow!("Noise encrypt failed: {e}"))?;
        let counter = *send_counter;
        *send_counter += 1;
        frames.push(encode_control_frame(
            "relay",
            json!({
                "connectionId": connection_id,
                "targetDeviceId": tunnel.client_device_id,
                "counter": counter,
                "ciphertext": URL_SAFE_NO_PAD.encode(&out_buf[..len]),
            }),
            None,
        ));
    }
    Ok(frames)
}

async fn send_encrypted_message(
    tunnels: &Arc<Mutex<HashMap<String, PeerTunnel>>>,
    ws_out_tx: &mpsc::UnboundedSender<String>,
    cid: &str,
    msg: &Value,
) {
    let Ok(bytes) = serde_json::to_vec(msg) else {
        return;
    };
    let mut map = tunnels.lock().await;
    if let Some(tunnel) = map.get_mut(cid) {
        if let Ok(frames) = encrypt_and_build_relay_frames(tunnel, cid, &bytes) {
            for f in frames {
                let _ = ws_out_tx.send(f);
            }
        }
    }
}

async fn ensure_local_mux(
    tunnels: &Arc<Mutex<HashMap<String, PeerTunnel>>>,
    ws_out_tx: &mpsc::UnboundedSender<String>,
    cid: &str,
    local_authority: &str,
    local_cookie: &Option<String>,
) -> Option<mpsc::UnboundedSender<String>> {
    {
        let map = tunnels.lock().await;
        if let Some(t) = map.get(cid) {
            if let Some(tx) = &t.mux_tx {
                if !tx.is_closed() {
                    return Some(tx.clone());
                }
            }
        } else {
            return None;
        }
    }

    let mux_url = format!("ws://{local_authority}/api/remote.mux");
    let mut req = mux_url.into_client_request().ok()?;
    if let Some(cookie) = local_cookie {
        if let Ok(val) = cookie.parse() {
            req.headers_mut().insert("cookie", val);
        }
    }
    if let Ok(origin) = format!("http://{local_authority}").parse() {
        req.headers_mut().insert("origin", origin);
    }

    let (ws_stream, _) = match tokio_tungstenite::connect_async(req).await {
        Ok(pair) => pair,
        Err(err) => {
            tracing::warn!("[remote-host] local /api/remote.mux connect failed: {err}");
            return None;
        }
    };

    let (mut mux_write, mut mux_read) = ws_stream.split();
    let (mux_tx, mut mux_rx) = mpsc::unbounded_channel::<String>();
    let tunnels_clone = tunnels.clone();
    let ws_out_clone = ws_out_tx.clone();
    let cid_owned = cid.to_string();

    let handle = tokio::spawn(async move {
        let writer = tokio::spawn(async move {
            while let Some(text) = mux_rx.recv().await {
                if mux_write.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
        });

        while let Some(Ok(msg)) = mux_read.next().await {
            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Close(_) => break,
                _ => continue,
            };
            let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let ftype = frame.get("type").and_then(Value::as_str).unwrap_or("");
            let stream_id = frame.get("streamId").and_then(Value::as_str).unwrap_or("");
            if stream_id.is_empty() {
                continue;
            }
            let event_msg = match ftype {
                "item" => json!({
                    "v": 1,
                    "id": Uuid::new_v4().to_string(),
                    "type": "event",
                    "timestamp": now_ms(),
                    "payload": {
                        "event": "harness.remote.frame",
                        "data": {
                            "streamId": stream_id,
                            "hasValue": true,
                            "value": frame.get("value").cloned().unwrap_or(Value::Null),
                        }
                    }
                }),
                "end" => json!({
                    "v": 1,
                    "id": Uuid::new_v4().to_string(),
                    "type": "event",
                    "timestamp": now_ms(),
                    "payload": {
                        "event": "harness.remote.stream.closed",
                        "data": {
                            "streamId": stream_id,
                            "reason": "completed",
                        }
                    }
                }),
                "error" => json!({
                    "v": 1,
                    "id": Uuid::new_v4().to_string(),
                    "type": "event",
                    "timestamp": now_ms(),
                    "payload": {
                        "event": "harness.remote.stream.closed",
                        "data": {
                            "streamId": stream_id,
                            "reason": "failed",
                            "failure": frame.get("error").cloned().unwrap_or_else(|| json!({})),
                        }
                    }
                }),
                _ => continue,
            };
            send_encrypted_message(&tunnels_clone, &ws_out_clone, &cid_owned, &event_msg).await;
        }
        writer.abort();
    });

    let mut map = tunnels.lock().await;
    if let Some(t) = map.get_mut(cid) {
        if let Some(prev) = t.mux_task.replace(handle) {
            prev.abort();
        }
        t.mux_tx = Some(mux_tx.clone());
        Some(mux_tx)
    } else {
        handle.abort();
        None
    }
}

/// Spawns the native `ds-harness-remote` Host background task.
pub fn spawn_remote_host(cfg: RemoteHostConfig) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let http = match reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(65))
            .build()
        {
            Ok(c) => c,
            Err(err) => {
                tracing::error!("[remote-host] failed to build HTTP client: {err}");
                return;
            }
        };

        let mut persisted = match load_or_create_state(&cfg.state_dir, &cfg.server_url) {
            Ok(s) => s,
            Err(err) => {
                tracing::error!("[remote-host] failed to initialize identity: {err}");
                return;
            }
        };

        tracing::info!(
            device_id = %persisted.device_id,
            fingerprint = %persisted.fingerprint(),
            server = %cfg.server_url,
            "[remote-host] native deepseek-code Host identity ready"
        );

        let mut backoff = Duration::from_secs(2);
        loop {
            let access_token = match ensure_credentials(&http, &cfg, &mut persisted).await {
                Ok(t) => t,
                Err(err) => {
                    tracing::warn!("[remote-host] auth/register failed: {err}; retrying in {backoff:?}");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    continue;
                }
            };

            let ws_url = ws_url_for(&cfg.server_url);
            tracing::info!("[remote-host] connecting to {ws_url}");
            let ws_res = tokio_tungstenite::connect_async(&ws_url).await;
            let (ws_stream, _) = match ws_res {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!("[remote-host] WebSocket connect failed: {err}; retrying in {backoff:?}");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    continue;
                }
            };

            let local_cookie_cache = Mutex::new(acquire_local_cookie(&http, &cfg).await);
            let (mut write, mut read) = ws_stream.split();
            let (ws_out_tx, mut ws_out_rx) = mpsc::unbounded_channel::<String>();
            let ws_writer = tokio::spawn(async move {
                while let Some(text) = ws_out_rx.recv().await {
                    if write.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
            });

            let hello = encode_control_frame(
                "hello",
                json!({
                    "role": "host",
                    "deviceId": persisted.device_id,
                    "accessToken": access_token,
                    "protocols": [1],
                    "capabilities": ["transport.relay"],
                    "clientVersion": "0.6.10",
                    "harnessVersion": "deepseek-code 3.1.0",
                }),
                None,
            );
            if ws_out_tx.send(hello).is_err() {
                ws_writer.abort();
                continue;
            }

            let tunnels: Arc<Mutex<HashMap<String, PeerTunnel>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let private_key_bytes = URL_SAFE_NO_PAD
                .decode(&persisted.private_key)
                .unwrap_or_default();

            let mut authenticated = false;
            let mut auth_rejected = false;
            let close_reason;
            let mut heartbeat_interval_secs: u64 = 25;
            let mut heartbeat_tick =
                tokio::time::interval(Duration::from_secs(heartbeat_interval_secs));
            heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Consume the immediate first tick so we don't ping before hello.ack.
            heartbeat_tick.tick().await;
            let mut last_inbound = tokio::time::Instant::now();
            let hello_deadline = tokio::time::Instant::now() + Duration::from_secs(15);

            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(hello_deadline), if !authenticated => {
                        close_reason = "hello.ack timeout (15s)".to_string();
                        tracing::warn!("[remote-host] {close_reason}; reconnecting");
                        break;
                    }
                    _ = heartbeat_tick.tick() => {
                        let idle = last_inbound.elapsed();
                        let timeout_secs = (heartbeat_interval_secs * 2).max(45);
                        if idle > Duration::from_secs(timeout_secs) {
                            close_reason = format!("heartbeat timeout (no frame for {}s)", idle.as_secs());
                            tracing::warn!("[remote-host] {close_reason}; reconnecting");
                            break;
                        }
                        if authenticated {
                            let ping = encode_control_frame(
                                "ping",
                                json!({ "nonce": Uuid::new_v4().to_string() }),
                                None,
                            );
                            if ws_out_tx.send(ping).is_err() {
                                close_reason = "outbound channel closed during ping".to_string();
                                break;
                            }
                        }
                    }
                    maybe_msg = read.next() => {
                        let Some(msg) = maybe_msg else {
                            close_reason = "stream ended".to_string();
                            break;
                        };
                        let msg = match msg {
                            Ok(m) => m,
                            Err(err) => {
                                close_reason = format!("read error: {err}");
                                break;
                            }
                        };
                        last_inbound = tokio::time::Instant::now();
                        let text = match msg {
                            Message::Text(t) => t.to_string(),
                            Message::Close(cf) => {
                                if let Some(frame) = cf {
                                    let code_num: u16 = frame.code.into();
                                    close_reason = format!(
                                        "server closed WS (code={code_num}, reason={:?})",
                                        &*frame.reason
                                    );
                                    if code_num == 4001 {
                                        auth_rejected = true;
                                    }
                                } else {
                                    close_reason = "server closed WS (no close frame)".to_string();
                                }
                                break;
                            }
                            Message::Ping(_) | Message::Pong(_) => continue,
                            _ => continue,
                        };
                        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        let ftype = frame.get("type").and_then(Value::as_str).unwrap_or("");
                        let fid = frame.get("id").and_then(Value::as_str);
                        let payload = frame.get("payload").cloned().unwrap_or_else(|| json!({}));

                        match ftype {
                            "hello.ack" => {
                                authenticated = true;
                                backoff = Duration::from_secs(2);
                                if let Some(hb_ms) = payload.get("heartbeatIntervalMs").and_then(Value::as_u64) {
                                    let secs = (hb_ms / 1000).clamp(10, 60);
                                    if secs != heartbeat_interval_secs {
                                        heartbeat_interval_secs = secs;
                                        heartbeat_tick = tokio::time::interval(Duration::from_secs(secs));
                                        heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                                        heartbeat_tick.tick().await;
                                    }
                                }
                                tracing::info!(
                                    device_id = %persisted.device_id,
                                    fingerprint = %persisted.fingerprint(),
                                    heartbeat_secs = heartbeat_interval_secs,
                                    "[remote-host] online on {}",
                                    cfg.server_url
                                );
                            }
                            "error" => {
                                let code = payload
                                    .get("code")
                                    .and_then(Value::as_str)
                                    .unwrap_or("UNKNOWN");
                                let message = payload
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                tracing::warn!(
                                    code = %code,
                                    message = %message,
                                    "[remote-host] server error frame received"
                                );
                                if matches!(
                                    code,
                                    "AUTH_INVALID"
                                        | "TOKEN_EXPIRED"
                                        | "DEVICE_REVOKED"
                                        | "DEVICE_NOT_FOUND"
                                        | "UNAUTHORIZED"
                                ) {
                                    auth_rejected = true;
                                    close_reason = format!("server error {code}: {message}");
                                    break;
                                }
                            }
                            "ping" => {
                                let pong = encode_control_frame("pong", payload, fid);
                                let _ = ws_out_tx.send(pong);
                            }
                            "pong" => {}
                            "connect.incoming" => {
                        let cid = payload
                            .get("connectionId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let client_id = payload
                            .get("clientDeviceId")
                            .or_else(|| payload.get("fromDeviceId"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if cid.is_empty() || client_id.is_empty() {
                            continue;
                        }
                        let prologue = create_noise_prologue(&cid, &persisted.device_id, &client_id);
                        match Builder::new(NOISE_PATTERN.parse().unwrap())
                            .local_private_key(&private_key_bytes)
                            .and_then(|b| b.prologue(&prologue))
                            .and_then(|b| b.build_responder())
                        {
                            Ok(hs) => {
                                tunnels.lock().await.insert(
                                    cid.clone(),
                                    PeerTunnel {
                                        client_device_id: client_id.clone(),
                                        noise: NoiseTunnel::Handshake(Box::new(hs)),
                                        mux_tx: None,
                                        mux_task: None,
                                    },
                                );
                                let acc = encode_control_frame(
                                    "connect.accepted",
                                    json!({
                                        "connectionId": cid,
                                    }),
                                    fid,
                                );
                                let _ = ws_out_tx.send(acc);
                                let selected = encode_control_frame(
                                    "transport.selected",
                                    json!({
                                        "connectionId": cid,
                                        "targetDeviceId": client_id,
                                        "transport": "relay",
                                    }),
                                    None,
                                );
                                let _ = ws_out_tx.send(selected);
                            }
                            Err(err) => {
                                tracing::warn!("[remote-host] Noise responder init failed: {err}");
                            }
                        }
                    }
                    "disconnect" | "peer.disconnected" => {
                        if let Some(cid) = payload.get("connectionId").and_then(Value::as_str) {
                            if let Some(mut t) = tunnels.lock().await.remove(cid) {
                                if let Some(h) = t.mux_task.take() {
                                    h.abort();
                                }
                            }
                        }
                    }
                    "secure.handshake" => {
                        let cid = payload
                            .get("connectionId")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let data_b64 = payload.get("data").and_then(Value::as_str).unwrap_or("");
                        let Ok(in_bytes) = URL_SAFE_NO_PAD.decode(data_b64) else {
                            continue;
                        };
                        let mut map = tunnels.lock().await;
                        if let Some(tunnel) = map.get_mut(cid) {
                            let mut read_buf = vec![0u8; MAX_NOISE_MSG];
                            let mut write_buf = vec![0u8; MAX_NOISE_MSG];
                            if let NoiseTunnel::Handshake(hs) = &mut tunnel.noise {
                                if hs.read_message(&in_bytes, &mut read_buf).is_ok() {
                                    if let Ok(reply_len) = hs.write_message(&[], &mut write_buf) {
                                        let reply_b64 =
                                            URL_SAFE_NO_PAD.encode(&write_buf[..reply_len]);
                                        let target = tunnel.client_device_id.clone();
                                        let old = std::mem::replace(
                                            &mut tunnel.noise,
                                            NoiseTunnel::Handshake(
                                                Builder::new(NOISE_PATTERN.parse().unwrap())
                                                    .local_private_key(&private_key_bytes)
                                                    .and_then(|b| b.build_responder())
                                                    .unwrap()
                                                    .into(),
                                            ),
                                        );
                                        if let NoiseTunnel::Handshake(finished_hs) = old {
                                            if let Ok(tr) = finished_hs.into_transport_mode() {
                                                tunnel.noise = NoiseTunnel::Transport {
                                                    state: Box::new(tr),
                                                    send_counter: 0,
                                                    recv_counter: 0,
                                                };
                                                let hs_reply = encode_control_frame(
                                                    "secure.handshake",
                                                    json!({
                                                        "connectionId": cid,
                                                        "targetDeviceId": target,
                                                        "step": 2,
                                                        "data": reply_b64,
                                                    }),
                                                    None,
                                                );
                                                let _ = ws_out_tx.send(hs_reply);
                                                tracing::info!(
                                                    connection_id = cid,
                                                    "[remote-host] Noise IK tunnel established"
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    "relay" => {
                        let cid = payload
                            .get("connectionId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let ct_b64 = payload
                            .get("ciphertext")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let Ok(ct) = URL_SAFE_NO_PAD.decode(ct_b64) else {
                            continue;
                        };

                        let decrypted = {
                            let mut map = tunnels.lock().await;
                            let Some(tunnel) = map.get_mut(&cid) else {
                                continue;
                            };
                            let NoiseTunnel::Transport {
                                state,
                                recv_counter,
                                ..
                            } = &mut tunnel.noise
                            else {
                                continue;
                            };
                            let mut pt = vec![0u8; MAX_NOISE_MSG];
                            match state.read_message(&ct, &mut pt) {
                                Ok(n) => {
                                    *recv_counter += 1;
                                    pt.truncate(n);
                                    Some(pt)
                                }
                                Err(err) => {
                                    tracing::warn!("[remote-host] Noise decrypt error: {err}");
                                    None
                                }
                            }
                        };

                        let Some(pt_bytes) = decrypted else {
                            continue;
                        };
                        let Ok(msg_val) = serde_json::from_slice::<Value>(&pt_bytes) else {
                            continue;
                        };
                        if msg_val.get("type").and_then(Value::as_str) != Some("rpc.request") {
                            continue;
                        }
                        let req_id = msg_val
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let method = msg_val
                            .get("payload")
                            .and_then(|p| p.get("method"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let params = msg_val
                            .get("payload")
                            .and_then(|p| p.get("params"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));

                        let rpc_result = match method {
                            "host.info" | "harness.transport.describe" => json!({
                                "deviceId": persisted.device_id,
                                "name": cfg.device_name,
                                "engine": "deepseek-code",
                                "harnessVersion": "deepseek-code 3.1.0",
                                "capabilities": ["harness.remote.v3"],
                            }),
                            "harness.remote.call" => {
                                let endpoint = params
                                    .get("endpoint")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let ep_args = params
                                    .get("payload")
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                let cookie = get_or_acquire_cookie(&local_cookie_cache, &http, &cfg).await;
                                forward_harness_rpc(&http, &cfg, &cookie, endpoint, ep_args)
                                    .await
                            }
                            "harness.remote.stream.open" => {
                                let stream_id = params
                                    .get("streamId")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let endpoint = params
                                    .get("endpoint")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let ep_payload = params
                                    .get("payload")
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                let cookie = get_or_acquire_cookie(&local_cookie_cache, &http, &cfg).await;
                                if let Some(mux_tx) = ensure_local_mux(
                                    &tunnels,
                                    &ws_out_tx,
                                    &cid,
                                    &cfg.local_authority,
                                    &cookie,
                                )
                                .await
                                {
                                    let open_frame = json!({
                                        "type": "open",
                                        "streamId": stream_id,
                                        "endpoint": endpoint,
                                        "payload": ep_payload,
                                    });
                                    let _ = mux_tx.send(open_frame.to_string());
                                    json!({ "ok": true })
                                } else {
                                    json!({
                                        "ok": false,
                                        "error": {
                                            "code": "STREAM_OPEN_FAILED",
                                            "message": "Failed to connect to local /api/remote.mux"
                                        }
                                    })
                                }
                            }
                            "harness.remote.stream.close" => {
                                let stream_id = params
                                    .get("streamId")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let mux_tx_opt = {
                                    let map = tunnels.lock().await;
                                    map.get(&cid).and_then(|t| t.mux_tx.clone())
                                };
                                if let Some(mux_tx) = mux_tx_opt {
                                    let close_frame = json!({
                                        "type": "cancel",
                                        "streamId": stream_id,
                                    });
                                    let _ = mux_tx.send(close_frame.to_string());
                                }
                                json!({ "ok": true })
                            }
                            other => json!({
                                "ok": false,
                                "error": {
                                    "code": "METHOD_NOT_ALLOWED",
                                    "message": format!("Method `{other}` not supported by native deepseek-code remote host")
                                }
                            }),
                        };

                        let reply_msg = json!({
                            "v": 1,
                            "id": Uuid::new_v4().to_string(),
                            "type": "rpc.response",
                            "timestamp": now_ms(),
                            "payload": {
                                "requestId": req_id,
                                "result": rpc_result,
                            }
                        });
                        send_encrypted_message(&tunnels, &ws_out_tx, &cid, &reply_msg).await;
                    }
                    _ => {}
                }
                    } // end maybe_msg arm
                } // end tokio::select!
            } // end loop

            for (_, mut t) in tunnels.lock().await.drain() {
                if let Some(h) = t.mux_task.take() {
                    h.abort();
                }
            }
            ws_writer.abort();
            if auth_rejected {
                tracing::warn!(
                    "[remote-host] clearing cached access token after auth rejection ({close_reason}); will re-authenticate on next retry"
                );
                persisted.access_token = None;
                persisted.access_expires_at = 0;
                let _ = save_state(&cfg.state_dir, &persisted);
            }
            if !authenticated {
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
            tracing::warn!(
                reason = %close_reason,
                "[remote-host] control WebSocket closed; reconnecting in {backoff:?}"
            );
            tokio::time::sleep(backoff).await;
        }
    })
}
