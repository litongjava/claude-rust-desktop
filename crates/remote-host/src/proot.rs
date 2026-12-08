//! Optional PRoot + Ubuntu Linux rootfs extension for ds-go.
//!
//! By default ds-go runs natively with `deepseek-code-core`'s built-in `brush-shell`
//! (POSIX/Bash + GNU coreutils + findutils) and direct filesystem I/O, requiring no
//! PRoot or Ubuntu container. Users who need external Linux toolchains on Android
//! (`python3`, `git`, `node`, `apt`, etc.) can optionally install a PRoot binary +
//! Ubuntu rootfs and pass `--proot-bin` / `--proot-rootfs` (with `--features proot`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProotConfig {
    pub proot_bin: Option<PathBuf>,
    pub rootfs_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ProotExtension {
    config: ProotConfig,
}

impl ProotExtension {
    pub fn new(proot_bin: Option<PathBuf>, rootfs_dir: Option<PathBuf>) -> Self {
        Self {
            config: ProotConfig {
                proot_bin,
                rootfs_dir,
            },
        }
    }

    /// True only when compiled with `--features proot`, running on Linux/Android,
    /// and both the PRoot binary and Ubuntu rootfs directory exist on disk.
    pub fn is_ready(&self) -> bool {
        #[cfg(all(feature = "proot", any(target_os = "android", target_os = "linux")))]
        {
            let bin_ok = self
                .config
                .proot_bin
                .as_ref()
                .is_some_and(|p| p.is_file());
            let rootfs_ok = self
                .config
                .rootfs_dir
                .as_ref()
                .is_some_and(|p| p.is_dir());
            bin_ok && rootfs_ok
        }
        #[cfg(not(all(feature = "proot", any(target_os = "android", target_os = "linux"))))]
        {
            false
        }
    }

    pub fn feature_compiled() -> bool {
        cfg!(feature = "proot")
    }

    pub fn platform_supported() -> bool {
        cfg!(any(target_os = "android", target_os = "linux"))
    }

    pub fn status_json(&self) -> Value {
        json!({
            "optional": true,
            "featureCompiled": Self::feature_compiled(),
            "platformSupported": Self::platform_supported(),
            "ready": self.is_ready(),
            "prootBin": self.config.proot_bin.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "rootfsDir": self.config.rootfs_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "builtinShell": "brush-core",
        })
    }

    /// Builds a PRoot command that binds `workspace_dir` to `/workspace` inside the
    /// Ubuntu rootfs and executes `command` via `/bin/bash -lc`.
    #[cfg(all(feature = "proot", any(target_os = "android", target_os = "linux")))]
    pub fn build_command(
        &self,
        workspace_dir: &Path,
        command: &str,
    ) -> anyhow::Result<tokio::process::Command> {
        let proot_bin = self
            .config
            .proot_bin
            .as_ref()
            .filter(|p| p.is_file())
            .ok_or_else(|| anyhow::anyhow!("PRoot binary not configured or missing"))?;
        let rootfs_dir = self
            .config
            .rootfs_dir
            .as_ref()
            .filter(|p| p.is_dir())
            .ok_or_else(|| anyhow::anyhow!("Ubuntu rootfs directory not configured or missing"))?;

        let mut cmd = tokio::process::Command::new(proot_bin);
        cmd.arg("-r")
            .arg(rootfs_dir)
            .arg("-b")
            .arg("/dev")
            .arg("-b")
            .arg("/proc")
            .arg("-b")
            .arg(format!("{}:/workspace", workspace_dir.display()))
            .arg("-w")
            .arg("/workspace")
            .arg("/usr/bin/env")
            .arg("-i")
            .arg("HOME=/root")
            .arg("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
            .arg("/bin/bash")
            .arg("-lc")
            .arg(command);
        Ok(cmd)
    }

    #[cfg(not(all(feature = "proot", any(target_os = "android", target_os = "linux"))))]
    #[allow(dead_code)]
    pub fn build_command(
        &self,
        _workspace_dir: &Path,
        _command: &str,
    ) -> anyhow::Result<tokio::process::Command> {
        anyhow::bail!(
            "PRoot + Ubuntu extension is not enabled on this build/platform; using built-in brush-shell"
        )
    }
}
