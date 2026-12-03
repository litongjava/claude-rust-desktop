//! Watch only extension inputs. Callbacks never touch a running server or turn;
//! discovery and reconciliation read the authoritative files at the boundary.
use crate::{data_layout::DataLayout, skills::discovery};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use std::{
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Pending {
    last: Option<Instant>,
    skills: bool,
}

pub struct ExtensionWatch {
    pub workspace: PathBuf,
    data: PathBuf,
    pending: Arc<Mutex<Pending>>,
    watcher: Option<RecommendedWatcher>,
    skills_fingerprint: [u8; 32],
}

impl ExtensionWatch {
    pub fn new(data: &Path, workspace: &Path) -> Self {
        let mut this = Self {
            data: data.into(),
            workspace: workspace.into(),
            pending: Arc::default(),
            watcher: None,
            skills_fingerprint: skills_fingerprint(data, workspace),
        };
        this.register();
        this
    }

    fn register(&mut self) {
        let data = std::fs::canonicalize(&self.data).unwrap_or_else(|_| self.data.clone());
        let workspace =
            std::fs::canonicalize(&self.workspace).unwrap_or_else(|_| self.workspace.clone());
        let layout = DataLayout::from_root(&data);
        let skills_root = layout.skills();
        let claude = workspace.join(".claude");
        let roots = [
            skills_root.clone(),
            claude.join("skills"),
            claude.join("commands"),
        ];
        let config = layout.config_root();
        let skill_paths = [
            roots.to_vec(),
            vec![layout.config_file("skill-states.json")],
        ]
        .concat();
        let mcp = [layout.root_file("mcp-servers.json"), layout.mcp_states()];
        let parent = claude.clone();
        let pending = self.pending.clone();
        let callback = move |event: notify::Result<Event>| {
            let Ok(event) = event else { return };
            if !matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            ) {
                return;
            }
            let skills = event.paths.iter().any(|p| {
                !is_ignored_skill_noise(p, &skills_root)
                    && (p == &parent || skill_paths.iter().any(|s| p.starts_with(s)))
            });
            if skills || event.paths.iter().any(|p| mcp.contains(p)) {
                let mut state = pending.lock().unwrap();
                state.last = Some(Instant::now());
                state.skills |= skills;
            }
        };
        // A missing directory or an exhausted OS watcher budget must not prevent
        // a turn. Its authoritative boundary read is also the polling fallback.
        if let Ok(mut watcher) = notify::recommended_watcher(callback) {
            for path in [&data, &workspace, &claude, &config] {
                let _ = watcher.watch(path, RecursiveMode::NonRecursive);
            }
            for path in roots {
                let _ = watcher.watch(&path, RecursiveMode::Recursive);
            }
            self.watcher = Some(watcher);
        }
    }

    /// Coalesce bursts (including editor rename/save) without starving turns.
    /// Returns `true` only when the effective discovered skills actually changed.
    pub async fn settle(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_millis(400);
        loop {
            let last = self.pending.lock().unwrap().last;
            let Some(last) = last else { return false };
            let wait = (last + Duration::from_millis(80))
                .min(deadline)
                .saturating_duration_since(Instant::now());
            if wait.is_zero() {
                break;
            }
            tokio::time::sleep(wait).await;
        }
        let dirty = std::mem::take(&mut *self.pending.lock().unwrap());
        self.register(); // Include directories created or atomically replaced since registration.
        if !dirty.skills {
            return false;
        }
        let current = skills_fingerprint(&self.data, &self.workspace);
        if current == self.skills_fingerprint {
            return false;
        }
        self.skills_fingerprint = current;
        true
    }
}

fn is_ignored_skill_noise(path: &Path, skills_root: &Path) -> bool {
    if path.file_name().and_then(|n| n.to_str()) == Some(".DS_Store") {
        return true;
    }
    let Ok(rel) = path.strip_prefix(skills_root) else {
        return false;
    };
    let mut components = rel.components();
    let Some(Component::Normal(first)) = components.next() else {
        return false;
    };
    let Some(first) = first.to_str() else {
        return false;
    };
    if first == ".bundled-install.lock"
        || first == ".sync-skills.json"
        || first.starts_with(".bundled-stage-")
        || first.starts_with(".bundled-retired-")
    {
        return true;
    }
    if first == "bundled" {
        if let Some(Component::Normal(second)) = components.next() {
            if second.to_str() == Some(".bundled-version") && components.next().is_none() {
                return true;
            }
        }
    }
    false
}

fn skills_fingerprint(data: &Path, workspace: &Path) -> [u8; 32] {
    let (commands, _) = discovery::discover_runtime_from(data, workspace);
    let mut hasher = Sha256::new();
    for (key, cmd) in &commands {
        hash_str(&mut hasher, key);
        hash_str(&mut hasher, &cmd.name);
        hash_str(&mut hasher, &cmd.description);
        hash_str(&mut hasher, &cmd.path.to_string_lossy());
        hash_str(&mut hasher, &cmd.content);
        hasher.update([
            u8::from(cmd.user_invocable),
            u8::from(cmd.disable_model_invocation),
            u8::from(cmd.listing_name_only),
            u8::from(cmd.always_inline),
        ]);
        hash_opt_str(&mut hasher, cmd.context.as_deref());
        hash_opt_str(&mut hasher, cmd.shell.as_deref());
        hash_opt_str(&mut hasher, cmd.agent.as_deref());
    }
    hasher.finalize().into()
}

fn hash_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(v) => {
            hasher.update([1]);
            hash_str(hasher, v);
        }
        None => hasher.update([0]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_skill(path: &Path, name: &str, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            format!("---\nname: {name}\ndescription: test skill\n---\n{body}\n"),
        )
        .unwrap();
    }

    fn mark_skills_dirty(watch: &ExtensionWatch) {
        let mut state = watch.pending.lock().unwrap();
        state.last = Some(Instant::now() - Duration::from_millis(200));
        state.skills = true;
    }

    #[test]
    fn ignores_bundled_install_and_metadata_noise() {
        let root = Path::new("/tmp/data/skills");
        assert!(is_ignored_skill_noise(
            &root.join(".bundled-install.lock"),
            root
        ));
        assert!(is_ignored_skill_noise(
            &root.join(".sync-skills.json"),
            root
        ));
        assert!(is_ignored_skill_noise(
            &root.join(".bundled-stage-1234/dc-docs/SKILL.md"),
            root
        ));
        assert!(is_ignored_skill_noise(
            &root.join(".bundled-retired-1234"),
            root
        ));
        assert!(is_ignored_skill_noise(
            &root.join("bundled/.bundled-version"),
            root
        ));
        assert!(is_ignored_skill_noise(&root.join(".DS_Store"), root));
        assert!(is_ignored_skill_noise(
            Path::new("/tmp/ws/.claude/skills/.DS_Store"),
            root
        ));

        assert!(!is_ignored_skill_noise(root, root));
        assert!(!is_ignored_skill_noise(
            &root.join("dc-docs/SKILL.md"),
            root
        ));
        assert!(!is_ignored_skill_noise(
            &root.join("bundled/dc-docs/SKILL.md"),
            root
        ));
        assert!(!is_ignored_skill_noise(
            Path::new("/tmp/data/config/skill-states.json"),
            root
        ));
    }

    #[tokio::test]
    async fn settle_only_reports_reload_when_effective_skills_change() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let workspace = tmp.path().join("workspace");
        let skill_file = workspace.join(".claude/skills/demo/SKILL.md");
        fs::create_dir_all(&data).unwrap();
        write_skill(&skill_file, "demo", "v1");

        let mut watch = ExtensionWatch::new(&data, &workspace);

        // Spurious watcher event (e.g. parent directory event from lock file) with no skill change.
        mark_skills_dirty(&watch);
        assert!(!watch.settle().await);

        // Rewriting the same content should also not report a reload.
        write_skill(&skill_file, "demo", "v1");
        mark_skills_dirty(&watch);
        assert!(!watch.settle().await);

        // Editing the skill content must report a reload once.
        write_skill(&skill_file, "demo", "v2");
        mark_skills_dirty(&watch);
        assert!(watch.settle().await);

        // Subsequent spurious event after the baseline updated must not report again.
        mark_skills_dirty(&watch);
        assert!(!watch.settle().await);

        // Changing skill-states.json to disable the skill must report a reload.
        let states_file = DataLayout::from_root(&data).config_file("skill-states.json");
        fs::create_dir_all(states_file.parent().unwrap()).unwrap();
        fs::write(&states_file, r#"{"skills":{"demo":"off"}}"#).unwrap();
        mark_skills_dirty(&watch);
        assert!(watch.settle().await);

        // Rewriting identical skill-states.json must not report a reload.
        fs::write(&states_file, r#"{"skills":{"demo":"off"}}"#).unwrap();
        mark_skills_dirty(&watch);
        assert!(!watch.settle().await);
    }
}
