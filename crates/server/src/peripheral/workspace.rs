use super::{MagicRequest, Request};
use deepseek_code_core::{runtime::canonical_path, services::remote_access::SshOperation};
use std::path::{Path, PathBuf};

impl Request {
    /// Resolve local inputs before dispatch, so the service uses the path that
    /// was checked (including for relative inputs), not the server process cwd.
    pub(crate) fn confine_paths(&mut self, workspace: &Path) -> Result<(), PathBuf> {
        let root = workspace.canonicalize().map_err(|_| workspace.to_owned())?;
        let resolve = |path: &Path| {
            canonical_path(&root.join(path))
                .filter(|p| p.starts_with(&root))
                .ok_or_else(|| path.to_owned())
        };
        match self {
            Self::ProjectScaffold {
                parent,
                template_file,
                ..
            } => {
                *parent = resolve(parent)?;
                if let Some(file) = template_file {
                    *file = resolve(file)?;
                }
            }
            Self::SshOperation {
                config, operation, ..
            } => {
                for file in [&mut config.private_key_path, &mut config.known_hosts_path]
                    .into_iter()
                    .flatten()
                {
                    *file = resolve(file)?;
                }
                if let SshOperation::Upload { local, .. } | SshOperation::Download { local, .. } =
                    operation
                {
                    *local = resolve(local)?;
                }
            }
            Self::SkillImportLegacy { source, .. }
            | Self::SessionImport { source, .. }
            | Self::AgentImportLegacy { source, .. }
            | Self::TeamImport { source, .. }
            | Self::Magic {
                operation: MagicRequest::ImportLegacy { source, .. }, ..
            } => {
                *source = resolve(source)?;
            }
            Self::PluginImportLegacy { source, .. } => {
                *source = resolve(Path::new(source))?.to_string_lossy().into_owned();
            }
            Self::PluginInstall { source, .. } | Self::PluginSearch { registry: source, .. }
                if !source.starts_with("https://") && !source.starts_with("http://") => {
                *source = resolve(Path::new(source))?.to_string_lossy().into_owned();
            }
            // Magic Check resolves its file against the selected project's root
            // in core. HTTP endpoints and the remote half of SCP are not local files.
            _ => {}
        }
        Ok(())
    }
}
