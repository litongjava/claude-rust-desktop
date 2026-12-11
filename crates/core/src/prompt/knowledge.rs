use super::{frozen_reminder, set_changes, store_frozen_reminder};
use crate::{project_knowledge as knowledge, session_files as files};
use std::path::Path;

pub(crate) struct Turn {
    pub block: Option<String>,
    pub changes: Vec<String>,
    pub hints: Option<knowledge::CardHints>,
}

/// Only the block is frozen forever. The change baseline advances on real user
/// turns (not history replay); tool results share this turn's already-checked cards.
pub(crate) fn prepare(
    root: &Path,
    session: &str,
    workspace: Option<&Path>,
    enabled: bool,
    observe_changes: bool,
) -> Turn {
    let scan = workspace.filter(|_| enabled).map(knowledge::scan);
    let path = files::environment_file(root, session, files::KNOWLEDGE_BLOCK);
    let block = frozen_reminder(&path).unwrap_or_else(|| {
        let block = scan
            .as_ref()
            .filter(|s| s.overview.is_some() || !s.cards.is_empty())
            .map(|s| {
                let text = knowledge::render(s.overview.as_ref(), &s.cards);
                format!("<system-reminder>\n{text}\n</system-reminder>")
            });
        store_frozen_reminder(&path, &block);
        block
    });
    let changes = scan
        .as_ref()
        .filter(|_| observe_changes)
        .map(|scan| changes(root, session, scan))
        .unwrap_or_default();
    let hints = scan.filter(|s| !s.cards.is_empty()).map(|s| {
        knowledge::CardHints::load(
            s,
            files::environment_file(root, session, files::KNOWLEDGE_HINTS),
        )
    });
    Turn {
        block,
        changes,
        hints,
    }
}

fn changes(root: &Path, session: &str, scan: &knowledge::Scan) -> Vec<String> {
    let names = scan
        .cards
        .iter()
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    let (added, removed) = set_changes(root, session, files::SET_CHANGE_KNOWLEDGE, &names);
    let mut lines = Vec::new();
    if !added.is_empty() {
        lines.push("New knowledge:".into());
        lines.extend(
            scan.cards
                .iter()
                .filter(|c| added.contains(&c.name))
                .map(|c| c.index_line()),
        );
    }
    if !removed.is_empty() {
        lines.push(format!("Removed knowledge: {}", removed.join(", ")));
    }
    let path = files::environment_file(root, session, files::KNOWLEDGE_OVERVIEW);
    let current = scan.overview.as_ref().map(|o| o.body.clone());
    let previous = frozen_reminder(&path);
    if previous.as_ref() != Some(&current) {
        store_frozen_reminder(&path, &current);
        if let Some(before) = previous {
            lines.push("Overview updated:".into());
            let patch = diffy::create_patch(
                before.as_deref().unwrap_or(""),
                current.as_deref().unwrap_or(""),
            );
            lines.extend(
                patch
                    .hunks()
                    .iter()
                    .flat_map(|h| h.lines())
                    .filter_map(|l| match l {
                        diffy::Line::Insert(line) => Some(line.trim_end_matches('\n').to_owned()),
                        _ => None,
                    }),
            );
        }
    }
    lines
}
