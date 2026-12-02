//! Mode profiles stored in `<data dir>/config/modes.json`.
//!
//! A mode controls which MCP servers and skills are active during sessions.
//! The built-in `code` mode is always present and is the default mode; by
//! default it inherits all globally enabled MCP servers and skills so existing
//! behavior is preserved until customized or another mode is selected.
use crate::mcp::states::{self as mcp_states, McpState};
use crate::mcp::tool_executor::normalize_name;
use crate::skills::states::{self as skill_states, SkillState};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const DEFAULT_MODE_ID: &str = "code";
const FILE_NAME: &str = "modes.json";

fn default_mode_id() -> String {
    DEFAULT_MODE_ID.to_owned()
}

/// Which MCP servers or skills a mode enables.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ResourceFilter {
    /// Inherit all globally enabled resources.
    #[default]
    All,
    /// Enable only the listed resource IDs / skill names.
    Selected {
        #[serde(default)]
        items: Vec<String>,
    },
}

impl ResourceFilter {
    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    pub fn selected(items: impl IntoIterator<Item = String>) -> Self {
        let mut unique: Vec<String> = items
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        unique.sort();
        Self::Selected { items: unique }
    }

    pub fn selected_items(&self) -> Option<&[String]> {
        match self {
            Self::All => None,
            Self::Selected { items } => Some(items),
        }
    }

    pub fn allows_exact(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Selected { items } => items.iter().any(|item| item == name),
        }
    }

    pub fn allows_mcp_server(&self, server: &str) -> bool {
        match self {
            Self::All => true,
            Self::Selected { items } => {
                let target = normalize_name(server);
                items.iter().any(|item| normalize_name(item) == target)
            }
        }
    }

    fn normalize(&mut self) {
        if let Self::Selected { items } = self {
            let unique: BTreeSet<String> = items
                .drain(..)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            *items = unique.into_iter().collect();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub mcp_servers: ResourceFilter,
    #[serde(default)]
    pub skills: ResourceFilter,
}

impl ModeConfig {
    pub fn default_code() -> Self {
        Self {
            id: DEFAULT_MODE_ID.to_owned(),
            name: "Code".to_owned(),
            description: "Default coding mode".to_owned(),
            mcp_servers: ResourceFilter::All,
            skills: ResourceFilter::All,
        }
    }

    pub fn is_builtin(&self) -> bool {
        self.id == DEFAULT_MODE_ID
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModesStore {
    #[serde(default = "default_mode_id")]
    pub active_mode: String,
    #[serde(default)]
    pub modes: Vec<ModeConfig>,
}

impl Default for ModesStore {
    fn default() -> Self {
        Self {
            active_mode: DEFAULT_MODE_ID.to_owned(),
            modes: vec![ModeConfig::default_code()],
        }
    }
}

impl ModesStore {
    pub fn normalize(&mut self) {
        let mut seen = BTreeSet::new();
        let mut code_mode: Option<ModeConfig> = None;
        let mut custom = Vec::new();
        for mut mode in self.modes.drain(..) {
            mode.id = mode.id.trim().to_owned();
            if mode.id.is_empty() || !seen.insert(mode.id.clone()) {
                continue;
            }
            mode.name = mode.name.trim().to_owned();
            if mode.name.is_empty() {
                mode.name = mode.id.clone();
            }
            mode.description = mode.description.trim().to_owned();
            mode.mcp_servers.normalize();
            mode.skills.normalize();
            if mode.id == DEFAULT_MODE_ID {
                code_mode = Some(mode);
            } else {
                custom.push(mode);
            }
        }
        custom.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut result = Vec::with_capacity(1 + custom.len());
        result.push(code_mode.unwrap_or_else(ModeConfig::default_code));
        result.extend(custom);
        self.modes = result;

        let active = self.active_mode.trim();
        if !self.modes.iter().any(|m| m.id == active) {
            self.active_mode = DEFAULT_MODE_ID.to_owned();
        } else if self.active_mode != active {
            self.active_mode = active.to_owned();
        }
    }

    pub fn active(&self) -> &ModeConfig {
        self.modes
            .iter()
            .find(|m| m.id == self.active_mode)
            .or_else(|| self.modes.iter().find(|m| m.id == DEFAULT_MODE_ID))
            .expect("ModesStore always contains the built-in code mode")
    }

    pub fn get(&self, id: &str) -> Option<&ModeConfig> {
        self.modes.iter().find(|m| m.id == id)
    }

    pub fn find(&self, query: &str) -> Option<&ModeConfig> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        self.modes
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(q))
            .or_else(|| self.modes.iter().find(|m| m.name.eq_ignore_ascii_case(q)))
    }
}

/// Generate a clean mode ID from a display name.
pub fn slugify_id(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

/// Load modes from `<data dir>/config/modes.json`.
/// Missing, unreadable, or malformed files fall back cleanly to the default
/// `code` mode.
pub fn load(data_dir: &Path) -> ModesStore {
    let path = crate::data_layout::DataLayout::from_root(data_dir).config_file(FILE_NAME);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ModesStore::default(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Ignoring unreadable modes config");
            return ModesStore::default();
        }
    };
    let mut store: ModesStore = match serde_json::from_str(&text) {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Ignoring invalid modes config");
            return ModesStore::default();
        }
    };
    store.normalize();
    store
}

/// Atomically persist modes to `<data dir>/config/modes.json`.
pub fn save(data_dir: &Path, store: &ModesStore) -> Result<()> {
    let mut normalized = store.clone();
    normalized.normalize();
    let layout = crate::data_layout::DataLayout::from_root(data_dir);
    std::fs::create_dir_all(layout.config_root())
        .with_context(|| format!("Creating {}", layout.config_root().display()))?;
    let path = layout.config_file(FILE_NAME);
    let mut bytes = serde_json::to_vec_pretty(&normalized)?;
    bytes.push(b'\n');
    use std::io::Write;
    let mut staged = tempfile::NamedTempFile::new_in(layout.config_root())?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    staged
        .persist(&path)
        .map_err(|e| e.error)
        .with_context(|| format!("Writing {}", path.display()))?;
    Ok(())
}

pub fn active_mode(data_dir: &Path) -> ModeConfig {
    load(data_dir).active().clone()
}

pub fn active_mode_id(data_dir: &Path) -> String {
    load(data_dir).active_mode
}

pub fn set_active_mode(data_dir: &Path, query: &str) -> Result<ModeConfig> {
    let mut store = load(data_dir);
    let found = store
        .find(query)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Unknown mode {query:?}"))?;
    store.active_mode = found.id.clone();
    save(data_dir, &store)?;
    Ok(found)
}

pub fn upsert_mode(data_dir: &Path, mut mode: ModeConfig) -> Result<ModeConfig> {
    mode.name = mode.name.trim().to_owned();
    ensure!(!mode.name.is_empty(), "Mode name cannot be empty");
    mode.id = if mode.id.trim().is_empty() {
        slugify_id(&mode.name)
    } else {
        slugify_id(&mode.id)
    };
    ensure!(
        !mode.id.is_empty(),
        "Mode ID must contain at least one letter or digit"
    );
    mode.description = mode.description.trim().to_owned();
    mode.mcp_servers.normalize();
    mode.skills.normalize();

    let mut store = load(data_dir);
    if let Some(existing) = store.modes.iter_mut().find(|m| m.id == mode.id) {
        *existing = mode.clone();
    } else {
        store.modes.push(mode.clone());
    }
    save(data_dir, &store)?;
    Ok(mode)
}

pub fn delete_mode(data_dir: &Path, id: &str) -> Result<()> {
    let id = id.trim();
    if id == DEFAULT_MODE_ID {
        bail!("Cannot delete built-in '{DEFAULT_MODE_ID}' mode");
    }
    let mut store = load(data_dir);
    let before = store.modes.len();
    store.modes.retain(|m| m.id != id);
    ensure!(store.modes.len() < before, "Unknown mode {id:?}");
    if store.active_mode == id {
        store.active_mode = DEFAULT_MODE_ID.to_owned();
    }
    save(data_dir, &store)
}

/// Effective MCP state for `server` under `mode` and stored global `states`.
pub fn effective_mcp_state(
    mode: &ModeConfig,
    stored: &BTreeMap<String, McpState>,
    server: &str,
) -> McpState {
    match &mode.mcp_servers {
        ResourceFilter::All => mcp_states::effective(stored, server),
        ResourceFilter::Selected { .. } => {
            if mode.mcp_servers.allows_mcp_server(server) {
                match mcp_states::effective(stored, server) {
                    McpState::Off => McpState::User,
                    state => state,
                }
            } else {
                McpState::Off
            }
        }
    }
}

/// Build an effective MCP state map for a set of discovered MCP tool names,
/// applying the active mode on top of global `mcp-states.json`.
pub fn effective_mcp_states_for_tools<'a>(
    data_dir: &Path,
    tool_names: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, McpState> {
    let stored = mcp_states::load(data_dir);
    let mode = active_mode(data_dir);
    if mode.mcp_servers.is_all() {
        return stored;
    }
    let mut servers: BTreeSet<String> = stored.keys().cloned().collect();
    for tool in tool_names {
        if let Some(server) = mcp_states::server_of(tool) {
            servers.insert(server.to_owned());
        }
    }
    servers
        .into_iter()
        .map(|server| {
            let state = effective_mcp_state(&mode, &stored, &server);
            (server, state)
        })
        .collect()
}

/// Effective skill state for `name` under `mode` and stored global `states`.
pub fn effective_skill_state(
    mode: &ModeConfig,
    stored: &BTreeMap<String, SkillState>,
    name: &str,
    bundled: bool,
) -> SkillState {
    match &mode.skills {
        ResourceFilter::All => skill_states::effective_in(stored, name, bundled),
        ResourceFilter::Selected { .. } => {
            if mode.skills.allows_exact(name) {
                match skill_states::effective_in(stored, name, bundled) {
                    SkillState::Off => SkillState::User,
                    state => state,
                }
            } else {
                SkillState::Off
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_mode_is_code_with_all_resources() {
        let dir = tempfile::tempdir().unwrap();
        let store = load(dir.path());
        assert_eq!(store.active_mode, "code");
        assert_eq!(store.modes.len(), 1);
        assert_eq!(store.active().id, "code");
        assert!(store.active().is_builtin());
        assert!(store.active().mcp_servers.is_all());
        assert!(store.active().skills.is_all());
    }

    #[test]
    fn create_switch_edit_and_delete_custom_mode() {
        let dir = tempfile::tempdir().unwrap();
        let created = upsert_mode(
            dir.path(),
            ModeConfig {
                id: String::new(),
                name: "Research Mode".into(),
                description: "Docs and web only".into(),
                mcp_servers: ResourceFilter::selected(["github".into()]),
                skills: ResourceFilter::selected(["deep-research".into(), "docx".into()]),
            },
        )
        .unwrap();
        assert_eq!(created.id, "research-mode");

        let switched = set_active_mode(dir.path(), "research-mode").unwrap();
        assert_eq!(switched.id, "research-mode");
        assert_eq!(active_mode_id(dir.path()), "research-mode");

        // Built-in code mode cannot be deleted.
        assert!(delete_mode(dir.path(), "code").is_err());

        // Deleting active custom mode falls back to code.
        delete_mode(dir.path(), "research-mode").unwrap();
        assert_eq!(active_mode_id(dir.path()), "code");
        assert_eq!(load(dir.path()).modes.len(), 1);
    }

    #[test]
    fn effective_mcp_and_skill_states_respect_selected_filter() {
        let mode = ModeConfig {
            id: "focus".into(),
            name: "Focus".into(),
            description: String::new(),
            mcp_servers: ResourceFilter::selected(["my.server".into()]),
            skills: ResourceFilter::selected(["docx".into()]),
        };
        let mut mcp_stored = BTreeMap::new();
        mcp_stored.insert("my.server".into(), McpState::OnDemand);
        mcp_stored.insert("other".into(), McpState::User);
        // Normalized server name matches too ('.' -> '_').
        assert_eq!(
            effective_mcp_state(&mode, &mcp_stored, "my_server"),
            McpState::OnDemand
        );
        assert_eq!(effective_mcp_state(&mode, &mcp_stored, "other"), McpState::Off);
        assert_eq!(
            effective_mcp_state(&mode, &mcp_stored, "unlisted"),
            McpState::Off
        );

        let mut skill_stored = BTreeMap::new();
        skill_stored.insert("docx".into(), SkillState::Off);
        skill_stored.insert("simplify".into(), SkillState::User);
        assert_eq!(
            effective_skill_state(&mode, &skill_stored, "docx", true),
            SkillState::User
        );
        assert_eq!(
            effective_skill_state(&mode, &skill_stored, "simplify", false),
            SkillState::Off
        );
    }

    #[test]
    fn active_mode_filters_discovered_skills_and_mcp_tool_states() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        let skills_dir = workspace.join(".claude").join("skills");
        std::fs::create_dir_all(skills_dir.join("alpha")).unwrap();
        std::fs::create_dir_all(skills_dir.join("beta")).unwrap();
        std::fs::write(
            skills_dir.join("alpha").join("SKILL.md"),
            "---\nname: alpha\ndescription: Alpha skill\n---\nDo alpha\n",
        )
        .unwrap();
        std::fs::write(
            skills_dir.join("beta").join("SKILL.md"),
            "---\nname: beta\ndescription: Beta skill\n---\nDo beta\n",
        )
        .unwrap();

        // Default code mode exposes both workspace skills.
        let discovered_default = crate::skills::discovery::discover(&data, &workspace).unwrap();
        assert!(discovered_default.contains_key("alpha"));
        assert!(discovered_default.contains_key("beta"));

        // Create and activate a mode that enables only skill `alpha` and MCP `gh`.
        upsert_mode(
            &data,
            ModeConfig {
                id: "focused".into(),
                name: "Focused".into(),
                description: String::new(),
                mcp_servers: ResourceFilter::selected(["gh".into()]),
                skills: ResourceFilter::selected(["alpha".into()]),
            },
        )
        .unwrap();
        set_active_mode(&data, "focused").unwrap();

        let discovered_focused = crate::skills::discovery::discover(&data, &workspace).unwrap();
        assert!(discovered_focused.contains_key("alpha"));
        assert!(!discovered_focused.contains_key("beta"));

        let mcp_states = effective_mcp_states_for_tools(
            &data,
            ["mcp__gh__list_issues", "mcp__fs__read_file"],
        );
        assert_eq!(
            crate::mcp::states::effective(&mcp_states, "gh"),
            McpState::User
        );
        assert_eq!(
            crate::mcp::states::effective(&mcp_states, "fs"),
            McpState::Off
        );
    }
}
