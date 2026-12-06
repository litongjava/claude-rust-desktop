//! WeChat iLink QR code login state machine & QR rendering (SVG for Desktop, Unicode for CLI).

use crate::i18n::t;
use crate::channel::{AuthState, LoginSession};
use crate::channels::wechat::constants::{
    DEFAULT_BOT_TYPE, DEFAULT_LOGIN_TIMEOUT, FIXED_BASE_URL, MAX_QR_REFRESH, MAX_VERIFY_ATTEMPTS,
    QR_FETCH_TIMEOUT, QR_STATUS_TIMEOUT,
};
use crate::channels::wechat::http::ILinkHttpClient;
use crate::channels::wechat::types::{GetQrCodeResponse, GetQrStatusResponse, WeChatAccount};
use crate::state::{AccountRecord, ImStateStore};
use crate::{ImError, ImResult};
use chrono::Utc;
use qrcode::render::svg;
use qrcode::QrCode;
use serde_json::json;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Render a QR code string as an inline SVG (for Desktop web UI).
pub fn render_qr_svg(content: &str) -> Option<String> {
    let code = QrCode::new(content.as_bytes()).ok()?;
    let svg_str = code
        .render::<svg::Color>()
        .min_dimensions(220, 220)
        .dark_color(svg::Color("#111111"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Some(svg_str)
}

/// Render a QR code string as compact Unicode half-block art (for `dcl im login wechat`).
pub fn render_qr_terminal(content: &str) -> Option<String> {
    let code = QrCode::new(content.as_bytes()).ok()?;
    let art = code
        .render::<qrcode::render::unicode::Dense1x2>()
        .dark_color(qrcode::render::unicode::Dense1x2::Light)
        .light_color(qrcode::render::unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    Some(art)
}

/// Spawn an asynchronous iLink QR login session.
///
/// Emits [`AuthState`] transitions on `LoginSession.events`:
/// `QrReady` → `QrScanned` → (`VerifyCodeRequired`?) → `Connected` | `Error`.
/// On `Connected`, persists the [`WeChatAccount`] into `state`.
pub fn spawn_qr_login(http: ILinkHttpClient, state: Arc<ImStateStore>) -> LoginSession {
    let (ev_tx, ev_rx) = mpsc::channel::<AuthState>(32);
    let (verify_tx, mut verify_rx) = mpsc::channel::<String>(8);
    let cancel = CancellationToken::new();
    let cancel_bg = cancel.clone();

    tokio::spawn(async move {
        if let Err(err) = run_login_loop(&http, &state, &ev_tx, &mut verify_rx, cancel_bg).await {
            let _ = ev_tx
                .send(AuthState::Error {
                    message: err.to_string(),
                })
                .await;
        }
    });

    LoginSession {
        session_id: uuid::Uuid::new_v4().to_string(),
        events: ev_rx,
        verify_tx: Some(verify_tx),
        cancel,
    }
}

async fn run_login_loop(
    http: &ILinkHttpClient,
    state: &Arc<ImStateStore>,
    ev_tx: &mpsc::Sender<AuthState>,
    verify_rx: &mut mpsc::Receiver<String>,
    cancel: CancellationToken,
) -> ImResult<()> {
    let deadline = Instant::now() + DEFAULT_LOGIN_TIMEOUT;
    let mut base_url = FIXED_BASE_URL.to_string();

    // Collect existing tokens (newest first) to prevent silent account takeover.
    let local_tokens: Vec<String> = state
        .list_channel_accounts("wechat")
        .await
        .into_iter()
        .filter_map(|a| serde_json::from_value::<WeChatAccount>(a.data).ok())
        .map(|a| a.bot_token)
        .take(10)
        .collect();

    let mut qr_refresh_count = 0usize;
    let mut qr = fetch_qr(http, &base_url, &local_tokens).await?;
    let _ = ev_tx
        .send(AuthState::QrReady {
            qr_svg: render_qr_svg(&qr.qrcode_img_content),
            qr_content: qr.qrcode_img_content.clone(),
        })
        .await;

    let mut verify_code: Option<String> = None;
    let mut verify_attempts = 0usize;
    let mut emitted_scanned = false;

    loop {
        if cancel.is_cancelled() {
            let _ = ev_tx
                .send(AuthState::Disconnected {
                    reason: Some("cancelled".into()),
                })
                .await;
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(ImError::AuthRequired(t("WeChat QR login timed out (5 minutes)", "微信扫码登录超时（5 分钟）").into()));
        }

        let mut path = format!(
            "ilink/bot/get_qrcode_status?qrcode={}",
            url_encode(&qr.qrcode)
        );
        if let Some(ref vc) = verify_code {
            path.push_str(&format!("&verify_code={}", url_encode(vc)));
        }

        let poll_fut =
            http.get_json::<GetQrStatusResponse>(&base_url, &path, None, QR_STATUS_TIMEOUT);
        let resp = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = ev_tx.send(AuthState::Disconnected { reason: Some("cancelled".into()) }).await;
                return Ok(());
            }
            res = poll_fut => match res {
                Ok(r) => r,
                Err(ImError::Transport(_)) => {
                    // Long-poll timeout is normal and treated as `wait`.
                    continue;
                }
                Err(e) => return Err(e),
            }
        };

        match resp.status.as_str() {
            "" | "wait" => {}
            "scaned" => {
                verify_code = None;
                if !emitted_scanned {
                    emitted_scanned = true;
                    let _ = ev_tx.send(AuthState::QrScanned).await;
                }
            }
            "scaned_but_redirect" => {
                if let Some(host) = resp.redirect_host.filter(|h| !h.is_empty()) {
                    base_url = format!("https://{host}");
                }
                if !emitted_scanned {
                    emitted_scanned = true;
                    let _ = ev_tx.send(AuthState::QrScanned).await;
                }
            }
            "need_verifycode" => {
                verify_attempts += 1;
                if verify_attempts > MAX_VERIFY_ATTEMPTS {
                    return Err(ImError::AuthRequired(t("Too many verification code attempts", "验证码尝试次数过多").into()));
                }
                let _ = ev_tx.send(AuthState::VerifyCodeRequired).await;
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    code = verify_rx.recv() => {
                        match code {
                            Some(c) if !c.trim().is_empty() => verify_code = Some(c.trim().to_string()),
                            _ => return Err(ImError::AuthRequired(t("No verification code received", "未收到验证码").into())),
                        }
                    }
                }
            }
            "verify_code_blocked" => {
                return Err(ImError::AuthRequired(
                    t("The verification code was blocked by risk control; try again later", "验证码已被风控拦截，请稍后重试").into(),
                ));
            }
            "expired" => {
                qr_refresh_count += 1;
                if qr_refresh_count > MAX_QR_REFRESH {
                    return Err(ImError::AuthRequired(
                        t("The QR code expired repeatedly; start the login again", "二维码连续过期，请重新发起登录").into(),
                    ));
                }
                emitted_scanned = false;
                verify_code = None;
                qr = fetch_qr(http, &base_url, &local_tokens).await?;
                let _ = ev_tx
                    .send(AuthState::QrReady {
                        qr_svg: render_qr_svg(&qr.qrcode_img_content),
                        qr_content: qr.qrcode_img_content.clone(),
                    })
                    .await;
            }
            "binded_redirect" => {
                // Existing local token is already bound; adopt newest local account if present.
                if let Some(existing) = state
                    .list_channel_accounts("wechat")
                    .await
                    .into_iter()
                    .next()
                {
                    let _ = ev_tx
                        .send(AuthState::Connected {
                            account_id: existing.account_id,
                            display_name: existing.display_name,
                        })
                        .await;
                    return Ok(());
                }
                return Err(ImError::AuthRequired(
                    t("This WeChat account is bound to another instance (binded_redirect)", "该微信已绑定其他实例（binded_redirect）").into(),
                ));
            }
            "confirmed" => {
                let bot_token = resp
                    .bot_token
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ImError::Protocol("confirmed login missing bot_token".into()))?;
                let account_id = resp
                    .ilink_bot_id
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                let acct_base = resp
                    .baseurl
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| base_url.clone());

                let account = WeChatAccount {
                    account_id: account_id.clone(),
                    bot_token,
                    base_url: acct_base,
                    ilink_user_id: resp.ilink_user_id.clone(),
                };
                let data = serde_json::to_value(&account).map_err(|e| {
                    ImError::Protocol(format!("serialize WeChatAccount failed: {e}"))
                })?;

                state
                    .save_account(AccountRecord {
                        channel_id: "wechat".into(),
                        account_id: account_id.clone(),
                        display_name: resp.ilink_user_id.clone(),
                        data,
                        updated_at: Utc::now(),
                    })
                    .await?;

                let _ = ev_tx
                    .send(AuthState::Connected {
                        account_id,
                        display_name: resp.ilink_user_id,
                    })
                    .await;
                return Ok(());
            }
            other => {
                tracing::debug!(module = "IM_WeChat", status = %other, "Unhandled QR login status");
            }
        }
    }
}

async fn fetch_qr(
    http: &ILinkHttpClient,
    base_url: &str,
    local_token_list: &[String],
) -> ImResult<GetQrCodeResponse> {
    let path = format!("ilink/bot/get_bot_qrcode?bot_type={DEFAULT_BOT_TYPE}");
    let body = json!({ "local_token_list": local_token_list });
    let resp: GetQrCodeResponse = http
        .post_json(base_url, &path, None, &body, QR_FETCH_TIMEOUT)
        .await?;
    if resp.qrcode.is_empty() || resp.qrcode_img_content.is_empty() {
        return Err(ImError::Protocol(format!(
            "get_bot_qrcode returned empty qrcode (errcode={:?}, errmsg={:?})",
            resp.errcode.or(resp.ret),
            resp.errmsg
        )));
    }
    Ok(resp)
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_qr_svg_and_terminal_art() {
        let svg = render_qr_svg("https://ilinkai.weixin.qq.com/qr/test").unwrap();
        assert!(svg.contains("<svg"));
        let term = render_qr_terminal("https://ilinkai.weixin.qq.com/qr/test").unwrap();
        assert!(term.lines().count() > 5);
    }
}
