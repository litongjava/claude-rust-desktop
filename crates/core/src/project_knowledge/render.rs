use super::{Card, Overview, Stale, MAX_INDEX_BYTES, MAX_OVERVIEW_BYTES};
use std::collections::BTreeMap;

pub const PROJECT_KNOWLEDGE_LEAD_IN: &str =
    "This project map describes areas of the repository and their knowledge cards.";

#[derive(Default)]
pub struct Rendered {
    pub text: String,
    /// Estimated cost of just the visible card lines (indexed by record path).
    pub context_tokens: BTreeMap<String, u64>,
}

fn reasons(stale: &[Stale]) -> String {
    stale
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

fn annotated(line: &str, stale: &[Stale]) -> String {
    if stale.is_empty() {
        line.into()
    } else {
        format!("{line} [stale: {}]", reasons(stale))
    }
}

impl Card {
    pub(crate) fn index_line(&self) -> String {
        annotated(
            &format!("- {} | {}", self.relative_path, self.description),
            &self.stale,
        )
    }
}

pub fn render(overview: Option<&Overview>, cards: &[Card]) -> String {
    render_report(overview, cards).text
}

pub fn render_report(overview: Option<&Overview>, cards: &[Card]) -> Rendered {
    let mut lines = vec![
        ("# Project knowledge".to_owned(), None),
        (PROJECT_KNOWLEDGE_LEAD_IN.into(), None),
    ];
    let bytes = |lines: &[(String, Option<&Card>)]| {
        lines
            .iter()
            .map(|(s, _)| 1 + s.len())
            .sum::<usize>()
            .saturating_sub(1)
    };
    if let Some(o) = overview {
        if o.is_stale() {
            let mut summary = o.stale.iter().map(ToString::to_string).collect::<Vec<_>>();
            let n = o.areas.iter().filter(|a| !a.stale.is_empty()).count();
            if n > 0 {
                summary.push(format!(
                    "{n} stale map {}",
                    if n == 1 { "item" } else { "items" }
                ));
            }
            lines.push((format!("[overview stale: {}]", summary.join("; ")), None));
        }
        let mut areas = o.areas.iter().peekable();
        for (i, line) in o.body.split('\n').enumerate() {
            if let Some(a) = areas.next_if(|a| a.line == i) {
                let card = a.card.as_ref().and_then(|f| {
                    cards
                        .iter()
                        .find(|c| c.relative_path.rsplit('/').next() == Some(f.as_str()))
                });
                lines.push((annotated(line, &a.stale), card));
            } else {
                lines.push((line.into(), None));
            }
        }
        let mut size = bytes(&lines);
        if size > MAX_OVERVIEW_BYTES {
            let notice = format!("[overview truncated: read {}]", o.relative_path);
            while size + 1 + notice.len() > MAX_OVERVIEW_BYTES {
                size -= 1 + lines.pop().unwrap().0.len();
            }
            lines.push((notice, None));
        }
    } else {
        lines.push(("No overview exists yet.".into(), None));
        let header = lines.len();
        for c in cards {
            lines.push((c.index_line(), Some(c)));
        }
        if bytes(&lines) > MAX_INDEX_BYTES || cards.len() > super::MAX_ENTRIES {
            lines.truncate(header);
            lines.push((
                format!(
                    "[{} cards, too many to list. Grep .agents/knowledge/ for the relevant area.]",
                    cards.len()
                ),
                None,
            ));
        }
    }
    let mut out = Rendered::default();
    for (i, (line, card)) in lines.into_iter().enumerate() {
        if let Some(c) = card {
            *out.context_tokens
                .entry(c.relative_path.clone())
                .or_default() += crate::services::skill_usage::estimate_tokens(&line) as u64;
        }
        if i > 0 {
            out.text.push('\n');
        }
        out.text.push_str(&line);
    }
    out
}
