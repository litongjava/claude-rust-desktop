//! Built-in IM channel implementations adhering to [`crate::channel::ImChannel`].
//!
//! Built-in channels:
//! - `wechat`   — Tencent WeChat iLink (QR login + long-poll + encrypted CDN)
//! - `feishu`   — Feishu Open Platform (CN: `open.feishu.cn`)
//! - `lark`     — Lark Open Platform (Global: `open.larksuite.com`)
//! - `dingtalk` — DingTalk Open Platform / Robot
//! - `telegram` — Telegram Bot API (long-poll + inline keyboard buttons + live edit)

pub mod dingtalk;
pub mod feishu;
pub mod telegram;
pub mod wechat;
