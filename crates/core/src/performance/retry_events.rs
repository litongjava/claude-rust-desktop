//! Safe per-attempt diagnostics and cancellable reconnect notices.
use super::{ApiError, RequestFailure};
use crate::native_engine::tool_loop::EngineEvent;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc;

tokio::task_local! { static EVENTS: mpsc::Sender<EngineEvent>; }

pub async fn scope<F: std::future::Future>(
    sender: mpsc::Sender<EngineEvent>,
    future: F,
) -> F::Output {
    EVENTS.scope(sender, future).await
}

pub(super) fn sender() -> Option<mpsc::Sender<EngineEvent>> {
    EVENTS.try_with(Clone::clone).ok()
}

pub fn delay(attempts: u32, retry_after: Option<Duration>) -> Duration {
    retry_after
        .unwrap_or_else(|| {
            Duration::from_millis(
                crate::config::OrchestrationConfig::retry_base_backoff_ms()
                    .saturating_mul(1u64 << attempts.saturating_sub(1).min(16)),
            )
        })
        .min(Duration::from_secs(300))
}

pub fn notice(retry: u32, wait: Duration, server: bool) -> String {
    notice_for(retry, wait, server, None, None)
}

pub fn notice_for(
    retry: u32,
    wait: Duration,
    server: bool,
    target_url: Option<&str>,
    proxy_url: Option<&str>,
) -> String {
    notice_in_language(
        crate::config::ui_language::is_chinese(),
        retry,
        wait,
        server,
        target_url,
        proxy_url,
    )
}

pub fn notice_in_language(
    chinese: bool,
    retry: u32,
    wait: Duration,
    server: bool,
    target_url: Option<&str>,
    proxy_url: Option<&str>,
) -> String {
    let target = target_url.filter(|s| !s.is_empty());
    let proxy = proxy_url.filter(|s| !s.is_empty());
    let secs = wait.as_secs_f64();
    if chinese {
        let reconnect = if retry == 1 {
            "正在重连".to_owned()
        } else {
            format!("第{retry}次重连")
        };
        let detail = match (proxy, target) {
            (Some(proxy), Some(target)) => format!("（代理 {proxy} 失败，目标 {target}）"),
            (Some(proxy), None) => format!("（代理 {proxy} 失败）"),
            (None, Some(target)) => format!("（{target} 请求失败）"),
            (None, None) => String::new(),
        };
        let source = if server {
            "，服务端 Retry-After 指定等待"
        } else {
            "，等待"
        };
        format!("{reconnect}{detail}{source} {secs} 秒后再请求，可取消。")
    } else {
        let reconnect = if retry == 1 {
            "Reconnecting".to_owned()
        } else {
            format!("Reconnect #{retry}")
        };
        let detail = match (proxy, target) {
            (Some(proxy), Some(target)) => format!(" (proxy {proxy} failed for {target})"),
            (Some(proxy), None) => format!(" (proxy {proxy} failed)"),
            (None, Some(target)) => format!(" ({target} failed)"),
            (None, None) => String::new(),
        };
        let source = if server {
            ", waiting per server Retry-After for"
        } else {
            ", waiting"
        };
        format!("{reconnect}{detail}{source} {secs}s before retrying (cancellable).")
    }
}

pub(super) fn safe_failure(error: &anyhow::Error, attempts: u32) -> Value {
    let mut failure = RequestFailure::from_error(error, attempts).as_json();
    if let Some(api) = super::request_failure::find_in_chain::<ApiError>(error) {
        // The correlation ID and provider code were validated at the response
        // boundary, before the free text was reduced, so they survive here.
        failure["cause"] = json!(format!("HTTP {}; remote text omitted", api.status));
        failure["serverRequestId"] = json!(api.server_request_id);
        failure["remoteCode"] = json!(api.remote_code);
    }
    failure
}

pub async fn emit(
    budget: &super::AttemptBudget,
    outcome: &str,
    failure: Option<Value>,
    wait: Option<Duration>,
    server: bool,
    elapsed_ms: Option<u64>,
) {
    let attempts = budget.used();
    let target_url = failure
        .as_ref()
        .and_then(|value| value["targetUrl"].as_str())
        .map(str::to_owned);
    let proxy_url = failure
        .as_ref()
        .and_then(|value| value["proxyUrl"].as_str())
        .map(str::to_owned);
    let event = json!({"type":"request_attempt", "requestId":budget.id,
        "timestampMs":chrono::Utc::now().timestamp_millis(), "attempts":attempts,
        "retries":attempts.saturating_sub(1), "maxAttempts":budget.max(),
        "outcome":outcome, "failure":failure, "elapsedMs":elapsed_ms,
        "waitMs":wait.map(|d| d.as_millis() as u64), "retryAfter":server,
        "message":wait.map(|d| notice_for(attempts, d, server, target_url.as_deref(), proxy_url.as_deref()))});
    tracing::info!(event = %event, "Model request attempt");
    if let Some(sender) = &budget.events {
        let _ = sender.send(EngineEvent::RequestAttempt(event)).await;
    }
}

/// The user-visible message shown before the single post-content replacement.
pub fn post_content_notice() -> String {
    crate::config::ui_language::text(
        "Model output was interrupted after content started; discarded uncommitted partial output and will retry this step once (cancellable).",
        "模型输出在内容之后中断，已丢弃本步未提交的部分输出，将重试一次该步骤，可取消。",
    )
    .to_owned()
}

/// One non-terminal notice before the replacement POST.
///
/// It takes the stalled request's own ID rather than a retry budget's, so the
/// abandoned snapshot and the notice agree, and it emits no terminal result:
/// the step continues under the same logical response start.
pub async fn emit_post_content_retry(
    sender: mpsc::Sender<EngineEvent>,
    request_id: &str,
    attempts: u32,
    failure: Value,
    wait: Duration,
) {
    let event = json!({"type":"request_attempt", "requestId":request_id,
        "timestampMs":chrono::Utc::now().timestamp_millis(), "attempts":attempts,
        "retries":attempts.saturating_sub(1), "maxAttempts":attempts,
        "outcome":"post_content_retry", "failure":failure, "elapsedMs":null,
        "waitMs":wait.as_millis() as u64, "retryAfter":false,
        "message": post_content_notice()});
    tracing::info!(event = %event, "Model request attempt");
    let _ = sender.send(EngineEvent::RequestAttempt(event)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_supports_chinese_and_english_with_target_and_proxy() {
        let zh_target = notice_in_language(
            true,
            1,
            Duration::from_secs(2),
            false,
            Some("https://api.example.com"),
            None,
        );
        assert_eq!(
            zh_target,
            "正在重连（https://api.example.com 请求失败），等待 2 秒后再请求，可取消。"
        );

        let zh_proxy = notice_in_language(
            true,
            2,
            Duration::from_secs(4),
            false,
            Some("https://api.example.com"),
            Some("http://127.0.0.1:7890"),
        );
        assert_eq!(
            zh_proxy,
            "第2次重连（代理 http://127.0.0.1:7890 失败，目标 https://api.example.com），等待 4 秒后再请求，可取消。"
        );

        let en_target = notice_in_language(
            false,
            1,
            Duration::from_secs(2),
            false,
            Some("https://api.example.com"),
            None,
        );
        assert_eq!(
            en_target,
            "Reconnecting (https://api.example.com failed), waiting 2s before retrying (cancellable)."
        );

        let en_proxy = notice_in_language(
            false,
            3,
            Duration::from_secs(8),
            true,
            Some("https://api.example.com"),
            Some("http://127.0.0.1:7890"),
        );
        assert_eq!(
            en_proxy,
            "Reconnect #3 (proxy http://127.0.0.1:7890 failed for https://api.example.com), waiting per server Retry-After for 8s before retrying (cancellable)."
        );
    }
}
