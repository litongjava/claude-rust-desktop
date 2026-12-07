//! Protocol constants and version encoding for Tencent WeChat iLink.

use std::time::Duration;

/// Fixed login entry host; confirmed logins return a per-account `baseurl`.
pub const FIXED_BASE_URL: &str = "https://ilinkai.weixin.qq.com";

/// Default CDN base URL for encrypted media upload and download.
pub const CDN_BASE_URL: &str = "https://novac2c.cdn.weixin.qq.com/c2c";

/// iLink application ID header (`iLink-App-Id`).
pub const APP_ID: &str = "bot";

/// Default bot type query parameter for `get_bot_qrcode`.
pub const DEFAULT_BOT_TYPE: &str = "3";

/// Default `base_info.bot_agent` identifier.
pub const DEFAULT_BOT_AGENT: &str = "deepseek-code-im/3.1.0";

/// Default channel version (`2.4.10` → `132106`).
/// Runtime-overridable via `DEEPSEEK_CODE_WECHAT_ILINK_VERSION` so version-floor
/// bumps never require recompiling the binary.
pub const DEFAULT_CHANNEL_VERSION: &str = "2.4.10";
pub const CHANNEL_VERSION_ENV: &str = "DEEPSEEK_CODE_WECHAT_ILINK_VERSION";

/// Resolve the active iLink channel version string (env override or default).
pub fn channel_version() -> String {
    std::env::var(CHANNEL_VERSION_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CHANNEL_VERSION.to_string())
}

/// Encode `"major.minor.patch"` into the uint32 expected by `iLink-App-ClientVersion`.
/// Example: `"2.4.10"` -> `(2 << 16) | (4 << 8) | 10 = 132106`.
pub fn encode_client_version(version: &str) -> u32 {
    let mut parts = version.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(2);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(4);
    let patch: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(10);
    ((major & 0xff) << 16) | ((minor & 0xff) << 8) | (patch & 0xff)
}

/// Timeouts matching `dsh-wechat` / `openclaw-weixin`.
pub const DEFAULT_LONG_POLL_TIMEOUT_MS: u64 = 35_000;
pub const LONG_POLL_CLIENT_SLACK: Duration = Duration::from_secs(5);
pub const QR_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
pub const QR_STATUS_TIMEOUT: Duration = Duration::from_secs(35);
pub const SEND_TIMEOUT: Duration = Duration::from_secs(15);
pub const UPLOAD_URL_TIMEOUT: Duration = Duration::from_secs(15);
pub const CONFIG_TIMEOUT: Duration = Duration::from_secs(10);
pub const NOTIFY_STOP_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Retry / backoff & session pause parameters.
pub const MAX_QR_REFRESH: usize = 3;
pub const MAX_VERIFY_ATTEMPTS: usize = 3;
pub const MAX_CONSECUTIVE_FAILURES: u32 = 3;
pub const RETRY_DELAY: Duration = Duration::from_secs(2);
pub const BACKOFF_DELAY: Duration = Duration::from_secs(30);
pub const SESSION_PAUSE_DURATION: Duration = Duration::from_secs(60 * 60);

/// iLink error codes.
pub const STALE_TOKEN_ERRCODE: i64 = -14;
pub const PREPARE_FAILED_ERRCODE: i64 = -2;

/// Measured per-`context_token` outbound message quota.
pub const QUOTA_PER_TOKEN: u32 = 10;
pub const QUOTA_WARN_AT: u32 = 8;

/// Max media size (100 MB).
pub const MAX_MEDIA_BYTES: u64 = 100 * 1024 * 1024;

/// Max outbound text length per message before splitting by paragraph.
pub const MAX_TEXT_CHARS: usize = 4_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_client_version_correctly() {
        assert_eq!(encode_client_version("2.4.10"), 132_106);
        assert_eq!(encode_client_version("2.4.6"), 132_102);
    }
}
