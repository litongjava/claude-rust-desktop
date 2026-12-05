//! Built-in WeChat (iLink) channel implementation for `deepseek-code-im`.
//!
//! Implements the Tencent iLink bot protocol (aligned with `dsh-wechat` /
//! `@tencent-weixin/openclaw-weixin@2.4.10`):
//! - QR code login with `local_token_list`, `redirect_host`, and `verify_code`
//! - Long-poll `getupdates` with cursor persistence and `-14` 1-hour cooldown
//! - Outbound `sendmessage` with `context_token` + 10-message quota tracking
//! - AES-128-ECB encrypted CDN media upload (`x-encrypted-param`) & download
//! - Periodic `getconfig` + `sendtyping` refresh and `notifystop` shutdown

pub mod channel;
pub mod constants;
pub mod crypto;
pub mod http;
pub mod login;
pub mod media;
pub mod quota;
pub mod types;

pub use channel::WeChatChannel;
pub use login::{render_qr_svg, render_qr_terminal};
pub use types::WeChatAccount;
