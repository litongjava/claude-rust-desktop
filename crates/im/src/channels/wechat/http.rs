//! Low-level HTTP client & header construction for Tencent WeChat iLink.

use crate::channels::wechat::constants::{
    channel_version, encode_client_version, APP_ID, DEFAULT_BOT_AGENT, PREPARE_FAILED_ERRCODE,
    STALE_TOKEN_ERRCODE,
};
use crate::channels::wechat::types::BaseInfo;
use crate::{ImError, ImResult};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use rand::Rng;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::time::Duration;

#[derive(Clone)]
pub struct ILinkHttpClient {
    client: reqwest::Client,
}

impl ILinkHttpClient {
    pub fn new() -> ImResult<Self> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| ImError::Transport(format!("failed to build reqwest client: {e}")))?;
        Ok(Self { client })
    }

    pub fn raw(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn base_info() -> BaseInfo {
        BaseInfo {
            channel_version: channel_version(),
            bot_agent: DEFAULT_BOT_AGENT.to_string(),
        }
    }

    /// Build required iLink headers (`iLink-App-Id`, `iLink-App-ClientVersion`,
    /// `X-WECHAT-UIN`, and optional `AuthorizationType` + `Authorization`).
    pub fn build_headers(token: Option<&str>) -> ImResult<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("ilink-app-id"),
            HeaderValue::from_static(APP_ID),
        );

        let ver = encode_client_version(&channel_version()).to_string();
        headers.insert(
            HeaderName::from_static("ilink-app-clientversion"),
            HeaderValue::from_str(&ver)
                .map_err(|e| ImError::Protocol(format!("invalid client version header: {e}")))?,
        );

        let uin_num: u32 = rand::thread_rng().gen();
        let uin_b64 = BASE64.encode(uin_num.to_string().as_bytes());
        headers.insert(
            HeaderName::from_static("x-wechat-uin"),
            HeaderValue::from_str(&uin_b64)
                .map_err(|e| ImError::Protocol(format!("invalid uin header: {e}")))?,
        );

        if let Some(tok) = token {
            headers.insert(
                HeaderName::from_static("authorizationtype"),
                HeaderValue::from_static("ilink_bot_token"),
            );
            let bearer = format!("Bearer {tok}");
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&bearer)
                    .map_err(|e| ImError::Protocol(format!("invalid bearer token: {e}")))?,
            );
        }

        Ok(headers)
    }

    /// POST JSON to `{base_url}/{path}` with iLink headers and timeout.
    pub async fn post_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        base_url: &str,
        path: &str,
        token: Option<&str>,
        body: &Req,
        timeout: Duration,
    ) -> ImResult<Resp> {
        let url = join_url(base_url, path);
        let headers = Self::build_headers(token)?;
        let resp = self
            .client
            .post(&url)
            .headers(headers)
            .timeout(timeout)
            .json(body)
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("POST {path} failed: {e}")))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ImError::Transport(format!("read response {path} failed: {e}")))?;

        if !status.is_success() {
            return Err(ImError::Transport(format!(
                "POST {path} returned HTTP {}: {}",
                status.as_u16(),
                truncate_err(&text)
            )));
        }

        serde_json::from_str::<Resp>(&text).map_err(|e| {
            ImError::Protocol(format!(
                "POST {path} JSON decode failed: {e}; body={}",
                truncate_err(&text)
            ))
        })
    }

    /// GET JSON from `{base_url}/{path}` with iLink headers and timeout.
    pub async fn get_json<Resp: DeserializeOwned>(
        &self,
        base_url: &str,
        path: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> ImResult<Resp> {
        let url = join_url(base_url, path);
        let headers = Self::build_headers(token)?;
        let resp = self
            .client
            .get(&url)
            .headers(headers)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| ImError::Transport(format!("GET {path} failed: {e}")))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ImError::Transport(format!("read response {path} failed: {e}")))?;

        if !status.is_success() {
            return Err(ImError::Transport(format!(
                "GET {path} returned HTTP {}: {}",
                status.as_u16(),
                truncate_err(&text)
            )));
        }

        serde_json::from_str::<Resp>(&text).map_err(|e| {
            ImError::Protocol(format!(
                "GET {path} JSON decode failed: {e}; body={}",
                truncate_err(&text)
            ))
        })
    }
}

/// Inspect iLink's HTTP-200 business error code (`errcode ?? ret`).
/// For `sendmessage`, `-14` and `-2` (`prepare failed`) mean the reply window closed.
pub fn check_send_status(
    ret: Option<i64>,
    errcode: Option<i64>,
    errmsg: Option<&str>,
) -> ImResult<()> {
    let code = errcode.or(ret).unwrap_or(0);
    if code == 0 {
        return Ok(());
    }
    let msg = errmsg.unwrap_or("unknown iLink error").to_string();
    if code == STALE_TOKEN_ERRCODE || code == PREPARE_FAILED_ERRCODE {
        return Err(ImError::ReplyWindowClosed(format!(
            "code={code} ({msg})"
        )));
    }
    Err(ImError::Protocol(format!(
        "iLink sendmessage refused: code={code} ({msg})"
    )))
}

/// Inspect iLink's business error code for `getupdates` / `getconfig` / `getuploadurl`.
pub fn check_api_status(
    op: &str,
    ret: Option<i64>,
    errcode: Option<i64>,
    errmsg: Option<&str>,
) -> ImResult<()> {
    let code = errcode.or(ret).unwrap_or(0);
    if code == 0 {
        return Ok(());
    }
    let msg = errmsg.unwrap_or("unknown iLink error").to_string();
    if code == STALE_TOKEN_ERRCODE {
        return Err(ImError::SessionExpired {
            code: Some(code),
            message: format!("{op}: {msg}"),
        });
    }
    Err(ImError::Protocol(format!(
        "iLink {op} error: code={code} ({msg})"
    )))
}

pub fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

fn truncate_err(s: &str) -> &str {
    let end = s.char_indices().nth(240).map(|(i, _)| i).unwrap_or(s.len());
    &s[..end]
}
