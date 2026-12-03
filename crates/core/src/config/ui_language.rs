//! User-facing messages follow the application preference, then the OS locale.
use std::sync::atomic::{AtomicU8, Ordering};

const UNSET: u8 = 0;
const ENGLISH: u8 = 1;
const CHINESE: u8 = 2;

static CACHED: AtomicU8 = AtomicU8::new(UNSET);

/// Supported values for `config.language` in the CLI.
pub const CHOICES: [&str; 3] = ["auto", "en", "zh"];

/// Normalize a stored or user-entered language preference for display.
pub fn display_value(setting: Option<&str>) -> String {
    match setting.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("auto" | "system") => "auto".to_owned(),
        Some(value) => value.to_owned(),
    }
}

/// Validate and normalize a language preference for persistence (`None` means auto).
pub fn normalize_setting(raw: &str) -> anyhow::Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
        return Ok(None);
    }
    if trimmed.eq_ignore_ascii_case("en") || trimmed.to_ascii_lowercase().starts_with("en-") {
        return Ok(Some("en".to_owned()));
    }
    if trimmed.eq_ignore_ascii_case("zh") || trimmed.to_ascii_lowercase().starts_with("zh-") {
        return Ok(Some(if trimmed.eq_ignore_ascii_case("zh") {
            "zh".to_owned()
        } else {
            trimmed.to_owned()
        }));
    }
    anyhow::bail!("Unknown language '{trimmed}'; choose auto, en, or zh")
}

/// Update the active UI language immediately for the running process.
pub fn set_language(setting: Option<&str>) {
    let zh = is_chinese_for(setting);
    CACHED.store(if zh { CHINESE } else { ENGLISH }, Ordering::Release);
}

/// Whether user-facing CLI/core messages should use Chinese.
pub fn is_chinese() -> bool {
    match CACHED.load(Ordering::Acquire) {
        CHINESE => true,
        ENGLISH => false,
        _ => {
            let language = crate::runtime::resolve_default_data_dir()
                .ok()
                .and_then(|root| {
                    std::fs::read(
                        crate::data_layout::DataLayout::from_root(&root).config_file("config.json"),
                    )
                    .ok()
                })
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|value| value["language"].as_str().map(str::to_owned));
            let zh = is_chinese_for(language.as_deref());
            CACHED.store(if zh { CHINESE } else { ENGLISH }, Ordering::Release);
            zh
        }
    }
}

pub fn is_chinese_for(setting: Option<&str>) -> bool {
    select(setting, &system_language(), "en", "zh") == "zh"
}

pub fn text<'a>(english: &'a str, chinese: &'a str) -> &'a str {
    if is_chinese() {
        chinese
    } else {
        english
    }
}
fn select<'a>(setting: Option<&str>, system: &str, english: &'a str, chinese: &'a str) -> &'a str {
    let language = setting
        .filter(|s| !s.is_empty() && !matches!(*s, "system" | "auto"))
        .unwrap_or(system);
    if language.to_ascii_lowercase().starts_with("zh") {
        chinese
    } else {
        english
    }
}
#[cfg(windows)]
fn system_language() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, count: i32) -> i32;
    }
    let mut buffer = [0u16; 85];
    let count = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..count.saturating_sub(1).max(0) as usize])
}
#[cfg(not(windows))]
fn system_language() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "en".into())
}
#[cfg(test)]
mod tests {
    #[test]
    fn preference_overrides_system_and_auto_follows_it() {
        assert_eq!(super::select(Some("en"), "zh-CN", "en", "zh"), "en");
        assert_eq!(super::select(Some("zh-CN"), "en-US", "en", "zh"), "zh");
        assert_eq!(super::select(Some("system"), "zh-CN", "en", "zh"), "zh");
        assert_eq!(super::select(None, "en-US", "en", "zh"), "en");
    }
}
