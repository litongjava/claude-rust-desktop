//! Interactive `/alias` panel, laid out like `/provider`: a searchable list of
//! this project's aliases and a form to add or edit one.
use crate::provider_panel::{search_box_lines, PanelScreen};
use crate::terminal::input::editor::{clipped, DisplayLine, Screen, TextStyle};
use crate::terminal::{paste_input::Reader, prompt_display};
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use deepseek_code_core::skills::aliases::{self, Alias};
use std::path::{Path, PathBuf};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

const LABEL_WIDTH: usize = 13;
const FIELDS: [&str; 3] = ["name", "description", "prompt"];
const PROMPT: usize = 2;

#[derive(Default)]
struct Field {
    chars: Vec<char>,
    cursor: usize,
}

impl Field {
    fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        Self {
            cursor: chars.len(),
            chars,
        }
    }
    fn text(&self) -> String {
        self.chars.iter().collect()
    }
    fn insert(&mut self, text: &str) {
        for ch in text.chars() {
            self.chars.insert(self.cursor, ch);
            self.cursor += 1;
        }
    }
}

struct Form {
    previous: Option<Alias>,
    fields: [Field; 3],
    field: usize,
    error: Option<String>,
}

impl Form {
    fn new(previous: Option<Alias>) -> Self {
        let fields = match &previous {
            Some(alias) => {
                [&alias.name, &alias.description, &alias.prompt].map(|text| Field::new(text))
            }
            None => Default::default(),
        };
        Self {
            previous,
            fields,
            field: 0,
            error: None,
        }
    }
}

enum View {
    List,
    Form(Form),
    Delete(Alias),
}

enum Row {
    Saved(Alias),
    Invalid(String),
}

impl Row {
    fn fields(&self) -> (&str, &str) {
        match self {
            Row::Saved(alias) => (&alias.name, &alias.description),
            Row::Invalid(file) => (file, "Invalid alias file"),
        }
    }
}

struct Panel {
    data_dir: PathBuf,
    workspace: PathBuf,
    root: String,
    rows: Vec<Row>,
    filter: String,
    selected: usize,
    notice: Option<(String, TextStyle)>,
    view: View,
}

/// Built-in commands are matched first, so an alias with their name never runs.
fn save(data_dir: &Path, workspace: &Path, form: &Form) -> Result<String> {
    let [name, description, prompt] = [0, 1, 2].map(|field| form.fields[field].text());
    let name = name.trim().trim_start_matches('/').to_owned();
    aliases::save(
        data_dir,
        workspace,
        form.previous.as_ref(),
        &name,
        &description,
        &prompt,
    )?;
    Ok(name)
}

impl Panel {
    fn load(data_dir: &Path, workspace: &Path) -> Result<Self> {
        let mut panel = Self {
            data_dir: data_dir.to_path_buf(),
            workspace: workspace.to_path_buf(),
            root: aliases::project_root(workspace).display().to_string(),
            rows: Vec::new(),
            filter: String::new(),
            selected: 0,
            notice: None,
            view: View::List,
        };
        panel.reload()?;
        Ok(panel)
    }

    fn reload(&mut self) -> Result<()> {
        let loaded = aliases::load(&self.data_dir, &self.workspace)?;
        self.rows = loaded.entries.into_iter().map(Row::Saved).collect();
        self.rows.extend(loaded.invalid.into_iter().map(|path| {
            Row::Invalid(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )
        }));
        Ok(())
    }

    fn visible(&self) -> Vec<&Row> {
        let filter = self.filter.to_lowercase();
        self.rows
            .iter()
            .filter(|row| {
                let (name, description) = row.fields();
                name.to_lowercase().contains(&filter)
                    || description.to_lowercase().contains(&filter)
            })
            .collect()
    }

    fn render(&self, cols: usize, rows: usize) -> (Vec<DisplayLine>, usize, usize) {
        let width = cols.saturating_sub(1).max(40);
        let height = rows.max(12);
        let mut lines = vec![
            ("\u{2500}".repeat(width), TextStyle::Border),
            (
                clipped(&format!("  alias \u{b7} {}", self.root), width),
                TextStyle::Plain,
            ),
        ];
        match &self.view {
            View::List => self.render_list(lines, width, height),
            View::Form(form) => render_form(form, lines, width, height),
            View::Delete(alias) => {
                lines.push((String::new(), TextStyle::Plain));
                lines.push((
                    clipped(&format!("  Delete alias /{}?", alias.name), width),
                    TextStyle::Accent,
                ));
                lines.push((String::new(), TextStyle::Plain));
                lines.push((
                    clipped("  [ enter confirm delete ] \u{b7} [ esc cancel ]", width),
                    TextStyle::Muted,
                ));
                (lines, 3, 2)
            }
        }
    }

    fn render_list(
        &self,
        mut lines: Vec<DisplayLine>,
        width: usize,
        height: usize,
    ) -> (Vec<DisplayLine>, usize, usize) {
        let (search, row, cursor_col) = search_box_lines(&self.filter, width);
        let cursor_row = lines.len() + row;
        lines.extend(search);
        let visible = self.visible();
        let selected = self.selected.min(visible.len().saturating_sub(1));
        let room = height
            .saturating_sub(lines.len() + 3 + usize::from(self.notice.is_some()))
            .max(1);
        let start = (selected + 1).saturating_sub(room);
        let end = (start + room).min(visible.len());
        lines.push((
            format!("  \u{2191}{start} \u{2193}{}", visible.len() - end),
            TextStyle::Muted,
        ));
        if visible.is_empty() {
            let text = if self.rows.is_empty() {
                "  No aliases in this project. Press ^a to add one."
            } else {
                "  No matching aliases"
            };
            lines.push((clipped(text, width), TextStyle::Muted));
        }
        let column = visible
            .iter()
            .map(|row| row.fields().0.width())
            .max()
            .unwrap_or(0);
        for (index, row) in visible.iter().enumerate().take(end).skip(start) {
            let (name, description) = row.fields();
            let prefix = if matches!(row, Row::Saved(_)) {
                "/"
            } else {
                ""
            };
            let padding = " ".repeat(column - name.width());
            let description = description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let marker = if index == selected { ">" } else { " " };
            lines.push((
                clipped(
                    &format!("{marker} {prefix}{name}{padding}   {description}"),
                    width,
                ),
                if index == selected {
                    TextStyle::Selected
                } else {
                    TextStyle::Plain
                },
            ));
        }
        lines.push((String::new(), TextStyle::Plain));
        if let Some((notice, style)) = &self.notice {
            lines.push((clipped(&format!("  {notice}"), width), *style));
        }
        let footer = if visible.is_empty() {
            "  [ ^a Add ] \u{b7} esc close"
        } else {
            "  [ ^a Add ] \u{b7} [ ^d Delete ] \u{b7} up/dn select \u{b7} enter edit \u{b7} esc close"
        };
        lines.push((clipped(footer, width), TextStyle::Muted));
        (lines, cursor_row, cursor_col)
    }

    fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        match &mut self.view {
            View::List => {
                self.filter
                    .extend(text.chars().filter(|ch| !ch.is_control()));
                self.selected = 0;
            }
            View::Form(form) => {
                let multiline = form.field == PROMPT;
                let text: String = text
                    .chars()
                    .filter(|ch| !ch.is_control() || multiline && matches!(ch, '\n' | '\t'))
                    .collect();
                form.fields[form.field].insert(&text);
            }
            View::Delete(_) => {}
        }
    }

    /// Returns `false` when the panel closes.
    fn key(&mut self, key: KeyEvent, cols: usize) -> Result<bool> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.view {
            View::List => {
                self.notice = None;
                let visible = self.visible();
                let last = visible.len().saturating_sub(1);
                let selected = self.selected.min(last);
                let current = visible.get(selected).and_then(|row| match row {
                    Row::Saved(alias) => Some(alias.clone()),
                    Row::Invalid(_) => None,
                });
                self.selected = selected;
                match key.code {
                    KeyCode::Esc => return Ok(false),
                    KeyCode::Up => self.selected = selected.saturating_sub(1),
                    KeyCode::Down => self.selected = (selected + 1).min(last),
                    KeyCode::Char('a') if control => self.view = View::Form(Form::new(None)),
                    KeyCode::Char('d') if control => {
                        if let Some(alias) = current {
                            self.view = View::Delete(alias);
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(alias) = current {
                            self.view = View::Form(Form::new(Some(alias)));
                        }
                    }
                    KeyCode::Char('e') if control => {
                        if let Some(alias) = current {
                            self.view = View::Form(Form::new(Some(alias)));
                        }
                    }
                    KeyCode::Backspace => {
                        self.filter.pop();
                        self.selected = 0;
                    }
                    KeyCode::Char(ch) if !control => {
                        self.filter.push(ch);
                        self.selected = 0;
                    }
                    _ => {}
                }
            }
            View::Delete(alias) => match key.code {
                KeyCode::Esc => self.view = View::List,
                KeyCode::Enter => {
                    let name = alias.name.clone();
                    let result = aliases::remove(alias);
                    self.view = View::List;
                    self.reload()?;
                    self.notice = Some(match result {
                        Ok(()) => (format!("Deleted /{name}"), TextStyle::Success),
                        Err(error) => (format!("{error:#}"), TextStyle::Accent),
                    });
                }
                _ => {}
            },
            View::Form(form) => {
                form.error = None;
                let newline = form.field == PROMPT
                    && (control && key.code == KeyCode::Char('j')
                        || key.code == KeyCode::Enter
                            && key
                                .modifiers
                                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT));
                if newline {
                    form.fields[PROMPT].insert("\n");
                    return Ok(true);
                }
                let prompt = form.field == PROMPT;
                let field = &mut form.fields[form.field];
                let vertical = |field: &Field, down| {
                    prompt
                        .then(|| {
                            prompt_display::vertical_cursor(
                                "",
                                &field.chars,
                                field.cursor,
                                prompt_width(cols.saturating_sub(1).max(40)),
                                down,
                            )
                        })
                        .flatten()
                };
                match key.code {
                    KeyCode::Esc => self.view = View::List,
                    KeyCode::Enter => match save(&self.data_dir, &self.workspace, form) {
                        Ok(name) => {
                            self.view = View::List;
                            self.filter.clear();
                            self.reload()?;
                            self.selected = self
                                .rows
                                .iter()
                                .position(|row| matches!(row, Row::Saved(alias) if alias.name == name))
                                .unwrap_or(0);
                            self.notice = Some((format!("Saved /{name}"), TextStyle::Success));
                        }
                        Err(error) => form.error = Some(format!("{error:#}")),
                    },
                    KeyCode::Tab => form.field = (form.field + 1) % FIELDS.len(),
                    KeyCode::BackTab => form.field = (form.field + FIELDS.len() - 1) % FIELDS.len(),
                    KeyCode::Up => match vertical(field, false) {
                        Some(cursor) => field.cursor = cursor,
                        None => form.field = form.field.saturating_sub(1),
                    },
                    KeyCode::Down => match vertical(field, true) {
                        Some(cursor) => field.cursor = cursor,
                        None => form.field = (form.field + 1).min(PROMPT),
                    },
                    KeyCode::Left => field.cursor = field.cursor.saturating_sub(1),
                    KeyCode::Right => field.cursor = (field.cursor + 1).min(field.chars.len()),
                    KeyCode::Home => field.cursor = 0,
                    KeyCode::End => field.cursor = field.chars.len(),
                    KeyCode::Backspace if field.cursor > 0 => {
                        field.cursor -= 1;
                        field.chars.remove(field.cursor);
                    }
                    KeyCode::Delete if field.cursor < field.chars.len() => {
                        field.chars.remove(field.cursor);
                    }
                    KeyCode::Char('u') if control => *field = Field::default(),
                    KeyCode::Char(ch) if !control => field.insert(&ch.to_string()),
                    _ => {}
                }
            }
        }
        Ok(true)
    }
}

fn prompt_width(width: usize) -> usize {
    width.saturating_sub(2 + LABEL_WIDTH).max(4)
}

fn render_form(
    form: &Form,
    mut lines: Vec<DisplayLine>,
    width: usize,
    height: usize,
) -> (Vec<DisplayLine>, usize, usize) {
    lines.push((String::new(), TextStyle::Plain));
    let (mut cursor_row, mut cursor_col) = (0, 0);
    for (index, (label, field)) in FIELDS.iter().zip(&form.fields).enumerate() {
        let selected = index == form.field;
        let (rows, positions) = prompt_display::layout("", &field.chars, prompt_width(width));
        let (row, cell) = positions.get(field.cursor).copied().unwrap_or_default();
        // Two rows for the other fields, and the blank, error, and hint rows below.
        let room = if index == PROMPT {
            height.saturating_sub(lines.len() + 4).max(1)
        } else {
            1
        };
        let first = (row + 1).saturating_sub(room);
        if selected {
            cursor_row = lines.len() + row - first;
            cursor_col = (2 + LABEL_WIDTH + cell).min(width.saturating_sub(1));
        }
        let style = if selected {
            TextStyle::Selected
        } else {
            TextStyle::Plain
        };
        let marker = if selected { ">" } else { " " };
        for part in 0..rows.len().saturating_sub(first).clamp(1, room) {
            let text = rows.get(first + part).map_or("", String::as_str);
            let head = if part == 0 {
                format!("{marker} {label:<LABEL_WIDTH$}")
            } else {
                " ".repeat(2 + LABEL_WIDTH)
            };
            lines.push((clipped(&format!("{head}{text}"), width), style));
        }
    }
    lines.push((String::new(), TextStyle::Plain));
    if let Some(error) = &form.error {
        lines.push((clipped(&format!("  {error}"), width), TextStyle::Accent));
    }
    lines.push((
        clipped(
            "  tab next field \u{b7} ^j new line in prompt \u{b7} [ enter save ] \u{b7} [ esc cancel ]",
            width,
        ),
        TextStyle::Muted,
    ));
    (lines, cursor_row, cursor_col)
}

/// The list for terminals without a panel.
pub(crate) fn text(data_dir: &Path, workspace: &Path) -> Result<String> {
    let loaded = aliases::load(data_dir, workspace)?;
    let mut rows: Vec<String> = loaded
        .entries
        .iter()
        .map(|alias| format!("/{}  {}", alias.name, alias.description))
        .collect();
    if rows.is_empty() {
        rows.push(format!(
            "No aliases in this project. Add one as {}",
            loaded.directory
                .join("NAME.md")
                .display()
        ));
    }
    rows.extend(
        loaded
            .invalid
            .iter()
            .map(|path| format!("Invalid alias file: {}", path.display())),
    );
    Ok(rows.join("\n"))
}

pub(crate) fn run(data_dir: &Path, workspace: &Path) -> Result<()> {
    let mut panel = Panel::load(data_dir, workspace)?;
    let _guard = PanelScreen::enter()?;
    let mut reader = Reader::new()?;
    let mut screen = Screen::default();
    loop {
        let (cols, rows) = crate::terminal::size();
        let (lines, row, col) = panel.render(cols as usize, rows as usize);
        screen.draw(&lines, row, col)?;
        match reader.next(Duration::from_millis(100))? {
            Some(Event::Resize(_, rows)) => {
                screen.resized(rows)?;
                screen.reflow();
            }
            Some(Event::Paste(text)) => panel.paste(&text),
            Some(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                let interrupt =
                    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
                if interrupt || !panel.key(key, cols as usize)? {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn press(panel: &mut Panel, keys: &[KeyEvent]) {
        for key in keys {
            assert!(panel.key(*key, 100).unwrap());
        }
    }

    fn screen(panel: &Panel) -> String {
        let (lines, row, _) = panel.render(100, 30);
        assert!(row < lines.len() && lines.len() <= 30);
        lines.into_iter().map(|(text, _)| text + "\n").collect()
    }

    #[tokio::test]
    async fn alias_panel_reports_directory_errors_without_blocking_command_discovery() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("project");
        std::fs::create_dir(&work).unwrap();
        let paths =
            deepseek_code_core::runtime::RuntimePaths::new(root.path().join("data")).unwrap();
        std::fs::create_dir_all(paths.data_dir.join("alias")).unwrap();
        std::fs::write(paths.data_dir.join("alias/project"), "not a directory").unwrap();
        assert!(Panel::load(&paths.data_dir, &work).is_err());
        assert!(text(&paths.data_dir, &work).is_err());
        assert!(crate::skill_commands::load_for_workspace(&paths, &work)
            .await
            .is_ok());
        for line in ["ordinary message", "/unrelated"] {
            assert_eq!(
                aliases::resolve(&paths.data_dir, &work, line).unwrap(),
                None
            );
        }
    }

    #[test]
    fn alias_panel_lists_each_invalid_file() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("project");
        std::fs::create_dir(&work).unwrap();
        let dir = root.path().join("alias/project");
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["help", "new"] {
            std::fs::write(dir.join(format!("{name}.md")), "saved by hand").unwrap();
        }
        let panel = Panel::load(root.path(), &work).unwrap();
        let rows = screen(&panel);
        for name in ["help.md", "new.md"] {
            assert!(rows
                .lines()
                .any(|line| line.contains(name) && line.contains("Invalid alias file")));
        }
    }

    #[test]
    fn alias_panel_adds_edits_filters_and_deletes() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let work = temp.path().join("app");
        std::fs::create_dir_all(work.join(".git")).unwrap();
        let mut panel = Panel::load(&data, &work).unwrap();
        assert!(screen(&panel).contains("No aliases in this project. Press ^a to add one."));

        press(&mut panel, &[control('a')]);
        panel.paste("/pull\n");
        press(&mut panel, &[KeyCode::Tab.into(), KeyCode::Tab.into()]);
        panel.paste("Pull these repositories:\r\n- D:\\code\\docs");
        press(&mut panel, &[control('j')]);
        panel.paste("- D:\\code\\sdk");
        let form = screen(&panel);
        assert!(
            form.contains("> prompt       Pull these repositories:\n"),
            "{form}"
        );
        assert!(form.contains("- D:\\code\\sdk"), "{form}");
        press(&mut panel, &[KeyCode::Enter.into()]);
        assert!(screen(&panel).contains("> /pull   Pull these repositories:"));
        assert!(screen(&panel).contains("Saved /pull"));
        let saved = aliases::load(&data, &work).unwrap().entries;
        assert_eq!(
            saved[0].prompt,
            "Pull these repositories:\n- D:\\code\\docs\n- D:\\code\\sdk"
        );

        // A built-in name stays in the form with the reason.
        press(&mut panel, &[control('a')]);
        panel.paste("help");
        press(&mut panel, &[KeyCode::Enter.into()]);
        assert!(screen(&panel).contains("/help is a built-in command"));
        press(&mut panel, &[KeyCode::Esc.into()]);

        press(&mut panel, &[KeyCode::Enter.into(), control('u')]);
        panel.paste("sync");
        press(&mut panel, &[KeyCode::Enter.into()]);
        assert!(screen(&panel).contains("> /sync   Pull"));

        panel.paste("nothing");
        assert!(screen(&panel).contains("No matching aliases"));
        press(&mut panel, &[KeyCode::Backspace.into(); 7]);
        press(&mut panel, &[control('d')]);
        assert!(screen(&panel).contains("Delete alias /sync?"));
        press(&mut panel, &[KeyCode::Enter.into()]);
        assert!(aliases::load(&data, &work).unwrap().entries.is_empty());
        assert!(!panel.key(KeyCode::Esc.into(), 100).unwrap());
    }

    #[test]
    fn alias_panel_keeps_the_cursor_visible_in_a_long_prompt() {
        let mut form = Form::new(None);
        form.field = PROMPT;
        form.fields[PROMPT].insert(&"中文 step\n".repeat(60));
        let (lines, row, col) = render_form(&form, Vec::new(), 40, 12);
        assert!(lines.len() <= 12 && row < lines.len() && col < 40);
        assert!(lines.iter().all(|(text, _)| text.width() <= 40));
    }
}
