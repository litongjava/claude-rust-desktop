//! Built-in IM channel implementations adhering to [`crate::channel::ImChannel`].
//!
//! Built-in channels:
//! - `wechat`   — Tencent WeChat iLink (QR login + long-poll + encrypted CDN)
//! - `feishu`   — Feishu Open Platform (CN: `open.feishu.cn`)
//! - `lark`     — Lark Open Platform (Global: `open.larksuite.com`)
//! - `dingtalk` — DingTalk Open Platform / Robot
//! - `telegram` — Telegram Bot API (long-poll + inline keyboard buttons + live edit)
//! - `slack`    — Slack Socket Mode (Block Kit buttons + live edit)
//! - `qq`       — QQ Open Platform bot gateway (QR bind with mobile QQ)

pub mod dingtalk;
pub mod feishu;
pub mod qq;
pub mod slack;
pub mod telegram;
pub mod wechat;

/// Every built-in channel id, in display order.
pub const BUILTIN_CHANNELS: &[&str] = &[
    "wechat", "feishu", "lark", "dingtalk", "telegram", "slack", "qq",
];

/// The channel id an alias names (`weixin` → `wechat`, `tg` → `telegram`),
/// lowercased; unknown names pass through for the caller to reject.
pub fn normalize_channel_id(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "weixin" => "wechat".into(),
        "tg" => "telegram".into(),
        "tencent-qq" | "qqbot" => "qq".into(),
        other => other.into(),
    }
}

/// True for a built-in channel id (after [`normalize_channel_id`]).
pub fn is_builtin(id: &str) -> bool {
    BUILTIN_CHANNELS.contains(&id)
}
