use crate::services::shell_settings::{document, save_document};
use anyhow::{ensure, Context, Result};
use std::path::Path;

pub const KEY: &str = "assistant_name";
pub const DEFAULT: &str = "deepseek code";

pub(crate) fn normalized(value: &str) -> Result<&str> {
    ensure!(
        !value.contains(char::is_control) && !value.contains(['\u{2028}', '\u{2029}']),
        "assistant_name must be a single line without control characters"
    );
    Ok(value.trim())
}

pub fn load(root: &Path) -> Result<String> {
    let settings = document(root)?;
    let Some(value) = settings.get(KEY) else {
        return Ok(DEFAULT.into());
    };
    let value = normalized(value.as_str().context("assistant_name must be a string")?)?;
    Ok(if value.is_empty() { DEFAULT } else { value }.into())
}

pub fn set(root: &Path, value: &str) -> Result<()> {
    let value = normalized(value)?;
    let mut settings = document(root)?;
    if value.is_empty() {
        if settings
            .as_object_mut()
            .and_then(|fields| fields.remove(KEY))
            .is_none()
        {
            return Ok(());
        }
    } else {
        settings[KEY] = value.into();
    }
    save_document(root, &settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assistant_name_defaults_round_trips_and_resets_without_changing_other_settings() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path();
        assert_eq!(load(root).unwrap(), "deepseek code");
        let original = json!({"spinnerTipsEnabled": false, "shell": {"toolDefault": "zsh"}});
        save_document(root, &original).unwrap();
        set(root, "  星河 助手  ").unwrap();
        assert_eq!(load(root).unwrap(), "星河 助手");
        assert!(set(root, "a\nb").is_err());
        assert_eq!(load(root).unwrap(), "星河 助手");
        set(root, "").unwrap();
        assert_eq!(load(root).unwrap(), DEFAULT);
        assert_eq!(document(root).unwrap(), original);
    }

    #[test]
    fn assistant_name_reads_hand_edited_settings() {
        let data = tempfile::tempdir().unwrap();
        for (value, expected) in [("  ", DEFAULT), ("  My Helper  ", "My Helper")] {
            save_document(data.path(), &json!({"assistant_name": value})).unwrap();
            assert_eq!(load(data.path()).unwrap(), expected);
        }
        for value in [
            json!(false),
            json!("first\u{2028}second"),
            json!("\u{1b}[31m"),
        ] {
            save_document(data.path(), &json!({"assistant_name": value})).unwrap();
            assert!(load(data.path()).is_err());
        }
    }
}
