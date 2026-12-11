use super::{git::Changes, Card, Overview, Scan};
use std::{
    fmt,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Stale {
    UnknownBase,
    Changed(usize),
    MissingSymbol(String),
    DeadPath(String),
    MissingCard(String),
}

impl fmt::Display for Stale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBase => write!(f, "unknown base"),
            Self::Changed(n) => write!(f, "{n} {} changed", if *n == 1 { "file" } else { "files" }),
            Self::MissingSymbol(s) => write!(f, "symbol {s} missing"),
            Self::DeadPath(p) => write!(f, "missing path {p}"),
            Self::MissingCard(p) => write!(f, "missing card {p}"),
        }
    }
}

/// Pure classification. None means Git couldn't establish the base/delta.
pub fn card_staleness(
    changed: Option<usize>,
    symbols: &[String],
    symbol_exists: impl Fn(&str) -> Option<bool>,
) -> Vec<Stale> {
    let mut reasons = match changed {
        None => vec![Stale::UnknownBase],
        Some(0) => vec![],
        Some(n) => vec![Stale::Changed(n)],
    };
    reasons.extend(
        symbols
            .iter()
            .filter(|s| symbol_exists(s) == Some(false))
            .cloned()
            .map(Stale::MissingSymbol),
    );
    reasons
}

fn live_path(root: &Path, path: &str) -> bool {
    let mut current = PathBuf::from(root);
    Path::new(path).components().all(|part| {
        current.push(part);
        current.symlink_metadata().is_ok_and(|m| !m.is_symlink())
    })
}

fn check_areas(overview: &mut Overview, cards: &[Card], exists: impl Fn(&str) -> bool) {
    for area in &mut overview.areas {
        area.stale.extend(
            area.paths
                .iter()
                .filter(|p| !exists(p))
                .cloned()
                .map(Stale::DeadPath),
        );
        if let Some(file) = &area.card {
            if let Some(card) = cards
                .iter()
                .find(|c| c.relative_path.rsplit('/').next() == Some(file))
            {
                area.stale.extend_from_slice(&card.stale);
            } else {
                area.stale.push(Stale::MissingCard(file.clone()));
            }
        }
    }
}

pub(super) fn check(root: &Path, scan: &mut Scan, symbol_exists: impl Fn(&str) -> Option<bool>) {
    let paths = scan
        .cards
        .iter()
        .flat_map(|c| &c.paths)
        .chain(scan.overview.iter().flat_map(|o| &o.watch));
    let mut git = Changes::new(root, paths);
    for card in &mut scan.cards {
        let changed = git.count(card.verified_at.as_deref(), |p| card.covers(p));
        card.stale = card_staleness(changed, &card.symbols, &symbol_exists);
    }
    if let Some(overview) = &mut scan.overview {
        let patterns: Vec<_> = overview
            .watch
            .iter()
            .filter_map(|p| glob::Pattern::new(p).ok())
            .collect();
        let changed = git.count(overview.verified_at.as_deref(), |p| {
            patterns.iter().any(|g| {
                g.matches_with(
                    p,
                    glob::MatchOptions {
                        require_literal_separator: true,
                        ..Default::default()
                    },
                )
            })
        });
        overview.stale = card_staleness(changed, &[], |_| None);
        check_areas(overview, &scan.cards, |p| live_path(root, p));
    }
}

impl Overview {
    pub fn is_stale(&self) -> bool {
        !self.stale.is_empty() || self.areas.iter().any(|a| !a.stale.is_empty())
    }
}
