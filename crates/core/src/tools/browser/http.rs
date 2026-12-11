use anyhow::{bail, ensure, Context, Result};
use reqwest::{header, Client, Url};
use serde_json::Value;
use std::{io::Read, time::Duration};

#[derive(Clone)]
pub(crate) struct Backend {
    pub(super) base: String,
    pub(super) host_task: Option<i64>,
    pub(super) timeout: Duration,
    client: Client,
}

impl Backend {
    pub(super) fn new(base: &str, host_task: Option<i64>) -> Result<Self> {
        let url = Url::parse(base.trim()).context("Invalid dsb endpoint")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Expected a dsb HTTP(S) endpoint without credentials, query or fragment"
        );
        Ok(Self {
            base: url.as_str().trim_end_matches('/').to_owned(),
            host_task,
            timeout: Duration::from_secs(300),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()?,
        })
    }

    pub(crate) fn discover() -> Result<Self> {
        fn env(key: &str) -> Option<String> {
            std::env::var(key).ok().filter(|s| !s.is_empty())
        }
        let task = env("DSB_TASK_ID")
            .map(|s| super::binding::number(&Value::String(s)))
            .transpose()?;
        if let Some(base) = env("DSB_BASE_URL") {
            return Self::new(&base, task);
        }
        let config = dirs::home_dir()
            .map(|p| p.join(".dsb/config.json"))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default();
        let base = endpoint(env("DSB_HOST"), env("DSB_PORT"), &config)?;
        Self::new(&base, task)
    }

    pub(crate) async fn reachable(&self) -> bool {
        self.request(None, Duration::from_millis(350))
            .await
            .is_ok_and(|v| v["ok"] == true && v["data"]["name"] == "playwright-server")
    }

    pub(crate) async fn probe() -> Option<Self> {
        let backend = Self::discover().ok()?;
        backend.reachable().await.then_some(backend)
    }

    pub(super) async fn request(&self, body: Option<Value>, timeout: Duration) -> Result<Value> {
        let limit = if body.is_some() {
            16 * 1024 * 1024
        } else {
            16 * 1024
        };
        let request = match body {
            Some(body) => self
                .client
                .post(format!("{}/playwright/command", self.base))
                .json(&body),
            None => self.client.get(format!("{}/playwright/health", self.base)),
        };
        let mut response = request
            .timeout(timeout)
            .header(header::ACCEPT_ENCODING, "gzip")
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.status().is_success(),
            "Unexpected dsb HTTP status {}",
            response.status()
        );
        let gzip = match response
            .headers()
            .get(header::CONTENT_ENCODING)
            .map(|v| v.to_str())
            .transpose()?
        {
            Some("gzip") => true,
            Some("identity") | None => false,
            _ => bail!("Unsupported dsb content encoding"),
        };
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= limit,
                "dsb response exceeds {limit} bytes"
            );
            bytes.extend_from_slice(&chunk);
        }
        if gzip {
            let mut decoded = Vec::new();
            flate2::read::GzDecoder::new(bytes.as_slice())
                .take(limit as u64 + 1)
                .read_to_end(&mut decoded)?;
            ensure!(
                decoded.len() <= limit,
                "Decoded dsb response exceeds {limit} bytes"
            );
            bytes = decoded;
        }
        Ok(serde_json::from_slice(&bytes).context("Invalid dsb JSON")?)
    }
}

pub(super) fn endpoint(
    host: Option<String>,
    port: Option<String>,
    config: &Value,
) -> Result<String> {
    let configured = config["port"].as_u64().filter(|&p| p != 0).unwrap_or(10049);
    let port = match port.map(|s| s.parse::<u16>()) {
        Some(Ok(p)) => p,
        Some(Err(e)) if host.is_none() => return Err(e).context("Invalid DSB_PORT"),
        _ => u16::try_from(configured).context("Invalid configured dsb port")?,
    };
    let host = host
        .as_deref()
        .or(config["host"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("localhost");
    ensure!(
        !host.contains(['/', '@', '?', '#', '\\']),
        "Invalid dsb host"
    );
    Ok(if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    })
}
