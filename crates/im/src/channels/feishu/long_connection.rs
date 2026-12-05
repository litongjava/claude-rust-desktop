use super::*;
use crate::state::AccountRecord;
use anyhow::{anyhow, ensure, Context, Result};
use futures::{future::join_all, SinkExt, StreamExt};
use prost::Message as _;
use rand::Rng;
use std::collections::BTreeSet;
use tokio::time::{sleep, sleep_until, timeout, Instant as Clock};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[path = "wire.rs"]
mod wire;
use wire::{Fragments, Frame, Header};

#[cfg(test)]
#[path = "long_connection_tests.rs"]
mod tests;

#[derive(Debug, thiserror::Error)]
#[error("endpoint rejected credentials (code={0})")]
struct Rejected(i64);

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ClientConfig {
    ping_interval: Option<u64>,
    reconnect_interval: Option<u64>,
    reconnect_nonce: Option<u64>,
    reconnect_count: Option<i64>,
}

impl ClientConfig {
    fn heartbeat(&self) -> Duration {
        Duration::from_secs(self.ping_interval.unwrap_or(120).clamp(1, 3600))
    }
}

impl FeishuChannel {
    pub(super) async fn start_long_connections(
        &self,
        accounts: Vec<AccountRecord>,
        tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> ImResult<()> {
        let online = Mutex::new(BTreeSet::new());
        let workers = accounts
            .into_iter()
            .map(|rec| self.receive_account(rec, &tx, &online));
        *self.auth_state.write().await = AuthState::Connecting;
        let result = tokio::select! {
            _ = cancel.cancelled() => Ok(()),
            _ = tx.closed() => Ok(()),
            results = join_all(workers) => Err(ImError::Transport(results.join("; "))),
        };
        *self.auth_state.write().await = AuthState::Disconnected {
            reason: result.as_ref().err().map(ToString::to_string),
        };
        result
    }

    async fn connection_changed(
        &self,
        account_id: &str,
        connected: bool,
        online: &Mutex<BTreeSet<String>>,
        tx: &mpsc::Sender<InboundEvent>,
    ) {
        let mut online = online.lock().await;
        if connected {
            online.insert(account_id.to_owned());
        } else {
            online.remove(account_id);
        }
        let state = online
            .first()
            .map_or(AuthState::Connecting, |id| AuthState::Connected {
                account_id: id.clone(),
                display_name: Some(self.display_name.into()),
            });
        *self.auth_state.write().await = state.clone();
        let _ = tx
            .send(InboundEvent::AuthStateChanged {
                channel_id: self.channel_id.into(),
                state,
            })
            .await;
    }

    async fn receive_account(
        &self,
        rec: AccountRecord,
        tx: &mpsc::Sender<InboundEvent>,
        online: &Mutex<BTreeSet<String>>,
    ) -> String {
        let id = rec.account_id;
        let Ok(account) = serde_json::from_value::<FeishuAccount>(rec.data) else {
            tracing::warn!(account = %id, "Invalid long connection account");
            return format!("invalid account {id}");
        };
        let mut cfg = ClientConfig::default();
        let mut attempts = 0;
        loop {
            let mut opened = false;
            let result = self
                .socket_session(&id, &account, tx, online, &mut cfg, &mut opened)
                .await;
            if opened {
                self.connection_changed(&id, false, online, tx).await;
                attempts = 0;
            }
            if let Err(e) = result {
                tracing::warn!(account = %id, error = %e, "Long connection interrupted");
                if e.is::<Rejected>() {
                    return format!("{id}: {e}");
                }
            }
            if cfg
                .reconnect_count
                .is_some_and(|max| max >= 0 && attempts >= max)
            {
                return format!("reconnect limit reached for {id}");
            }
            let jitter = if attempts == 0 {
                rand::thread_rng().gen_range(0..=cfg.reconnect_nonce.unwrap_or(0).min(120))
            } else {
                0
            };
            attempts += 1;
            sleep(Duration::from_secs(
                cfg.reconnect_interval.unwrap_or(10).clamp(1, 3600) + jitter,
            ))
            .await;
        }
    }

    async fn socket_session(
        &self,
        id: &str,
        account: &FeishuAccount,
        tx: &mpsc::Sender<InboundEvent>,
        online: &Mutex<BTreeSet<String>>,
        cfg: &mut ClientConfig,
        opened: &mut bool,
    ) -> Result<()> {
        let endpoint = format!(
            "{}/callback/ws/endpoint",
            self.api_base.trim_end_matches("/open-apis")
        );
        let resp: Value = self
            .client
            .post(endpoint)
            .header("locale", "zh")
            .json(&json!({"AppID": account.app_id, "AppSecret": account.app_secret}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let code = resp["code"].as_i64().context("missing endpoint code")?;
        if matches!(code, 403 | 514) {
            return Err(Rejected(code).into());
        }
        ensure!(code == 0, "endpoint rejected request (code={code})");
        let url = reqwest::Url::parse(
            resp.pointer("/data/URL")
                .and_then(Value::as_str)
                .context("missing socket URL")?,
        )?;
        ensure!(
            url.scheme() == "wss" || (self.api_base.starts_with("http://") && url.scheme() == "ws"),
            "invalid socket scheme"
        );
        let service: i32 = url
            .query_pairs()
            .find(|(k, _)| k == "service_id")
            .context("missing service_id")?
            .1
            .parse()?;
        if let Some(v) = resp.pointer("/data/ClientConfig") {
            *cfg = serde_json::from_value(v.clone())?;
        }
        // Don't propagate handshake errors containing the signed URL or response headers.
        let (mut ws, _) = timeout(Duration::from_secs(20), connect_async(url.as_str()))
            .await?
            .map_err(|_| anyhow!("WebSocket handshake failed"))?;
        *opened = true;
        self.connection_changed(id, true, online, tx).await;
        let ping = Frame {
            service,
            headers: vec![Header::new("type", "ping")],
            ..Default::default()
        }
        .encode_to_vec();
        let mut next_ping = Clock::now();
        let mut last_inbound = Clock::now();
        let mut fragments = Fragments::default();
        loop {
            tokio::select! {
                _ = sleep_until(next_ping) => {
                    ensure!(last_inbound.elapsed() < cfg.heartbeat() * 2, "heartbeat timed out");
                    timeout(Duration::from_secs(10), ws.send(Message::Binary(ping.clone()))).await??;
                    next_ping = Clock::now() + cfg.heartbeat();
                }
                item = ws.next() => {
                    let msg = item.context("WebSocket ended")??;
                    last_inbound = Clock::now();
                    let data = match msg {
                        Message::Binary(data) => data,
                        Message::Close(_) => return Ok(()),
                        _ => continue,
                    };
                    let mut frame = Frame::decode(&*data)?;
                    match (frame.method, frame.header("type")) {
                        (0, Some("pong")) => {
                            if let Some(payload) = frame.payload.filter(|p| !p.is_empty()) {
                                *cfg = serde_json::from_slice(&payload)?;
                                next_ping = Clock::now() + cfg.heartbeat();
                            }
                        }
                        (1, Some("event")) => {
                            let Some(payload) = fragments.assemble(&mut frame)? else { continue };
                            let start = Instant::now();
                            let code = if self.forward_event(id, &account.app_id, &payload, tx).is_ok() { 200 } else { 500 };
                            frame.headers.push(Header::new("biz_rt", start.elapsed().as_millis()));
                            frame.payload = Some(serde_json::to_vec(&json!({"code":code}))?);
                            timeout(Duration::from_secs(10), ws.send(Message::Binary(frame.encode_to_vec()))).await??;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn forward_event(
        &self,
        id: &str,
        app_id: &str,
        payload: &[u8],
        tx: &mpsc::Sender<InboundEvent>,
    ) -> Result<()> {
        let event: Value = serde_json::from_slice(payload)?;
        if event.pointer("/header/event_type").and_then(Value::as_str)
            != Some("im.message.receive_v1")
            || event
                .pointer("/event/sender/sender_type")
                .and_then(Value::as_str)
                != Some("user")
            || event
                .pointer("/header/app_id")
                .and_then(Value::as_str)
                .is_some_and(|app| app != app_id)
        {
            return Ok(());
        }
        if let Some(msg) = self.parse_webhook_event(id, &event) {
            // If the hub queue is full, ask Lark to retry instead of acknowledging a lost event.
            tx.try_send(InboundEvent::Message(msg))
                .map_err(|_| anyhow!("inbound queue unavailable"))?;
        }
        Ok(())
    }
}
