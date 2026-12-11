use super::Scan;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Default, Deserialize, Serialize)]
struct Seen {
    hinted: BTreeSet<String>,
    read: BTreeSet<String>,
}

// Ignore the potentially large `content` field of a multi-Read or Grep.
#[derive(Deserialize)]
struct ResultPaths {
    files: Vec<ResultPath>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResultPath {
    Search(String),
    Read { file_path: String, ok: bool },
}

pub(crate) struct CardHints {
    scan: Scan,
    state: PathBuf,
    seen: Seen,
}

impl CardHints {
    pub(crate) fn load(scan: Scan, state: PathBuf) -> Self {
        let seen = fs::read(&state)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { scan, state, seen }
    }

    pub(crate) fn for_result(
        &mut self,
        workspace: &Path,
        name: &str,
        input: &Value,
        output: &str,
    ) -> Vec<String> {
        let mut paths = BTreeSet::new();
        let mut add = |base: &Path, path: &str| {
            let path = base.join(path);
            let path = if path.components().any(|p| p == Component::ParentDir) {
                let Ok(path) = dunce::canonicalize(path) else {
                    return;
                };
                path
            } else {
                path
            };
            if let Ok(relative) = path.strip_prefix(workspace) {
                paths.insert(
                    relative
                        .components()
                        .collect::<PathBuf>()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        };
        match name {
            "Read" if input["file_path"].is_string() => {
                add(workspace, input["file_path"].as_str().unwrap())
            }
            "Read" | "Glob" | "Grep" => {
                // PostToolUse hooks can add text after the original JSON object.
                let mut values =
                    serde_json::Deserializer::from_str(output).into_iter::<ResultPaths>();
                let Some(Ok(value)) = values.next() else {
                    return Vec::new();
                };
                if name == "Glob" {
                    if let Some(dir) = input["path"].as_str() {
                        add(workspace, dir);
                    }
                }
                for item in value.files {
                    match item {
                        ResultPath::Search(path)
                        | ResultPath::Read {
                            file_path: path,
                            ok: true,
                        } => add(workspace, &path),
                        ResultPath::Read { ok: false, .. } => {}
                    }
                }
            }
            "mcp__codegraph__codegraph_explore" => {
                let project = workspace.join(input["projectPath"].as_str().unwrap_or(""));
                let base = project
                    .ancestors()
                    .find(|p| p.join(".codegraph").is_dir())
                    .unwrap_or(&project);
                for line in output.lines() {
                    if let Some((path, _)) =
                        line.strip_prefix("**`").and_then(|s| s.split_once("`**"))
                    {
                        add(base, path);
                    }
                }
            }
            _ => return Vec::new(),
        }
        let mut dirty = false;
        if name == "Read" {
            for card in &self.scan.cards {
                if paths.contains(&card.relative_path) {
                    dirty |= self.seen.read.insert(card.name.clone());
                }
            }
        }
        let mut hints = Vec::new();
        for card in paths.iter().flat_map(|p| self.scan.cards_covering(p)) {
            if !self.seen.read.contains(&card.name) && self.seen.hinted.insert(card.name.clone()) {
                dirty = true;
                hints.push(format!("This area has a project knowledge card: {} (read it before exploring further).", card.relative_path));
                if hints.len() == 3 {
                    break;
                }
            }
        }
        if dirty {
            if let Err(error) = fs::write(&self.state, serde_json::to_vec(&self.seen).unwrap()) {
                tracing::warn!(%error, "Could not persist project knowledge hint state");
            }
        }
        hints
    }
}
