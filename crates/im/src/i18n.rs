//! Language of the replies the IM runtime writes itself (command output,
//! approval prompts, acknowledgements). The host passes its own language
//! check once at startup, so replies follow the app's language setting; the
//! check runs per reply, so a change made in the same process applies at
//! once. Without a host source the replies stay in Chinese.
use std::sync::OnceLock;

static SOURCE: OnceLock<fn() -> bool> = OnceLock::new();

/// Register the host's "use Chinese" check, e.g. the CLI language setting.
/// Only the first call takes effect.
pub fn set_language_source(is_chinese: fn() -> bool) {
    let _ = SOURCE.set(is_chinese);
}

pub fn is_chinese() -> bool {
    SOURCE.get().map_or(true, |source| source())
}

/// Pick the English or Chinese text.
pub fn t<'a>(english: &'a str, chinese: &'a str) -> &'a str {
    if is_chinese() {
        chinese
    } else {
        english
    }
}

/// `format!` in the active language: `tf!("English {x}", "中文 {x}", ...)`.
#[macro_export]
macro_rules! tf {
    ($en:literal, $zh:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::is_chinese() {
            format!($zh $(, $arg)*)
        } else {
            format!($en $(, $arg)*)
        }
    };
}
