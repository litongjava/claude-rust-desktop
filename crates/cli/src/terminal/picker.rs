//! An inline picker for commands such as /resume and /rewind, as in the
//! reference CLI: a heading, an optional search box, two-line entries with a
//! `❯` marker, and a key hint. Enter chooses, Esc cancels.
use super::input::editor::{clipped, DisplayLine, Screen, TextStyle};
use crossterm::{
    event::{Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use std::io::{self, IsTerminal};

pub struct Entry {
    pub title: String,
    /// Shown muted under the title, such as `24 minutes ago · main · 168KB`.
    pub detail: String,
}

pub struct Picker<'a> {
    pub heading: &'a str,
    pub subtitle: Option<&'a str>,
    pub entries: &'a [Entry],
    /// Typing filters the entries by title and detail.
    pub search: bool,
    pub hint: &'a str,
    pub selected: usize,
}

/// Whether the terminal can show a picker; otherwise commands print text.
pub fn available() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal() && !crate::terminal::screen_reader()
}

/// An extra key a picker hands back with the entry it was pressed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab,
    /// Space, while the search box is empty.
    Space,
    Ctrl(char),
    Left,
    Right,
    /// A plain letter, while the search box is empty.
    Char(char),
}

#[derive(Debug, PartialEq)]
pub enum Picked {
    Entry(usize),
    Key(Key, Option<usize>),
    Cancel,
}

#[derive(Debug, PartialEq)]
pub enum SearchPicked {
    Entry(usize),
    Key(Key, Option<usize>),
    EmptyAction(String),
    Cancel,
}

/// Optional fallback prompt rendered when a search query matches no entries.
#[derive(Clone, Copy, Debug)]
pub struct SearchFallback<'a> {
    /// When set and equal to the current trimmed query, render the secondary
    /// notice/action instead of the default one.
    pub secondary_query: Option<&'a str>,
    pub secondary_notice: &'a str,
    pub secondary_action_prefix: &'a str,
    pub default_notice: &'a str,
    pub default_action_prefix: &'a str,
    pub action_suffix: &'a str,
}

impl<'a> SearchFallback<'a> {
    fn resolve(&self, query: &str) -> (&'a str, String) {
        let trimmed = query.trim();
        let is_secondary = self
            .secondary_query
            .is_some_and(|target| target == trimmed);
        if is_secondary {
            (
                self.secondary_notice,
                format!(
                    "{}\"{trimmed}\"{}",
                    self.secondary_action_prefix, self.action_suffix
                ),
            )
        } else {
            (
                self.default_notice,
                format!(
                    "{}\"{trimmed}\"{}",
                    self.default_action_prefix, self.action_suffix
                ),
            )
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PickerState {
    pub selected: usize,
    pub query: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerStep {
    Continue,
    Chosen(usize),
    Cancel,
}

impl PickerState {
    pub(crate) fn reset(&mut self, selected: usize) {
        self.selected = selected;
        self.query.clear();
    }

    pub(crate) fn handle_key(
        &mut self,
        picker: &Picker<'_>,
        key: crossterm::event::KeyEvent,
    ) -> PickerStep {
        let shown = picker.matching(&self.query);
        self.selected = self.selected.min(shown.len().saturating_sub(1));
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => PickerStep::Cancel,
            KeyCode::Char('c') if control => PickerStep::Cancel,
            KeyCode::Enter => match shown.get(self.selected) {
                Some(index) => PickerStep::Chosen(*index),
                None => PickerStep::Continue,
            },
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                PickerStep::Continue
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(shown.len().saturating_sub(1));
                PickerStep::Continue
            }
            KeyCode::Char('k') if !picker.search && !control => {
                self.selected = self.selected.saturating_sub(1);
                PickerStep::Continue
            }
            KeyCode::Char('j') if !picker.search && !control => {
                self.selected = (self.selected + 1).min(shown.len().saturating_sub(1));
                PickerStep::Continue
            }
            KeyCode::Char(ch) if !picker.search && !control && ch.is_ascii_digit() => {
                if let Some(index) = shown
                    .iter()
                    .find(|index| picker.entries[**index].title.starts_with(&format!("{ch}. ")))
                {
                    PickerStep::Chosen(*index)
                } else {
                    PickerStep::Continue
                }
            }
            KeyCode::Backspace if picker.search => {
                self.query.pop();
                self.selected = 0;
                PickerStep::Continue
            }
            KeyCode::Char(ch) if picker.search && !control => {
                self.query.push(ch);
                self.selected = 0;
                PickerStep::Continue
            }
            _ => PickerStep::Continue,
        }
    }
}

pub(crate) fn render_display_line((text, style): &DisplayLine, color: bool) -> String {
    if !color {
        return text.clone();
    }
    use crossterm::style::{Attribute, ResetColor, SetAttribute, SetForegroundColor};
    match style {
        TextStyle::Colored(fg) => format!("{}{text}{}", SetForegroundColor(*fg), ResetColor),
        TextStyle::Accent => format!(
            "{}{}{text}{}{}",
            SetAttribute(Attribute::Bold),
            SetForegroundColor(crate::terminal::style::accent()),
            SetAttribute(Attribute::Reset),
            ResetColor
        ),
        TextStyle::Success => format!(
            "{}{text}{}",
            SetForegroundColor(crate::terminal::style::success()),
            ResetColor
        ),
        TextStyle::Border => format!(
            "{}{text}{}",
            SetForegroundColor(crate::terminal::style::border()),
            ResetColor
        ),
        TextStyle::Plain => text.clone(),
        TextStyle::Muted => format!(
            "{}{text}{}",
            SetForegroundColor(crate::terminal::style::muted()),
            ResetColor
        ),
        TextStyle::Selected => format!(
            "{}{text}{}",
            SetForegroundColor(crate::terminal::style::selected()),
            ResetColor
        ),
    }
}

/// Restore the caller's terminal mode even when a picker fails or is cancelled.
pub(crate) struct PickerMode(bool);

impl PickerMode {
    pub(crate) fn enter() -> io::Result<Self> {
        crate::terminal::release_handoff();
        let restore = !terminal::is_raw_mode_enabled()?;
        if restore {
            terminal::enable_raw_mode()?;
        }
        Ok(Self(restore))
    }

    fn restore(mut self) -> io::Result<()> {
        if self.0 {
            terminal::disable_raw_mode()?;
            self.0 = false;
        }
        Ok(())
    }
}

impl Drop for PickerMode {
    fn drop(&mut self) {
        if self.0 {
            let _ = terminal::disable_raw_mode();
        }
    }
}

fn with_raw<T>(run: impl FnOnce(&mut dyn FnMut() -> io::Result<Option<Event>>) -> io::Result<T>) -> io::Result<T> {
    let mode = PickerMode::enter()?;
    let mut reader = super::paste_input::Reader::new()?;
    let result = run(&mut || reader.next(std::time::Duration::from_millis(100)));
    // A picker returns on key-down. Give the terminal time to deliver the
    // matching key-up, then discard it: a half-arrived escape sequence read
    // by the next picker looks like a bare Esc and closes the panel.
    std::thread::sleep(std::time::Duration::from_millis(40));
    for _ in 0..64 {
        match reader.next(std::time::Duration::ZERO) {
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
    drop(reader);
    mode.restore()?;
    result
}

impl Picker<'_> {
    /// The chosen entry's index, or None after Esc or Ctrl+C.
    pub fn run(&self) -> io::Result<Option<usize>> {
        Ok(match with_raw(|next| self.drive_keys(&[], false, next))? {
            Picked::Entry(index) => Some(index),
            _ => None,
        })
    }

    /// Like `run`, also returning any of `keys`.
    pub fn run_keys(&self, keys: &[Key]) -> io::Result<Picked> {
        with_raw(|next| self.drive_keys(keys, false, next))
    }

    /// Like `run_keys`, but the list uses the whole terminal height.
    pub fn run_keys_filling(&self, keys: &[Key]) -> io::Result<Picked> {
        with_raw(|next| self.drive_keys(keys, true, next))
    }

    /// Like `run_keys_filling`, but reuses `screen` so a caller that stays on
    /// the same frame only repaints the lines that changed. The caller must
    /// call `Screen::reflow` after another view has drawn over the frame.
    pub fn run_keys_filling_with(&self, keys: &[Key], screen: &mut Screen) -> io::Result<Picked> {
        self.run_keys_filling_with_aliases(keys, screen, &[])
    }

    /// Search `aliases` by entry index without displaying them in the frame.
    pub fn run_keys_filling_with_aliases(&self, keys: &[Key], screen: &mut Screen, aliases: &[&str]) -> io::Result<Picked> {
        with_raw(|next| self.drive_keys_with(keys, true, screen, next, true, aliases))
    }

    /// Like `run_keys`, drawing onto the caller's `screen`.
    pub fn run_keys_with(&self, keys: &[Key], screen: &mut Screen) -> io::Result<Picked> {
        with_raw(|next| self.drive_keys_with(keys, false, screen, next, false, &[]))
    }

    /// Like `run_keys_with`, keeping the caller's search query and frame across
    /// caller-owned key presses (such as `←`/`→` effort adjustments).
    pub fn run_keys_with_query(
        &self,
        keys: &[Key],
        screen: &mut Screen,
        query: &mut String,
    ) -> io::Result<Picked> {
        let picked = with_raw(|next| {
            self.drive_keys_with_query(keys, false, screen, next, true, query, None, &[])
        })?;
        Ok(match picked {
            SearchPicked::Entry(index) => Picked::Entry(index),
            SearchPicked::Key(key, index) => Picked::Key(key, index),
            SearchPicked::EmptyAction(_) | SearchPicked::Cancel => Picked::Cancel,
        })
    }

    /// Like `run_keys`, with an initial search query and an optional action
    /// offered when the query matches no entries.
    pub fn run_keys_with_search(
        &self,
        keys: &[Key],
        initial_query: &str,
        fallback: Option<SearchFallback<'_>>,
    ) -> io::Result<SearchPicked> {
        with_raw(|next| {
            let mut screen = Screen::default();
            self.drive_keys_with_search(keys, false, &mut screen, next, false, initial_query, fallback, &[])
        })
    }

    fn drive(&self, next_event: &mut dyn FnMut() -> io::Result<Option<Event>>) -> io::Result<Option<usize>> {
        Ok(match self.drive_keys(&[], false, next_event)? {
            Picked::Entry(index) => Some(index),
            _ => None,
        })
    }

    fn drive_keys(&self, keys: &[Key], fill: bool, next_event: &mut dyn FnMut() -> io::Result<Option<Event>>) -> io::Result<Picked> {
        let mut screen = Screen::default();
        self.drive_keys_with(keys, fill, &mut screen, next_event, false, &[])
    }

    /// `keep_frame_on_key` leaves the drawn frame in place when a caller-owned
    /// key is returned. A caller that redraws the same screen then repaints
    /// only the changed rows; erasing first would leave the rest blank because
    /// the screen still remembers the old frame.
    fn drive_keys_with(
        &self,
        keys: &[Key],
        fill: bool,
        screen: &mut Screen,
        next_event: &mut dyn FnMut() -> io::Result<Option<Event>>,
        keep_frame_on_key: bool,
        aliases: &[&str],
    ) -> io::Result<Picked> {
        Ok(
            match self.drive_keys_with_search(keys, fill, screen, next_event, keep_frame_on_key, "", None, aliases)? {
                SearchPicked::Entry(index) => Picked::Entry(index),
                SearchPicked::Key(key, index) => Picked::Key(key, index),
                SearchPicked::EmptyAction(_) | SearchPicked::Cancel => Picked::Cancel,
            },
        )
    }

    fn drive_keys_with_search(
        &self,
        keys: &[Key],
        fill: bool,
        screen: &mut Screen,
        next_event: &mut dyn FnMut() -> io::Result<Option<Event>>,
        keep_frame_on_key: bool,
        initial_query: &str,
        fallback: Option<SearchFallback<'_>>,
        aliases: &[&str],
    ) -> io::Result<SearchPicked> {
        let mut query = initial_query.to_owned();
        self.drive_keys_with_query(
            keys,
            fill,
            screen,
            next_event,
            keep_frame_on_key,
            &mut query,
            fallback,
            aliases,
        )
    }

    fn drive_keys_with_query(
        &self,
        keys: &[Key],
        fill: bool,
        screen: &mut Screen,
        next_event: &mut dyn FnMut() -> io::Result<Option<Event>>,
        keep_frame_on_key: bool,
        query: &mut String,
        fallback: Option<SearchFallback<'_>>,
        aliases: &[&str],
    ) -> io::Result<SearchPicked> {
        let mut selected = self.selected;
        loop {
            let shown = self.matching_with_aliases(query, aliases);
            selected = selected.min(shown.len().saturating_sub(1));
            let (cols, rows) = crate::terminal::size();
            let (lines, cursor_row, cursor_col) = self.lines_with_cursor(
                &shown,
                selected,
                query,
                cols as usize,
                rows as usize,
                fill,
                fallback,
            );
            screen.draw(&lines, cursor_row, cursor_col)?;
            let key = match next_event()? {
                Some(Event::Key(key)) => key,
                Some(Event::Paste(text)) if self.search => {
                    let clean: String = text
                        .chars()
                        .filter(|ch| !matches!(ch, '\r' | '\n'))
                        .collect();
                    if !clean.is_empty() {
                        query.push_str(&clean);
                        selected = 0;
                    }
                    continue;
                }
                _ => continue,
            };
            if query.is_empty() && super::shortcuts::requested(&Event::Key(key)) {
                screen.shortcut_popup(super::shortcuts::Context::Picker, next_event)?;
                continue;
            }
            if key.kind == KeyEventKind::Release {
                continue;
            }
            let control = key.modifiers.contains(KeyModifiers::CONTROL);
            let extra = match key.code {
                KeyCode::Char(' ') if query.is_empty() && !control => Some(Key::Space),
                KeyCode::Char(ch) if control => Some(Key::Ctrl(ch)),
                KeyCode::Char(ch) if query.is_empty() => Some(Key::Char(ch)),
                KeyCode::Tab => Some(Key::Tab),
                KeyCode::Left => Some(Key::Left),
                KeyCode::Right => Some(Key::Right),
                _ => None,
            };
            if let Some(extra) = extra.filter(|extra| keys.contains(extra)) {
                if !keep_frame_on_key {
                    screen.suspend()?;
                }
                return Ok(SearchPicked::Key(extra, shown.get(selected).copied()));
            }
            match key.code {
                KeyCode::Esc => break,
                KeyCode::Char('c') if control => break,
                KeyCode::Enter => {
                    if let Some(index) = shown.get(selected) {
                        screen.suspend()?;
                        return Ok(SearchPicked::Entry(*index));
                    } else if self.search && fallback.is_some() && !query.trim().is_empty() {
                        screen.suspend()?;
                        return Ok(SearchPicked::EmptyAction(query.trim().to_owned()));
                    }
                }
                KeyCode::Up => selected = selected.saturating_sub(1),
                KeyCode::Down => selected = (selected + 1).min(shown.len().saturating_sub(1)),
                KeyCode::Char('k') if !self.search => selected = selected.saturating_sub(1),
                KeyCode::Char('j') if !self.search => selected = (selected + 1).min(shown.len().saturating_sub(1)),
                // In a numbered list, as in the reference CLI, a digit picks its option.
                KeyCode::Char(ch) if !self.search && !control && ch.is_ascii_digit() => {
                    if let Some(index) = shown.iter().find(|index| self.entries[**index].title.starts_with(&format!("{ch}. "))) {
                        screen.suspend()?;
                        return Ok(SearchPicked::Entry(*index));
                    }
                }
                KeyCode::Char('u') if self.search && control => {
                    query.clear();
                    selected = 0;
                }
                KeyCode::Backspace if self.search => {
                    query.pop();
                    selected = 0;
                }
                KeyCode::Char(ch) if self.search && !control => {
                    query.push(ch);
                    selected = 0;
                }
                _ => {}
            }
        }
        screen.suspend()?;
        Ok(SearchPicked::Cancel)
    }

    fn matching(&self, query: &str) -> Vec<usize> {
        self.matching_with_aliases(query, &[])
    }

    fn matching_with_aliases(&self, query: &str, aliases: &[&str]) -> Vec<usize> {
        let query = query.to_lowercase();
        (0..self.entries.len())
            .filter(|index| {
                let entry = &self.entries[*index];
                query.is_empty()
                    || entry.title.to_lowercase().contains(&query)
                    || entry.detail.to_lowercase().contains(&query)
                    || aliases.get(*index).is_some_and(|alias| alias.to_lowercase().contains(&query))
            })
            .collect()
    }

    /// The frame and the row of the selected entry for inline embedding.
    pub(crate) fn render_lines(
        &self,
        selected: usize,
        query: &str,
        width: usize,
        height: usize,
        fill: bool,
    ) -> (Vec<DisplayLine>, usize) {
        let shown = self.matching(query);
        let selected = selected.min(shown.len().saturating_sub(1));
        self.lines(&shown, selected, query, width, height, fill)
    }

    /// The frame and the row of the selected entry.
    fn lines(&self, shown: &[usize], selected: usize, query: &str, width: usize, height: usize, fill: bool) -> (Vec<DisplayLine>, usize) {
        let (lines, cursor_row, _) = self.lines_with_cursor(shown, selected, query, width, height, fill, None);
        (lines, cursor_row)
    }

    /// The frame, cursor row, and cursor column. When `self.search` is true,
    /// the terminal cursor is placed inside the search box to show input focus.
    fn lines_with_cursor(
        &self,
        shown: &[usize],
        selected: usize,
        query: &str,
        width: usize,
        height: usize,
        fill: bool,
        fallback: Option<SearchFallback<'_>>,
    ) -> (Vec<DisplayLine>, usize, usize) {
        let width = width.saturating_sub(1).max(20);
        let mut lines = vec![(clipped(&format!(" {}", self.heading), width), TextStyle::Accent)];
        if let Some(subtitle) = self.subtitle {
            // Several paragraphs wrap at word boundaries.
            for paragraph in subtitle.split('\n') {
                for row in wrap_words(paragraph, width.saturating_sub(1)) {
                    lines.push((clipped(&format!(" {row}"), width), TextStyle::Muted));
                }
            }
        }
        let spaced = self.heading == "Resume session";
        let mut search_cursor: Option<(usize, usize)> = None;
        if self.search {
            let active = !query.is_empty();
            let border_style = if active { TextStyle::Selected } else { TextStyle::Border };
            // 2-space indent + `╭` + inner + `╮` fits within `width`.
            let inner_width = width.saturating_sub(4).max(16);
            let rule = "─".repeat(inner_width);
            lines.push((format!("  ╭{rule}╮"), border_style));
            let content_row = lines.len();
            let content_max = inner_width.saturating_sub(2);
            let raw_text = if active {
                format!("\u{2315} {query}\u{258f}")
            } else {
                "\u{2315} Search\u{2026}".to_owned()
            };
            let display_text = clipped(&raw_text, content_max);
            let text_width = unicode_width::UnicodeWidthStr::width(display_text.as_str());
            let pad = content_max.saturating_sub(text_width);
            let input_line = format!("  │ {display_text}{} │", " ".repeat(pad));
            lines.push((
                input_line,
                if active { TextStyle::Plain } else { TextStyle::Muted },
            ));
            let cursor_col = if active {
                // `  │ ` (4 cols) + width of `⌕ {query}`
                let prefix_width = unicode_width::UnicodeWidthStr::width(
                    clipped(&format!("\u{2315} {query}"), content_max).as_str(),
                );
                (4 + prefix_width).min(4 + content_max)
            } else {
                // `  │ ⌕ ` (6 cols) right before `Search…`
                6.min(4 + content_max)
            };
            search_cursor = Some((content_row, cursor_col));
            lines.push((format!("  ╰{rule}╯"), border_style));
            if spaced || self.heading == "Select model" {
                lines.push((String::new(), TextStyle::Plain));
            }
        }
        // An entry takes its title row, a detail row when it has one, and a blank
        // row between entries in the spaced Resume list.
        let per_entry = 1 + usize::from(shown.iter().any(|index| !self.entries[*index].detail.is_empty())) + usize::from(spaced);
        let page = height.saturating_sub(lines.len() + 3) / per_entry;
        // Other menus keep their short page; the Installed tab fills the screen.
        let page = if fill { page.max(1) } else { page.clamp(1, 8) };
        let start = selected.saturating_sub(page - 1).min(shown.len().saturating_sub(page));
        let mut list_cursor = lines.len();
        if shown.is_empty() {
            if let Some((notice, action)) = fallback
                .filter(|_| self.search && !query.trim().is_empty())
                .map(|fb| fb.resolve(query))
            {
                lines.push((clipped(&format!("   {notice}"), width), TextStyle::Muted));
                list_cursor = lines.len();
                lines.push((clipped(&format!(" \u{276f} {action}"), width), TextStyle::Selected));
            } else {
                lines.push((clipped("   No matches", width), TextStyle::Muted));
            }
        }
        for (position, index) in shown.iter().enumerate().skip(start).take(page) {
            if spaced && position > start { lines.push((String::new(), TextStyle::Plain)); }
            let entry = &self.entries[*index];
            let current = position == selected;
            if current {
                list_cursor = lines.len();
            }
            let marker = if current { " \u{276f} " } else { "   " };
            lines.push((clipped(&format!("{marker}{}", entry.title), width), if current { TextStyle::Selected } else { TextStyle::Plain }));
            if !entry.detail.is_empty() {
                lines.push((clipped(&format!("   {}", entry.detail), width), TextStyle::Muted));
            }
        }
        if self.heading == "Select model" && !self.hint.is_empty() {
            lines.push((String::new(), TextStyle::Plain));
        }
        for row in wrap_hint(self.hint, width) {
            lines.push((row, TextStyle::Muted));
        }
        let (cursor_row, cursor_col) = search_cursor.unwrap_or((list_cursor, 3));
        (lines, cursor_row, cursor_col)
    }
}

/// One tabular setting row with aligned `name`, `value`, and `description` columns.
pub struct TableRow {
    pub name: String,
    pub value: String,
    pub description: String,
    pub alias: String,
}

/// A full-height tabular picker with aligned Name / Value / Description columns,
/// wrapped descriptions, an overflow scroll hint, and a bottom-pinned key hint.
pub struct TablePicker<'a> {
    pub heading: &'a str,
    pub subtitle: Option<&'a str>,
    pub rows: &'a [TableRow],
    pub search: bool,
    pub hint: &'a str,
    pub selected: usize,
}

impl TablePicker<'_> {
    pub fn run_keys_with(&self, keys: &[Key], screen: &mut Screen) -> io::Result<Picked> {
        with_raw(|next| self.drive_keys_with(keys, screen, next))
    }

    fn drive_keys_with(
        &self,
        keys: &[Key],
        screen: &mut Screen,
        next_event: &mut dyn FnMut() -> io::Result<Option<Event>>,
    ) -> io::Result<Picked> {
        let mut selected = self.selected;
        let mut query = String::new();
        loop {
            let shown = self.matching(&query);
            selected = selected.min(shown.len().saturating_sub(1));
            let (cols, rows) = crate::terminal::size();
            let (lines, cursor_row, cursor_col) = self.lines_with_cursor(
                &shown,
                selected,
                &query,
                cols as usize,
                rows as usize,
            );
            screen.draw(&lines, cursor_row, cursor_col)?;
            let key = match next_event()? {
                Some(Event::Key(key)) => key,
                Some(Event::Paste(text)) if self.search => {
                    let clean: String = text
                        .chars()
                        .filter(|ch| !matches!(ch, '\r' | '\n'))
                        .collect();
                    if !clean.is_empty() {
                        query.push_str(&clean);
                        selected = 0;
                    }
                    continue;
                }
                _ => continue,
            };
            if query.is_empty() && super::shortcuts::requested(&Event::Key(key)) {
                screen.shortcut_popup(super::shortcuts::Context::Picker, next_event)?;
                continue;
            }
            if key.kind == KeyEventKind::Release {
                continue;
            }
            let control = key.modifiers.contains(KeyModifiers::CONTROL);
            let extra = match key.code {
                KeyCode::Char(' ') if query.is_empty() && !control => Some(Key::Space),
                KeyCode::Char(ch) if control => Some(Key::Ctrl(ch)),
                KeyCode::Char(ch) if query.is_empty() => Some(Key::Char(ch)),
                KeyCode::Tab => Some(Key::Tab),
                KeyCode::Left => Some(Key::Left),
                KeyCode::Right => Some(Key::Right),
                _ => None,
            };
            if let Some(extra) = extra.filter(|extra| keys.contains(extra)) {
                return Ok(Picked::Key(extra, shown.get(selected).copied()));
            }
            match key.code {
                KeyCode::Esc => break,
                KeyCode::Char('c') if control => break,
                KeyCode::Enter => {
                    if let Some(index) = shown.get(selected) {
                        screen.suspend()?;
                        return Ok(Picked::Entry(*index));
                    }
                }
                KeyCode::Up => selected = selected.saturating_sub(1),
                KeyCode::Down => selected = (selected + 1).min(shown.len().saturating_sub(1)),
                KeyCode::PageUp => selected = selected.saturating_sub(10),
                KeyCode::PageDown => {
                    selected = (selected + 10).min(shown.len().saturating_sub(1));
                }
                KeyCode::Home => selected = 0,
                KeyCode::End => selected = shown.len().saturating_sub(1),
                KeyCode::Char('u') if self.search && control => {
                    query.clear();
                    selected = 0;
                }
                KeyCode::Backspace if self.search => {
                    query.pop();
                    selected = 0;
                }
                KeyCode::Char(ch) if self.search && !control => {
                    query.push(ch);
                    selected = 0;
                }
                _ => {}
            }
        }
        screen.suspend()?;
        Ok(Picked::Cancel)
    }

    fn matching(&self, query: &str) -> Vec<usize> {
        let query = query.to_lowercase();
        (0..self.rows.len())
            .filter(|index| {
                let row = &self.rows[*index];
                query.is_empty()
                    || row.name.to_lowercase().contains(&query)
                    || row.value.to_lowercase().contains(&query)
                    || row.description.to_lowercase().contains(&query)
                    || row.alias.to_lowercase().contains(&query)
            })
            .collect()
    }

    pub(crate) fn render_lines(
        &self,
        selected: usize,
        query: &str,
        width: usize,
        height: usize,
    ) -> (Vec<DisplayLine>, usize, usize) {
        let shown = self.matching(query);
        let selected = selected.min(shown.len().saturating_sub(1));
        self.lines_with_cursor(&shown, selected, query, width, height)
    }

    fn lines_with_cursor(
        &self,
        shown: &[usize],
        selected: usize,
        query: &str,
        width: usize,
        height: usize,
    ) -> (Vec<DisplayLine>, usize, usize) {
        let width = width.saturating_sub(1).max(20);
        let mut lines = vec![(clipped(&format!(" {}", self.heading), width), TextStyle::Accent)];
        if let Some(subtitle) = self.subtitle {
            for paragraph in subtitle.split('\n') {
                for row in wrap_words(paragraph, width.saturating_sub(1)) {
                    lines.push((clipped(&format!(" {row}"), width), TextStyle::Muted));
                }
            }
        }
        let mut search_cursor: Option<(usize, usize)> = None;
        if self.search {
            let active = !query.is_empty();
            let border_style = if active { TextStyle::Selected } else { TextStyle::Border };
            let inner_width = width.saturating_sub(4).max(16);
            let rule = "─".repeat(inner_width);
            lines.push((format!("  ╭{rule}╮"), border_style));
            let content_row = lines.len();
            let content_max = inner_width.saturating_sub(2);
            let raw_text = if active {
                format!("\u{2315} {query}\u{258f}")
            } else {
                "\u{2315} Search\u{2026}".to_owned()
            };
            let display_text = clipped(&raw_text, content_max);
            let text_width = unicode_width::UnicodeWidthStr::width(display_text.as_str());
            let pad = content_max.saturating_sub(text_width);
            let input_line = format!("  │ {display_text}{} │", " ".repeat(pad));
            lines.push((
                input_line,
                if active { TextStyle::Plain } else { TextStyle::Muted },
            ));
            let cursor_col = if active {
                let prefix_width = unicode_width::UnicodeWidthStr::width(
                    clipped(&format!("\u{2315} {query}"), content_max).as_str(),
                );
                (4 + prefix_width).min(4 + content_max)
            } else {
                6.min(4 + content_max)
            };
            search_cursor = Some((content_row, cursor_col));
            lines.push((format!("  ╰{rule}╯"), border_style));
        }

        // Compute stable column widths across all rows so filtering does not shift columns.
        let marker_w = 3usize;
        let max_name = self
            .rows
            .iter()
            .map(|r| unicode_width::UnicodeWidthStr::width(r.name.as_str()))
            .max()
            .unwrap_or(4)
            .max(unicode_width::UnicodeWidthStr::width("Name"));
        let name_col = max_name + 2;
        let max_val = self
            .rows
            .iter()
            .map(|r| unicode_width::UnicodeWidthStr::width(r.value.as_str()))
            .max()
            .unwrap_or(5)
            .max(unicode_width::UnicodeWidthStr::width("Value"));
        let val_cap = width.saturating_sub(marker_w + name_col + 16).clamp(8, 28);
        let val_col = max_val.min(val_cap) + 2;
        let desc_col = marker_w + name_col + val_col;
        let desc_w = width.saturating_sub(desc_col);

        let header = if desc_w >= 4 {
            format!(
                "   {}{}Description",
                pad_right("Name", name_col),
                pad_right("Value", val_col)
            )
        } else {
            format!("   {}Value", pad_right("Name", name_col))
        };
        lines.push((clipped(&header, width), TextStyle::Muted));

        let hint_rows: Vec<DisplayLine> = if self.hint.is_empty() {
            Vec::new()
        } else {
            wrap_hint(self.hint, width)
                .into_iter()
                .map(|row| (row, TextStyle::Muted))
                .collect()
        };

        let body_height = height.saturating_sub(lines.len() + hint_rows.len()).max(1);
        let mut list_cursor = lines.len();

        let format_row = |row: &TableRow, current: bool| -> Vec<DisplayLine> {
            let marker = if current { " \u{276f} " } else { "   " };
            let primary_style = if current { TextStyle::Selected } else { TextStyle::Plain };
            let desc_style = if current { TextStyle::Selected } else { TextStyle::Muted };
            let name_part = pad_right(&row.name, name_col);
            let value_w = unicode_width::UnicodeWidthStr::width(row.value.as_str());
            if row.description.is_empty() {
                return vec![(
                    clipped(&format!("{marker}{name_part}{}", row.value), width),
                    primary_style,
                )];
            }
            if desc_w >= 12 {
                let wrapped = wrap_display_width(&row.description, desc_w);
                let mut out = Vec::with_capacity(wrapped.len() + 1);
                if marker_w + name_col + value_w + 2 <= desc_col {
                    let val_part = pad_right(&row.value, val_col);
                    out.push((
                        clipped(&format!("{marker}{name_part}{val_part}{}", wrapped[0]), width),
                        primary_style,
                    ));
                    let indent = " ".repeat(desc_col);
                    for cont in &wrapped[1..] {
                        out.push((clipped(&format!("{indent}{cont}"), width), desc_style));
                    }
                } else {
                    out.push((
                        clipped(&format!("{marker}{name_part}{}", row.value), width),
                        primary_style,
                    ));
                    let indent = " ".repeat(desc_col);
                    for cont in &wrapped {
                        out.push((clipped(&format!("{indent}{cont}"), width), desc_style));
                    }
                }
                out
            } else {
                let mut out = vec![(
                    clipped(&format!("{marker}{name_part}{}", row.value), width),
                    primary_style,
                )];
                let wrap_w = width.saturating_sub(3).max(8);
                for cont in wrap_display_width(&row.description, wrap_w) {
                    out.push((clipped(&format!("   {cont}"), width), desc_style));
                }
                out
            }
        };

        let mut body_lines: Vec<DisplayLine> = Vec::new();
        if shown.is_empty() {
            body_lines.push((clipped("   No matches", width), TextStyle::Muted));
        } else {
            let rendered: Vec<Vec<DisplayLine>> = shown
                .iter()
                .enumerate()
                .map(|(pos, index)| format_row(&self.rows[*index], pos == selected))
                .collect();
            let total_item_lines: usize = rendered.iter().map(Vec::len).sum();
            let overflow = total_item_lines > body_height;
            let list_budget = if overflow {
                body_height.saturating_sub(1).max(1)
            } else {
                body_height
            };

            let (start, end) = if !overflow {
                (0, shown.len())
            } else {
                // Find the smallest `start <= selected` so `rendered[start..=selected]` fits in `list_budget`.
                let mut start = selected;
                let mut used = rendered[selected].len();
                while start > 0 && used + rendered[start - 1].len() <= list_budget {
                    start -= 1;
                    used += rendered[start].len();
                }
                // Expand downward as long as subsequent items fit.
                let mut end = selected + 1;
                while end < shown.len() && used + rendered[end].len() <= list_budget {
                    used += rendered[end].len();
                    end += 1;
                }
                (start, end)
            };

            for (pos, item_lines) in rendered.iter().enumerate().take(end).skip(start) {
                if pos == selected {
                    list_cursor = lines.len() + body_lines.len();
                }
                for line in item_lines {
                    if body_lines.len() >= list_budget {
                        break;
                    }
                    body_lines.push(line.clone());
                }
            }

            if overflow {
                while body_lines.len() < list_budget {
                    body_lines.push((String::new(), TextStyle::Plain));
                }
                let above = start;
                let below = shown.len().saturating_sub(end);
                let first_num = start + 1;
                let last_num = end;
                let total = shown.len();
                let indicator = overflow_indicator(first_num, last_num, total, above, below);
                body_lines.push((clipped(&indicator, width), TextStyle::Muted));
            }
        }

        // Pad middle area so the footer hint stays pinned to the bottom of the screen.
        while body_lines.len() < body_height {
            body_lines.push((String::new(), TextStyle::Plain));
        }

        lines.extend(body_lines);
        lines.extend(hint_rows);
        let (cursor_row, cursor_col) = search_cursor.unwrap_or((list_cursor, 3));
        (lines, cursor_row, cursor_col)
    }
}

fn overflow_indicator(
    first: usize,
    last: usize,
    total: usize,
    above: usize,
    below: usize,
) -> String {
    if deepseek_code_core::config::ui_language::is_chinese() {
        match (above > 0, below > 0) {
            (true, true) => format!(
                "   显示 {first}-{last}/{total} \u{b7} \u{2191} 上方还有 {above} 项 \u{b7} \u{2193} 下方还有 {below} 项（\u{2191}/\u{2193} 滚动）"
            ),
            (false, true) => format!(
                "   显示 {first}-{last}/{total} \u{b7} \u{2193} 下方还有 {below} 项（\u{2191}/\u{2193} 滚动）"
            ),
            (true, false) => format!(
                "   显示 {first}-{last}/{total} \u{b7} \u{2191} 上方还有 {above} 项（\u{2191}/\u{2193} 滚动）"
            ),
            (false, false) => format!("   显示 {first}-{last}/{total}"),
        }
    } else {
        match (above > 0, below > 0) {
            (true, true) => format!(
                "   Showing {first}-{last} of {total} \u{b7} \u{2191} {above} more above \u{b7} \u{2193} {below} more below (\u{2191}/\u{2193} to scroll)"
            ),
            (false, true) => format!(
                "   Showing {first}-{last} of {total} \u{b7} \u{2193} {below} more below (\u{2191}/\u{2193} to scroll)"
            ),
            (true, false) => format!(
                "   Showing {first}-{last} of {total} \u{b7} \u{2191} {above} more above (\u{2191}/\u{2193} to scroll)"
            ),
            (false, false) => format!("   Showing {first}-{last} of {total}"),
        }
    }
}

fn pad_right(text: &str, target_width: usize) -> String {
    let w = unicode_width::UnicodeWidthStr::width(text);
    if w >= target_width {
        text.to_owned()
    } else {
        format!("{text}{}", " ".repeat(target_width - w))
    }
}

/// Wrap text into lines whose display width does not exceed `max_width`.
/// Prefers breaking at spaces and falls back to character boundaries for long tokens/CJK.
fn wrap_display_width(text: &str, max_width: usize) -> Vec<String> {
    let max_width = max_width.max(1);
    let mut rows: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;

    for word in text.split_whitespace() {
        let word_w = unicode_width::UnicodeWidthStr::width(word);
        if word_w <= max_width {
            if current.is_empty() {
                current.push_str(word);
                current_w = word_w;
            } else if current_w + 1 + word_w <= max_width {
                current.push(' ');
                current.push_str(word);
                current_w += 1 + word_w;
            } else {
                rows.push(std::mem::take(&mut current));
                current.push_str(word);
                current_w = word_w;
            }
        } else {
            if !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                current_w = 0;
            }
            for ch in word.chars() {
                let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if current_w + ch_w > max_width && !current.is_empty() {
                    rows.push(std::mem::take(&mut current));
                    current_w = 0;
                }
                current.push(ch);
                current_w += ch_w;
            }
        }
    }
    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
    }
    rows
}

/// One line of text input, as the reference CLI's "Rename session:".
/// Enter returns the text, Esc returns None.
pub fn text_input(heading: &str, initial: &str) -> io::Result<Option<String>> {
    with_raw(|next| edit_text(heading, initial, next))
}

fn edit_text(heading: &str, initial: &str, next_event: &mut dyn FnMut() -> io::Result<Option<Event>>) -> io::Result<Option<String>> {
    let mut screen = Screen::default();
    let mut text = initial.to_owned();
    let result = loop {
        let width = (crate::terminal::size().0 as usize).saturating_sub(1).max(20);
        let lines = vec![
            (clipped(&format!(" {heading}"), width), TextStyle::Accent),
            (clipped(&format!(" {text}"), width), TextStyle::Plain),
            (clipped(" Enter to save \u{b7} Esc to cancel", width), TextStyle::Muted),
        ];
        let column = (1 + unicode_width::UnicodeWidthStr::width(text.as_str())).min(width);
        screen.draw(&lines, 1, column)?;
        let Some(Event::Key(key)) = next_event()? else {
            continue;
        };
        if super::shortcuts::requested(&Event::Key(key)) {
            screen.shortcut_popup(super::shortcuts::Context::Text, next_event)?;
            continue;
        }
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => break None,
            KeyCode::Char('c') if control => break None,
            KeyCode::Enter => break Some(text.trim().to_owned()),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char('u') if control => text.clear(),
            KeyCode::Char(ch) if !control => text.push(ch),
            _ => {}
        }
    };
    screen.suspend()?;
    Ok(result)
}

/// A details view such as the reference CLI's "Shell details": plain lines
/// and a hint. Esc, Enter or Space close it (None); `←` returns `'<'` and
/// any of `keys` returns that key.
pub fn details(heading: &str, rows: &[String], hint: &str, keys: &[char]) -> io::Result<Option<char>> {
    details_at(heading, rows, hint, keys, false)
}

/// Like [`details`], drawing onto the caller's `screen` so a shared
/// top-anchored frame keeps every tab on row 0.
pub fn details_from_top_with(
    heading: &str,
    rows: &[String],
    hint: &str,
    keys: &[char],
    screen: &mut Screen,
) -> io::Result<Option<char>> {
    details_at_with(heading, rows, hint, keys, true, screen)
}

fn details_at(heading: &str, rows: &[String], hint: &str, keys: &[char], from_top: bool) -> io::Result<Option<char>> {
    let mut screen = Screen::default();
    details_at_with(heading, rows, hint, keys, from_top, &mut screen)
}

fn details_at_with(
    heading: &str,
    rows: &[String],
    hint: &str,
    keys: &[char],
    from_top: bool,
    screen: &mut Screen,
) -> io::Result<Option<char>> {
    let raw = terminal::is_raw_mode_enabled()?;
    if !raw {
        terminal::enable_raw_mode()?;
    }
    let mut reader = super::paste_input::Reader::new()?;
    let result = show_details(heading, rows, hint, keys, from_top, screen, &mut || reader.next(std::time::Duration::from_millis(100)));
    drop(reader);
    if !raw {
        terminal::disable_raw_mode()?;
    }
    result
}

/// Like [`details`], redrawn from `rows` about twice a second, for views of
/// work that is still running.
pub fn details_live(heading: &str, rows: &mut dyn FnMut() -> Vec<String>, hint: &str, keys: &[char]) -> io::Result<Option<char>> {
    let raw = terminal::is_raw_mode_enabled()?;
    if !raw {
        terminal::enable_raw_mode()?;
    }
    let mut reader = super::paste_input::Reader::new()?;
    let mut screen = Screen::default();
    let mut ticks = 0;
    let mut current = rows();
    let result = loop {
        let (cols, height) = crate::terminal::size();
        let width = (cols as usize).saturating_sub(1).max(20);
        let mut lines = vec![(clipped(&format!(" {heading}"), width), TextStyle::Accent)];
        let room = (height as usize).saturating_sub(4).max(1);
        let skip = current.len().saturating_sub(room);
        lines.extend(current.iter().skip(skip).map(|row| (clipped(&format!(" {row}"), width), TextStyle::Plain)));
        lines.push((clipped(&format!(" {hint}"), width), TextStyle::Muted));
        screen.draw(&lines, lines.len() - 1, 1)?;
        let event = reader.next(std::time::Duration::from_millis(100))?;
        let Some(Event::Key(key)) = event else {
            ticks += 1;
            if ticks % 5 == 0 { current = rows(); }
            continue;
        };
        if super::shortcuts::requested(&Event::Key(key)) {
            screen.shortcut_popup(super::shortcuts::Context::Details, &mut || reader.next(std::time::Duration::from_millis(100)))?;
            continue;
        }
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ') => break None,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break None,
            KeyCode::Left => break Some('<'),
            KeyCode::Char(ch) if keys.contains(&ch) => break Some(ch),
            _ => {}
        }
    };
    screen.suspend()?;
    drop(reader);
    if !raw {
        terminal::disable_raw_mode()?;
    }
    Ok(result)
}

fn show_details(
    heading: &str,
    rows: &[String],
    hint: &str,
    keys: &[char],
    from_top: bool,
    screen: &mut Screen,
    next_event: &mut dyn FnMut() -> io::Result<Option<Event>>,
) -> io::Result<Option<char>> {
    let mut offset: Option<usize> = None;
    let result = loop {
        let (cols, height) = crate::terminal::size();
        let width = (cols as usize).saturating_sub(1).max(20);
        let room = (height as usize).saturating_sub(4).max(1);
        let wrapped = wrap_rows(rows, width.saturating_sub(1));
        let limit = wrapped.len().saturating_sub(room);
        let start = offset.unwrap_or(if from_top { 0 } else { limit }).min(limit);
        offset = Some(start);
        let mut lines = vec![(clipped(&format!(" {heading}"), width), TextStyle::Accent)];
        for row in details_window(&wrapped, room, start) {
            lines.push((clipped(&format!(" {row}"), width), TextStyle::Plain));
        }
        lines.push((clipped(&format!(" {hint}"), width), TextStyle::Muted));
        screen.draw(&lines, lines.len() - 1, 1)?;
        let Some(Event::Key(key)) = next_event()? else {
            continue;
        };
        if super::shortcuts::requested(&Event::Key(key)) {
            screen.shortcut_popup(super::shortcuts::Context::Details, next_event)?;
            continue;
        }
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ') => break None,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break None,
            KeyCode::Left => break Some('<'),
            KeyCode::Right => break Some('>'),
            KeyCode::Up => offset = Some(start.saturating_sub(1)),
            KeyCode::Down => offset = Some((start + 1).min(limit)),
            KeyCode::PageUp => offset = Some(start.saturating_sub(room)),
            KeyCode::PageDown => offset = Some((start + room).min(limit)),
            KeyCode::Home => offset = Some(0),
            KeyCode::End => offset = Some(limit),
            // `j`/`k` scroll here, but only when they are not handed back.
            KeyCode::Char('k') if !keys.contains(&'k') => offset = Some(start.saturating_sub(1)),
            KeyCode::Char('j') if !keys.contains(&'j') => offset = Some((start + 1).min(limit)),
            KeyCode::Char(ch) if keys.contains(&ch) => break Some(ch),
            _ => {}
        }
    };
    screen.suspend()?;
    Ok(result)
}

/// Rows longer than `width` broken over as many rows as they need, keeping
/// the leading spaces of the row on its continuation rows.
fn wrap_rows(rows: &[String], width: usize) -> Vec<String> {
    let mut wrapped = Vec::new();
    for row in rows {
        if unicode_width::UnicodeWidthStr::width(row.as_str()) <= width {
            wrapped.push(row.clone());
            continue;
        }
        let indent: String = row.chars().take_while(|ch| *ch == ' ').collect();
        for part in wrap_words(row.trim_start(), width.saturating_sub(indent.len())) {
            wrapped.push(format!("{indent}{part}"));
        }
    }
    wrapped
}

/// The `room` rows of already wrapped `rows` starting at `offset`.
fn details_window(rows: &[String], room: usize, offset: usize) -> Vec<String> {
    let offset = offset.min(rows.len().saturating_sub(room));
    rows.iter().skip(offset).take(room).cloned().collect()
}

/// A paragraph over as many rows as it needs, broken between words.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let width = width.max(1);
    let mut rows = vec![String::new()];
    for word in text.split_whitespace() {
        let row = rows.last_mut().unwrap();
        if !row.is_empty() && row.width() + 1 + word.width() <= width {
            row.push(' ');
            row.push_str(word);
        } else {
            if row.is_empty() {
                rows.pop();
            }
            rows.extend(crate::terminal::input::editor::wrap_detail(word, width));
        }
    }
    rows
}

/// Keep an action together when possible, then wrap its words on small screens.
pub(crate) fn wrap_actions(hint: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let mut rows: Vec<String> = Vec::new();
    for action in hint.split(" · ") {
        if let Some(last) = rows.last_mut() {
            if last.width() + 3 + action.width() <= width {
                last.push_str(" · ");
                last.push_str(action);
                continue;
            }
        }
        rows.extend(wrap_words(action, width));
    }
    rows
}

pub(crate) fn wrap_hint(hint: &str, width: usize) -> Vec<String> {
    wrap_actions(hint, width.saturating_sub(1))
        .into_iter()
        .map(|row| format!(" {row}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn entries() -> Vec<Entry> {
        ["fix the parser", "add tests", "refactor parser"]
            .iter()
            .map(|title| Entry { title: title.to_string(), detail: "1 minute ago".into() })
            .collect()
    }

    #[test]
    fn empty_resume_allows_tab_scope_switch() {
        let picker = Picker { heading: "Resume session", subtitle: Some("[cwd] all"), entries: &[], search: true, hint: "Tab: cwd/all", selected: 0 };
        let mut events = vec![Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))].into_iter();
        assert_eq!(picker.drive_keys(&[Key::Tab], false, &mut || Ok(events.next())).unwrap(), Picked::Key(Key::Tab, None));
    }

    #[test]
    fn shortcuts_preserve_text_draft_and_do_not_submit_it() {
        let mut events = vec![
            Event::Key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT)),
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        ].into_iter();
        assert_eq!(edit_text("Rename", "original", &mut || Ok(events.next())).unwrap(), Some("original".into()));
    }

    #[test]
    fn resume_search_matches_running_marker_and_session_id() {
        let entries = vec![
            Entry {
                title: "[running] fix parser".into(),
                detail: "0a1b2c3d-0000-0000-0000-000000000000 · 2 minutes ago · main · 1KB"
                    .into(),
            },
            Entry {
                title: "add tests".into(),
                detail: "4e5f6a7b-0000-0000-0000-000000000000 · 3 minutes ago · main · 1KB"
                    .into(),
            },
        ];
        let picker = Picker {
            heading: "Resume session",
            subtitle: None,
            entries: &entries,
            search: true,
            hint: "",
            selected: 0,
        };
        assert_eq!(picker.matching("running"), [0], "the marker is searchable");
        assert_eq!(picker.matching("0a1b2c3d"), [0], "the session ID is searchable");
        assert_eq!(picker.matching("4e5f6a7b"), [1]);
        assert!(picker.matching("not-a-session").is_empty());
    }

    #[test]
    fn search_alias_selects_the_entry_without_changing_its_label() {
        let entries = [
            Entry { title: "Theme".into(), detail: String::new() },
            Entry { title: "Assistant name    deepseek code".into(), detail: String::new() },
        ];
        let picker = Picker { heading: "Config", subtitle: None, entries: &entries, search: true, hint: "", selected: 0 };
        let aliases = ["theme", "assistant_name"];
        assert!(picker.matching("assistant_name").is_empty());
        let shown = picker.matching_with_aliases("ASSISTANT_NAME", &aliases);
        assert_eq!(shown, [1]);
        let (lines, _) = picker.lines(&shown, 0, "ASSISTANT_NAME", 80, 24, true);
        assert!(lines.iter().any(|(text, _)| text.trim() == "❯ Assistant name    deepseek code"));
    }

    #[test]
    fn typing_filters_and_enter_returns_the_original_index() {
        let entries = entries();
        let picker = Picker { heading: "Resume session", subtitle: None, entries: &entries, search: true, hint: "Esc to cancel", selected: 0 };
        let mut keys: Vec<Event> = "refac".chars().map(|ch| Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)))
            .chain([Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))])
            .collect();
        keys.reverse();
        assert_eq!(picker.drive(&mut || Ok(keys.pop())).unwrap(), Some(2));
        let (lines, cursor_row, cursor_col) =
            picker.lines_with_cursor(&picker.matching("parser"), 1, "parser", 80, 24, false, None);
        assert!(lines[1].0.starts_with("  ╭") && lines[1].0.ends_with('╮'));
        assert_eq!(lines[1].1, TextStyle::Selected);
        assert!(lines[2].0.contains("\u{2315} parser\u{258f}"));
        assert_eq!(lines[2].1, TextStyle::Plain);
        assert!(lines[3].0.starts_with("  ╰") && lines[3].0.ends_with('╯'));
        assert_eq!(cursor_row, 2);
        assert_eq!(cursor_col, 12);
        assert!(lines.iter().any(|(text, _)| text.starts_with(" \u{276f} refactor parser")));
    }

    #[test]
    fn search_box_shows_idle_and_active_input_states_and_fallbacks() {
        let entries = entries();
        let picker = Picker {
            heading: "Resume session",
            subtitle: Some("[cwd]  all   /tmp/demo"),
            entries: &entries,
            search: true,
            hint: "Esc: cancel",
            selected: 0,
        };
        // Idle search box: muted placeholder, border style, cursor inside box.
        let (idle_lines, idle_row, idle_col) =
            picker.lines_with_cursor(&[0, 1, 2], 0, "", 60, 24, false, None);
        assert!(idle_lines[2].0.starts_with("  ╭") && idle_lines[2].0.ends_with('╮'));
        assert_eq!(idle_lines[2].1, TextStyle::Border);
        assert!(idle_lines[3].0.contains("\u{2315} Search\u{2026}"));
        assert_eq!(idle_lines[3].1, TextStyle::Muted);
        assert!(idle_lines[4].0.starts_with("  ╰") && idle_lines[4].0.ends_with('╯'));
        assert_eq!(idle_lines[5].0, "");
        assert_eq!(idle_row, 3);
        assert_eq!(idle_col, 6);

        // Stage 1 fallback: no title match -> offers content search on Enter.
        let fallback = SearchFallback {
            secondary_query: None,
            secondary_notice: "No matches in titles or conversation contents",
            secondary_action_prefix: "Start AI database search session for ",
            default_notice: "No title matches",
            default_action_prefix: "Search conversation contents for ",
            action_suffix: " (Enter to confirm)",
        };
        let (stage1_lines, _, _) =
            picker.lines_with_cursor(&[], 0, "needle", 80, 24, false, Some(fallback));
        assert!(stage1_lines.iter().any(|(t, _)| t.contains("No title matches")));
        assert!(stage1_lines
            .iter()
            .any(|(t, s)| t.contains("Search conversation contents for \"needle\" (Enter to confirm)") && *s == TextStyle::Selected));

        // Pressing Enter on empty match returns EmptyAction(query).
        let mut keys = vec![Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))];
        let picked = picker
            .drive_keys_with_search(
                &[Key::Tab],
                false,
                &mut Screen::default(),
                &mut || Ok(keys.pop()),
                false,
                "needle",
                Some(fallback),
                &[],
            )
            .unwrap();
        assert_eq!(picked, SearchPicked::EmptyAction("needle".into()));

        // Stage 2 fallback: same query after content miss offers AI DB search;
        // editing the query resets back to Stage 1 content search.
        let stage2_fallback = SearchFallback {
            secondary_query: Some("needle"),
            ..fallback
        };
        let (stage2_lines, _, _) =
            picker.lines_with_cursor(&[], 0, "needle", 80, 24, false, Some(stage2_fallback));
        assert!(stage2_lines
            .iter()
            .any(|(t, _)| t.contains("Start AI database search session for \"needle\" (Enter to confirm)")));

        let (edited_lines, _, _) =
            picker.lines_with_cursor(&[], 0, "other", 80, 24, false, Some(stage2_fallback));
        assert!(edited_lines
            .iter()
            .any(|(t, _)| t.contains("Search conversation contents for \"other\" (Enter to confirm)")));
    }

    #[test]
    fn extra_keys_return_with_the_selected_entry_and_text_input_edits() {
        let entries = entries();
        let picker = Picker { heading: "Resume session", subtitle: None, entries: &entries, search: true, hint: "", selected: 1 };
        let mut keys = vec![Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE))];
        assert_eq!(picker.drive_keys(&[Key::Space], false, &mut || Ok(keys.pop())).unwrap(), Picked::Key(Key::Space, Some(1)));
        // Once searching, Space is text.
        let mut keys = vec![
            Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
        ];
        assert_eq!(picker.drive_keys(&[Key::Space, Key::Ctrl('r')], false, &mut || Ok(keys.pop())).unwrap(), Picked::Key(Key::Ctrl('r'), Some(0)));
        let mut keys: Vec<Event> = [KeyCode::Enter, KeyCode::Char('x'), KeyCode::Backspace].into_iter().map(|code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE))).collect();
        assert_eq!(edit_text("Rename session:", "old", &mut || Ok(keys.pop())).unwrap().as_deref(), Some("olx"));
    }

    #[test]
    fn long_hints_wrap_between_parts() {
        assert_eq!(wrap_hint("Ctrl+A to show all projects \u{b7} Space to preview \u{b7} Esc to cancel", 50), [" Ctrl+A to show all projects \u{b7} Space to preview", " Esc to cancel"]);
    }

    #[test]
    fn details_close_or_return_their_keys() {
        let rows = vec!["Status:   running".to_owned()];
        let mut keys = vec![Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)), Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE))];
        assert_eq!(show_details("Shell details", &rows, "", &['x'], false, &mut Screen::default(), &mut || Ok(keys.pop())).unwrap(), Some('x'));
        let mut keys = vec![Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))];
        assert_eq!(show_details("Shell details", &rows, "", &['x'], false, &mut Screen::default(), &mut || Ok(keys.pop())).unwrap(), None);
    }

    #[test]
    fn shared_top_anchored_screen_keeps_each_tab_at_row_zero() {
        let entries = entries();
        let first = Picker { heading: "Tab one", subtitle: None, entries: &entries, search: false, hint: "", selected: 0 };
        let (lines, cursor) = first.lines(&[0, 1, 2], 0, "", 80, 24, true);
        let mut screen = Screen::top_anchored();
        let mut out = Vec::new();
        screen.draw_top_anchored_to(&mut out, &lines, cursor, 3, 24).unwrap();
        let output = String::from_utf8(out).unwrap();
        assert!(output.starts_with("\x1b[1;1H"), "{output:?}");
        assert!(!output.contains("\r\n"), "{output:?}");

        // Another tab draws over the same frame: its header also lands on row 0
        // and the taller tab's leftover rows are cleared.
        let second = Picker { heading: "Tab two", subtitle: None, entries: &entries, search: false, hint: "", selected: 0 };
        let (lines, cursor) = second.lines(&[0], 0, "", 80, 24, true);
        let mut out = Vec::new();
        screen.draw_top_anchored_to(&mut out, &lines, cursor, 3, 24).unwrap();
        let output = String::from_utf8(out).unwrap();
        assert!(output.starts_with("\x1b[1;1H"), "{output:?}");
        assert!(output.contains("\x1b[J"), "{output:?}");
    }

    #[test]
    fn esc_cancels_and_arrows_stay_in_range() {
        let entries = entries();
        let picker = Picker { heading: "Rewind", subtitle: Some("Restore"), entries: &entries, search: false, hint: "", selected: 2 };
        let mut keys = vec![
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        ];
        assert_eq!(picker.drive(&mut || Ok(keys.pop())).unwrap(), None);
        let mut keys = vec![
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE)),
        ];
        assert_eq!(picker.drive(&mut || Ok(keys.pop())).unwrap(), Some(1));
    }

    #[test]
    fn filling_picker_uses_the_terminal_height() {
        let entries: Vec<Entry> = (0..30)
            .map(|index| Entry { title: format!("entry {index}"), detail: String::new() })
            .collect();
        let picker = Picker { heading: "Plugins", subtitle: None, entries: &entries, search: false, hint: "", selected: 0 };
        let shown: Vec<usize> = (0..entries.len()).collect();
        let count = |fill| {
            let (lines, _) = picker.lines(&shown, 0, "", 120, 40, fill);
            lines.iter().filter(|(line, _)| line.contains("entry ")).count()
        };
        // A one-line entry needs one row, so all 30 fit in 40 - heading - 3 rows.
        assert!(count(true) >= 30, "fill = {}", count(true));
        assert_eq!(count(false), 8);

        let detailed: Vec<Entry> = (0..30)
            .map(|index| Entry { title: format!("entry {index}"), detail: format!("detail {index}") })
            .collect();
        let picker = Picker { heading: "Plugins", subtitle: None, entries: &detailed, search: false, hint: "", selected: 0 };
        let (lines, _) = picker.lines(&shown, 0, "", 120, 40, true);
        let rows = lines.iter().filter(|(line, _)| line.contains("entry ")).count();
        // Two rows per detailed entry: (40 - heading - 3) / 2.
        assert_eq!(rows, 18);
    }

    #[test]
    fn long_rows_wrap_and_details_window_starts_at_the_offset() {
        let text = "word word word word word word word word word word word word word";
        assert!(text.len() >= 60, "{}", text.len());
        let wrapped = wrap_rows(&[text.to_owned()], 30);
        assert!(wrapped.len() >= 2, "{wrapped:?}");
        assert!(wrapped.iter().all(|row| unicode_width::UnicodeWidthStr::width(row.as_str()) <= 30));

        // A row's leading spaces stay on the rows it wraps onto.
        let indented = wrap_rows(&[format!("  {text}")], 30);
        assert!(indented.len() >= 2, "{indented:?}");
        assert!(indented.iter().all(|row| row.starts_with("  ")), "{indented:?}");

        let rows: Vec<String> = (0..20).map(|index| format!("row {index}")).collect();
        let rows = wrap_rows(&rows, 30);
        assert_eq!(details_window(&rows, 5, 0), rows[..5].to_vec());
        assert_eq!(details_window(&rows, 5, 18), rows[15..].to_vec());

        // A row exactly `width - 1` columns wide stays one row.
        let exact = "x".repeat(29);
        assert_eq!(wrap_rows(&[exact], 29).len(), 1);
    }

    #[test]
    fn search_picker_preserves_query_across_left_right_keys() {
        let entries = vec![
            Entry { title: "deepseek:deepseek-chat(default)".into(), detail: String::new() },
            Entry { title: "java-llm-proxy:gpt-6.2-astra(default) \u{2714}".into(), detail: String::new() },
        ];
        let picker = Picker {
            heading: "Select model",
            subtitle: None,
            entries: &entries,
            search: true,
            hint: "Enter to switch \u{b7} Esc to cancel \u{b7} \u{2190}/\u{2192} to adjust effort",
            selected: 0,
        };
        let mut events = vec![
            Event::Key(crossterm::event::KeyEvent::from(KeyCode::Char('a'))),
            Event::Key(crossterm::event::KeyEvent::from(KeyCode::Char('s'))),
            Event::Key(crossterm::event::KeyEvent::from(KeyCode::Right)),
        ]
        .into_iter();
        let mut query = String::new();
        let mut screen = Screen::default();
        let picked = picker
            .drive_keys_with_query(
                &[Key::Left, Key::Right],
                false,
                &mut screen,
                &mut || Ok(events.next()),
                true,
                &mut query,
                None,
                &[],
            )
            .unwrap();
        assert_eq!(query, "as");
        assert_eq!(picked, SearchPicked::Key(Key::Right, Some(1)));

        // Verify the rendered frame includes the Search box, provider:model(effort), and new footer hint.
        let (lines, _) = picker.render_lines(0, "", 120, 24, false);
        let plain: String = lines.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>().join("\n");
        assert!(plain.contains("Select model"), "{plain}");
        assert!(plain.contains("Search\u{2026}"), "{plain}");
        assert!(plain.contains("java-llm-proxy:gpt-6.2-astra(default) \u{2714}"), "{plain}");
        assert!(plain.contains("Enter to switch \u{b7} Esc to cancel \u{b7} \u{2190}/\u{2192} to adjust effort"), "{plain}");
    }

    #[test]
    fn table_picker_aligns_columns_wraps_description_and_pins_footer_with_overflow_hint() {
        let rows: Vec<TableRow> = vec![
            TableRow {
                name: "Model".into(),
                value: "deepseek-v4.1".into(),
                description: String::new(),
                alias: "model".into(),
            },
            TableRow {
                name: "Language".into(),
                value: "auto".into(),
                description: "auto follows system locale \u{b7} en English \u{b7} zh 中文".into(),
                alias: "language".into(),
            },
            TableRow {
                name: "Color scheme".into(),
                value: "default".into(),
                description: "default uses theme colors \u{b7} e-ink uses the terminal foreground for pale text".into(),
                alias: "color-scheme".into(),
            },
            TableRow {
                name: "Tool display".into(),
                value: "default".into(),
                description: "default shows result previews \u{b7} compact shows clickable tool headers".into(),
                alias: "tool-display".into(),
            },
            TableRow {
                name: "Theme".into(),
                value: "dark".into(),
                description: String::new(),
                alias: "theme".into(),
            },
            TableRow {
                name: "Focus mode".into(),
                value: "false".into(),
                description: String::new(),
                alias: "focus".into(),
            },
        ];
        let hint = "Type to filter \u{b7} Enter/Space to change \u{b7} \u{2190}/\u{2192} to switch tabs \u{b7} Esc to close";
        let picker = TablePicker {
            heading: "Settings   Status   [Config]   Usage    Stats",
            subtitle: None,
            rows: &rows,
            search: true,
            hint,
            selected: 0,
        };

        // 1) Wide screen where all rows fit: footer is still pinned at bottom, no overflow hint.
        let (lines, _, _) = picker.render_lines(0, "", 120, 20);
        assert_eq!(lines.len(), 20);
        assert_eq!(lines.last().unwrap().0.trim(), hint);
        let header_line = &lines[4].0;
        let desc_col = header_line.find("Description").expect("Description header");
        let color_line = lines
            .iter()
            .find(|(t, _)| t.contains("Color scheme"))
            .expect("Color scheme row");
        assert_eq!(
            color_line.0.find("default uses theme colors"),
            Some(desc_col),
            "description must align with Description header: {color_line:?}"
        );
        assert!(!lines.iter().any(|(t, _)| t.contains("more below") || t.contains("下方还有")));

        // 2) Narrower width forces long descriptions to wrap, aligned at desc_col.
        let (narrow, _, _) = picker.render_lines(2, "", 80, 20);
        let narrow_desc_col = narrow[4].0.find("Description").expect("Description header");
        let cs_idx = narrow
            .iter()
            .position(|(t, _)| t.contains("Color scheme"))
            .expect("Color scheme row");
        let cont = &narrow[cs_idx + 1].0;
        assert!(
            cont.starts_with(&" ".repeat(narrow_desc_col)),
            "wrapped description must indent to desc_col ({narrow_desc_col}): {cont:?}"
        );

        // 3) Short terminal height triggers overflow indicator right above the bottom footer.
        let (short, _, _) = picker.render_lines(0, "", 120, 10);
        assert_eq!(short.len(), 10);
        assert_eq!(short.last().unwrap().0.trim(), hint);
        let overflow_line = &short[short.len() - 2].0;
        assert!(
            overflow_line.contains("more below") || overflow_line.contains("下方还有"),
            "expected overflow hint above footer, got: {overflow_line:?}"
        );
    }
}
