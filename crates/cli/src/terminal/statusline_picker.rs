//! Interactive `/statusline` configurator modeled after a searchable
//! multi-select checklist with live preview.
use super::input::editor::{clipped, DisplayLine, Screen, TextStyle};
use super::status_bar::StatusBarData;
use crossterm::{
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    terminal,
};
use deepseek_code_core::services::statusline_setup::ALL_ITEMS;
use std::io;
use unicode_width::UnicodeWidthStr;

const USE_THEME_COLORS_LABEL: &str = "Use theme colors";
const USE_THEME_COLORS_DESC: &str = "Apply colors from the active /theme";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusLineSelection {
    pub use_theme_colors: bool,
    pub items: Vec<String>,
}

#[derive(Clone, Debug)]
struct ItemRow {
    id: String,
    description: String,
    enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowTarget {
    ThemeColors,
    Item(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Continue,
    Save,
    Cancel,
}

pub(crate) struct PickerState {
    use_theme_colors: bool,
    items: Vec<ItemRow>,
    selected: usize,
    query: String,
    preview_data: StatusBarData,
    permission_mode: String,
}

impl PickerState {
    pub(crate) fn new(
        use_theme_colors: bool,
        enabled_items: &[String],
        preview_data: StatusBarData,
        permission_mode: String,
    ) -> Self {
        let has_combined_model = enabled_items
            .iter()
            .any(|id| id == "model-with-reasoning");
        let normalized_enabled: Vec<&str> = enabled_items
            .iter()
            .map(String::as_str)
            .filter(|id| !(has_combined_model && matches!(*id, "model" | "reasoning")))
            .collect();
        // Preserve canonical catalog order (which places `model`/`reasoning`
        // right below `model-with-reasoning` and `user-host` right before
        // `current-dir`) unless the saved enabled list has a custom order.
        let mut positions = normalized_enabled
            .iter()
            .filter_map(|id| ALL_ITEMS.iter().position(|(k, _)| k == id));
        let mut is_canonical_order = true;
        if let Some(mut prev) = positions.next() {
            for pos in positions {
                if pos < prev {
                    is_canonical_order = false;
                    break;
                }
                prev = pos;
            }
        }
        let mut items = Vec::with_capacity(ALL_ITEMS.len());
        if is_canonical_order {
            for (id, desc) in ALL_ITEMS {
                items.push(ItemRow {
                    id: (*id).to_owned(),
                    description: (*desc).to_owned(),
                    enabled: normalized_enabled.iter().any(|saved| saved == id),
                });
            }
        } else {
            for id in &normalized_enabled {
                if let Some((known_id, desc)) = ALL_ITEMS.iter().find(|(k, _)| k == id) {
                    if !items.iter().any(|row: &ItemRow| row.id == *known_id) {
                        items.push(ItemRow {
                            id: (*known_id).to_owned(),
                            description: (*desc).to_owned(),
                            enabled: true,
                        });
                    }
                }
            }
            for (id, desc) in ALL_ITEMS {
                if !items.iter().any(|row| row.id == *id) {
                    let row = ItemRow {
                        id: (*id).to_owned(),
                        description: (*desc).to_owned(),
                        enabled: false,
                    };
                    if matches!(*id, "model" | "reasoning") {
                        if let Some(anchor) = items
                            .iter()
                            .position(|r| r.id == "model-with-reasoning")
                            .map(|pos| {
                                if *id == "reasoning"
                                    && items.get(pos + 1).is_some_and(|r| r.id == "model")
                                {
                                    pos + 2
                                } else {
                                    pos + 1
                                }
                            })
                        {
                            items.insert(anchor, row);
                            continue;
                        }
                    }
                    items.push(row);
                }
            }
        }
        Self {
            use_theme_colors,
            items,
            selected: 0,
            query: String::new(),
            preview_data,
            permission_mode,
        }
    }

    pub(crate) fn selection(&self) -> StatusLineSelection {
        StatusLineSelection {
            use_theme_colors: self.use_theme_colors,
            items: self
                .items
                .iter()
                .filter(|row| row.enabled)
                .map(|row| row.id.clone())
                .collect(),
        }
    }

    fn visible_targets(&self) -> Vec<RowTarget> {
        let needle = self.query.trim().to_ascii_lowercase();
        let mut targets = Vec::new();
        if needle.is_empty()
            || USE_THEME_COLORS_LABEL
                .to_ascii_lowercase()
                .contains(&needle)
            || USE_THEME_COLORS_DESC
                .to_ascii_lowercase()
                .contains(&needle)
        {
            targets.push(RowTarget::ThemeColors);
        }
        for (index, item) in self.items.iter().enumerate() {
            if needle.is_empty()
                || item.id.to_ascii_lowercase().contains(&needle)
                || item.description.to_ascii_lowercase().contains(&needle)
            {
                targets.push(RowTarget::Item(index));
            }
        }
        targets
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> Step {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let targets = self.visible_targets();
        if !targets.is_empty() {
            self.selected = self.selected.min(targets.len() - 1);
        } else {
            self.selected = 0;
        }
        match key.code {
            KeyCode::Esc => Step::Cancel,
            KeyCode::Char('c') if control => Step::Cancel,
            KeyCode::Enter => Step::Save,
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Step::Continue
            }
            KeyCode::Down => {
                if !targets.is_empty() {
                    self.selected = (self.selected + 1).min(targets.len() - 1);
                }
                Step::Continue
            }
            KeyCode::Char(' ') if !control => {
                if let Some(target) = targets.get(self.selected).copied() {
                    match target {
                        RowTarget::ThemeColors => self.use_theme_colors = !self.use_theme_colors,
                        RowTarget::Item(index) => {
                            if let Some(item) = self.items.get_mut(index) {
                                item.enabled = !item.enabled;
                                if item.enabled {
                                    let toggled_id = item.id.clone();
                                    // Avoid duplicate model/reasoning entries when switching
                                    // between combined and split representations.
                                    if toggled_id == "model-with-reasoning" {
                                        for other in &mut self.items {
                                            if matches!(other.id.as_str(), "model" | "reasoning") {
                                                other.enabled = false;
                                            }
                                        }
                                    } else if matches!(toggled_id.as_str(), "model" | "reasoning") {
                                        for other in &mut self.items {
                                            if other.id == "model-with-reasoning" {
                                                other.enabled = false;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Step::Continue
            }
            KeyCode::Left if self.query.is_empty() => {
                if let Some(RowTarget::Item(index)) = targets.get(self.selected).copied() {
                    if index > 0 {
                        self.items.swap(index, index - 1);
                        self.selected = self.selected.saturating_sub(1);
                    }
                }
                Step::Continue
            }
            KeyCode::Right if self.query.is_empty() => {
                if let Some(RowTarget::Item(index)) = targets.get(self.selected).copied() {
                    if index + 1 < self.items.len() {
                        self.items.swap(index, index + 1);
                        self.selected = (self.selected + 1).min(targets.len().saturating_sub(1));
                    }
                }
                Step::Continue
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                Step::Continue
            }
            KeyCode::Char(ch) if !control => {
                self.query.push(ch);
                self.selected = 0;
                Step::Continue
            }
            _ => Step::Continue,
        }
    }

    pub(crate) fn render_lines(&self, cols: usize, rows: usize) -> (Vec<DisplayLine>, usize) {
        let width = cols.saturating_sub(1).max(20);
        let targets = self.visible_targets();
        let selected = self.selected.min(targets.len().saturating_sub(1));

        let mut lines: Vec<DisplayLine> = Vec::new();
        lines.push((
            clipped("  Configure Status Line", width),
            TextStyle::Accent,
        ));
        lines.push((
            clipped(
                "  Select which items to display in the status line.",
                width,
            ),
            TextStyle::Muted,
        ));
        lines.push((String::new(), TextStyle::Plain));
        if self.query.is_empty() {
            lines.push((clipped("  Type to search", width), TextStyle::Muted));
        } else {
            lines.push((
                clipped(&format!("  Search: {}", self.query), width),
                TextStyle::Plain,
            ));
        }
        lines.push((String::new(), TextStyle::Plain));

        let label_col = self
            .items
            .iter()
            .map(|item| item.id.width())
            .max()
            .unwrap_or(20)
            .max(USE_THEME_COLORS_LABEL.width())
            + 2;

        let max_list_rows = rows.saturating_sub(10).max(5);
        let start = selected.saturating_sub(max_list_rows.saturating_sub(1));
        let mut cursor_row = lines.len();

        let mut shown_theme = false;
        let mut shown_separator = false;
        for (visible_idx, target) in targets.iter().enumerate().skip(start).take(max_list_rows) {
            if matches!(target, RowTarget::Item(_)) && shown_theme && !shown_separator {
                lines.push((
                    clipped("  ───────────────────────", width),
                    TextStyle::Border,
                ));
                shown_separator = true;
            }
            let is_selected = visible_idx == selected;
            if is_selected {
                cursor_row = lines.len();
            }
            let prefix = if is_selected { "\u{203a} " } else { "  " };
            let (checked, label, desc) = match *target {
                RowTarget::ThemeColors => {
                    shown_theme = true;
                    (
                        self.use_theme_colors,
                        USE_THEME_COLORS_LABEL,
                        USE_THEME_COLORS_DESC,
                    )
                }
                RowTarget::Item(index) => {
                    let item = &self.items[index];
                    (item.enabled, item.id.as_str(), item.description.as_str())
                }
            };
            let mark = if checked { "[x]" } else { "[ ]" };
            let pad = label_col.saturating_sub(label.width());
            let row_text = format!("{prefix}{mark} {label}{}{desc}", " ".repeat(pad));
            let style = if is_selected {
                TextStyle::Selected
            } else {
                TextStyle::Plain
            };
            lines.push((clipped(&row_text, width), style));
        }

        if targets.is_empty() {
            lines.push((
                clipped(&format!("  No items match \"{}\"", self.query), width),
                TextStyle::Muted,
            ));
        }

        lines.push((String::new(), TextStyle::Plain));
        let mut preview = self.preview_data.clone();
        let selection = self.selection();
        preview.use_theme_colors = selection.use_theme_colors;
        preview.items = selection.items;
        let preview_lines = preview.render_lines(
            &self.permission_mode,
            None,
            None,
            width.saturating_sub(11),
        );
        let preview_style = if preview.use_theme_colors {
            match crate::terminal::style::mode_indicator(&self.permission_mode) {
                Some((_, color)) => TextStyle::Colored(color),
                None => TextStyle::Muted,
            }
        } else {
            TextStyle::Muted
        };
        if preview.items.is_empty() {
            lines.push((clipped("  Preview: (hidden)", width), TextStyle::Muted));
        } else {
            for (idx, row) in preview_lines.iter().enumerate() {
                let prefix = if idx == 0 { "  Preview: " } else { "           " };
                lines.push((clipped(&format!("{prefix}{row}"), width), preview_style));
            }
        }
        lines.push((
            clipped(
                "  Space toggle · ←/→ reorder · Enter save · Esc cancel",
                width,
            ),
            TextStyle::Muted,
        ));
        (lines, cursor_row)
    }
}

pub fn run(
    use_theme_colors: bool,
    enabled_items: &[String],
    preview_data: StatusBarData,
    permission_mode: &str,
) -> io::Result<Option<StatusLineSelection>> {
    crate::terminal::release_handoff();
    let raw = terminal::is_raw_mode_enabled()?;
    if !raw {
        terminal::enable_raw_mode()?;
    }
    let mut reader = super::paste_input::Reader::new()?;
    let mut state = PickerState::new(
        use_theme_colors,
        enabled_items,
        preview_data,
        permission_mode.to_owned(),
    );
    let mut screen = Screen::default();
    let mut saved = None;
    loop {
        let (cols, rows) = crate::terminal::size();
        let (lines, cursor_row) = state.render_lines(cols as usize, rows as usize);
        screen.draw(&lines, cursor_row, 0)?;
        let Some(Event::Key(key)) = reader.next(std::time::Duration::from_millis(100))? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match state.handle_key(key) {
            Step::Continue => {}
            Step::Save => {
                saved = Some(state.selection());
                break;
            }
            Step::Cancel => break,
        }
    }
    screen.suspend()?;
    std::thread::sleep(std::time::Duration::from_millis(40));
    for _ in 0..64 {
        match reader.next(std::time::Duration::ZERO) {
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
    drop(reader);
    if !raw {
        terminal::disable_raw_mode()?;
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_core::services::statusline_setup::DEFAULT_ITEMS;

    fn sample_state() -> PickerState {
        let defaults: Vec<String> = DEFAULT_ITEMS.iter().map(|s| (*s).to_owned()).collect();
        let preview = StatusBarData {
            active_mode: "code".into(),
            model: "deepseek-v4.1-flash".into(),
            effort: "default".into(),
            user_host: Some("dev@debian".into()),
            current_dir: "/Users/ping".into(),
            git_branch: Some("main".into()),
            project_name: Some("deepseek-code".into()),
            thread_name: Some("CLI session".into()),
            context_usage: Some("70.2K/512K (14%)".into()),
            context_window: Some(512_000),
            cost: Some("$0.12".into()),
            missing_workspace: false,
            use_theme_colors: true,
            items: defaults.clone(),
        };
        PickerState::new(true, &defaults, preview, "bypass".into())
    }

    #[test]
    fn renders_heading_search_theme_toggle_separator_and_items() {
        let state = sample_state();
        let (lines, _) = state.render_lines(100, 30);
        let text: Vec<&str> = lines.iter().map(|(line, _)| line.as_str()).collect();
        assert!(text.iter().any(|l| l.contains("Configure Status Line")));
        assert!(text
            .iter()
            .any(|l| l.contains("Select which items to display in the status line.")));
        assert!(text.iter().any(|l| l.contains("Type to search")));
        assert!(text.iter().any(|l| l.contains("› [x] Use theme colors")));
        assert!(text.iter().any(|l| l.contains("───────────────────────")));
        assert!(text.iter().any(|l| l.contains("[ ] user-host")));
        let mode_pos = text.iter().position(|l| l.contains("[x] mode ")).unwrap();
        let perm_pos = text
            .iter()
            .position(|l| l.contains("[x] permission-mode"))
            .unwrap();
        assert!(mode_pos < perm_pos, "mode should appear first in /statusline");
        let mwr_pos = text
            .iter()
            .position(|l| l.contains("model-with-reasoning"))
            .unwrap();
        assert!(text[mwr_pos + 1].contains("[ ] model "));
        assert!(text[mwr_pos + 2].contains("[ ] reasoning "));
    }

    #[test]
    fn search_and_space_toggle_user_host_and_theme_colors() {
        let mut state = sample_state();
        assert!(!state.selection().items.iter().any(|i| i == "user-host"));
        // Toggle Use theme colors (selected = 0)
        assert_eq!(
            state.handle_key(KeyEvent::from(KeyCode::Char(' '))),
            Step::Continue
        );
        assert!(!state.selection().use_theme_colors);

        // Search for "user-host" and toggle it on
        for ch in "user-host".chars() {
            state.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        state.handle_key(KeyEvent::from(KeyCode::Char(' ')));
        assert!(state.selection().items.iter().any(|i| i == "user-host"));
        assert_eq!(state.handle_key(KeyEvent::from(KeyCode::Enter)), Step::Save);
    }
}
