//! User-wide transcript choices shared by live, pager and replay renderers.
use anyhow::{bail, ensure, Result};
use deepseek_code_core::runtime::RuntimePaths;
use serde_json::Value;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Presentation {
    pub e_ink: bool,
    pub compact: bool,
}

impl Presentation {
    fn from_settings(settings: &Value) -> Self {
        Self {
            e_ink: settings["colorScheme"] == "e-ink",
            compact: settings["toolDisplay"] == "compact",
        }
    }

    pub fn load(paths: &RuntimePaths) -> Result<Self> {
        Ok(Self::from_settings(&paths.user_settings()?))
    }

    pub fn color_scheme(self) -> &'static str {
        if self.e_ink {
            "e-ink"
        } else {
            "default"
        }
    }

    pub fn tool_display(self) -> &'static str {
        if self.compact {
            "compact"
        } else {
            "default"
        }
    }

    pub fn apply(self) {
        #[cfg(test)]
        if TEST_SETTINGS.get().is_some() {
            TEST_SETTINGS.set(Some(self));
            return;
        }
        ACTIVE.store(
            u8::from(self.e_ink) | (u8::from(self.compact) << 1),
            Ordering::Relaxed,
        );
    }
}

static ACTIVE: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! { static TEST_SETTINGS: std::cell::Cell<Option<Presentation>> = const { std::cell::Cell::new(None) }; }

pub(crate) fn current() -> Presentation {
    #[cfg(test)]
    if let Some(settings) = TEST_SETTINGS.get() {
        return settings;
    }
    let bits = ACTIVE.load(Ordering::Relaxed);
    Presentation {
        e_ink: bits & 1 != 0,
        compact: bits & 2 != 0,
    }
}

pub(crate) fn set(paths: &RuntimePaths, key: &str, value: &str) -> Result<()> {
    let (field, alternative) = match key {
        "color-scheme" => ("colorScheme", "e-ink"),
        "tool-display" => ("toolDisplay", "compact"),
        _ => bail!("Unknown presentation setting {key}"),
    };
    ensure!(
        value == "default" || value == alternative,
        "Usage: /config {key} default|{alternative}"
    );
    Presentation::from_settings(&paths.set_user_setting(field, value.into())?).apply();
    Ok(())
}

#[cfg(test)]
pub(crate) fn scoped(e_ink: bool, compact: bool) -> impl Drop {
    struct Restore(Option<Presentation>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_SETTINGS.set(self.0);
        }
    }
    Restore(TEST_SETTINGS.replace(Some(Presentation { e_ink, compact })))
}
