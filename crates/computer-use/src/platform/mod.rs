//! Platform backend selection.

use crate::contract::PlatformBackend;
use std::sync::Arc;

#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub mod windows_desktop;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

pub mod unsupported;

pub fn default_backend() -> Arc<dyn PlatformBackend> {
    #[cfg(windows)]
    {
        Arc::new(windows::WindowsBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::LinuxBackend::new())
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacOsBackend::new())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Arc::new(unsupported::UnsupportedBackend)
    }
}
