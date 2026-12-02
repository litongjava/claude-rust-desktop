//! Interactive `/mode` management panel modeled on `/provider`:
//! browse modes, activate a mode, create or edit modes with searchable
//! multi-select checklists for MCP servers and skills, and delete custom modes.
use crate::session::Session;
use crate::terminal::input::editor::{clipped, DisplayLine, Screen, TextStyle};
use crate::terminal::paste_input::Reader;
use anyhow::Result;
use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use deepseek_code_core::{
    mcp::states::{self as mcp_states, McpState},
    modes::{self, ModeConfig, ModesStore, ResourceFilter, DEFAULT_MODE_ID},
    runtime::RuntimePaths,
    skills::states::{self as skill_states, SkillState},
};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

/// Restore alternate screen, bracketed paste and raw mode on every exit.
struct PanelScreen {
    was_raw: bool,
}

impl PanelScreen {
    fn enter() -> io::Result<Self> {
        crate::terminal::release_handoff();
        let was_raw = terminal::is_raw_mode_enabled()?;
        if !was_raw {
            terminal::enable_raw_mode()?;
        }
        crossterm::execute!(
            crate::terminal_output::stderr(),
            terminal::EnterAlternateScreen,
            terminal::Clear(terminal::ClearType::All),
            crossterm::cursor::MoveTo(0, 0),
            EnableBracketedPaste
        )?;
        Ok(Self { was_raw })
    }
}

impl Drop for PanelScreen {
    fn drop(&mut self) {
        let _ = crossterm::execute!(
            crate::terminal_output::stderr(),
            DisableBracketedPaste,
            terminal::LeaveAlternateScreen
        );
        if !self.was_raw {
            let _ = terminal::disable_raw_mode();
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct McpOption {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub running: bool,
    pub state: McpState,
}

#[derive(Clone, Debug)]
pub(crate) struct SkillOption {
    pub name: String,
    pub source: String,
    pub state: SkillState,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ResourceCatalog {
    pub mcp_servers: Vec<McpOption>,
    pub skills: Vec<SkillOption>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorTab {
    Details,
    Mcp,
    Skills,
}

impl EditorTab {
    fn next(self) -> Self {
        match self {
            EditorTab::Details => EditorTab::Mcp,
            EditorTab::Mcp => EditorTab::Skills,
            EditorTab::Skills => EditorTab::Details,
        }
    }

    fn prev(self) -> Self {
        match self {
            EditorTab::Details => EditorTab::Skills,
            EditorTab::Mcp => EditorTab::Details,
            EditorTab::Skills => EditorTab::Mcp,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailField {
    Name,
    Id,
    Description,
}

impl DetailField {
    fn next(self, id_editable: bool) -> Self {
        match self {
            DetailField::Name => {
                if id_editable {
                    DetailField::Id
                } else {
                    DetailField::Description
                }
            }
            DetailField::Id => DetailField::Description,
            DetailField::Description => DetailField::Name,
        }
    }

    fn prev(self, id_editable: bool) -> Self {
        match self {
            DetailField::Name => DetailField::Description,
            DetailField::Id => DetailField::Name,
            DetailField::Description => {
                if id_editable {
                    DetailField::Id
                } else {
                    DetailField::Name
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct EditorState {
    is_new: bool,
    original_id: Option<String>,
    id_touched: bool,
    tab: EditorTab,
    field: DetailField,
    name: String,
    id: String,
    description: String,
    mcp_all: bool,
    selected_mcps: BTreeSet<String>,
    mcp_filter: String,
    mcp_cursor: usize,
    skills_all: bool,
    selected_skills: BTreeSet<String>,
    skills_filter: String,
    skills_cursor: usize,
    notice: Option<String>,
}

impl EditorState {
    fn for_new() -> Self {
        Self {
            is_new: true,
            original_id: None,
            id_touched: false,
            tab: EditorTab::Details,
            field: DetailField::Name,
            name: String::new(),
            id: String::new(),
            description: String::new(),
            mcp_all: false,
            selected_mcps: BTreeSet::new(),
            mcp_filter: String::new(),
            mcp_cursor: 0,
            skills_all: false,
            selected_skills: BTreeSet::new(),
            skills_filter: String::new(),
            skills_cursor: 0,
            notice: None,
        }
    }

    fn for_edit(mode: &ModeConfig, catalog: &ResourceCatalog) -> Self {
        let (mcp_all, selected_mcps) = match &mode.mcp_servers {
            ResourceFilter::All => {
                let enabled: BTreeSet<String> = catalog
                    .mcp_servers
                    .iter()
                    .filter(|s| s.enabled && s.state != McpState::Off)
                    .map(|s| s.id.clone())
                    .collect();
                (true, enabled)
            }
            ResourceFilter::Selected { items } => (false, items.iter().cloned().collect()),
        };
        let (skills_all, selected_skills) = match &mode.skills {
            ResourceFilter::All => {
                let enabled: BTreeSet<String> = catalog
                    .skills
                    .iter()
                    .filter(|s| s.state != SkillState::Off)
                    .map(|s| s.name.clone())
                    .collect();
                (true, enabled)
            }
            ResourceFilter::Selected { items } => (false, items.iter().cloned().collect()),
        };
        Self {
            is_new: false,
            original_id: Some(mode.id.clone()),
            id_touched: true,
            tab: EditorTab::Details,
            field: DetailField::Name,
            name: mode.name.clone(),
            id: mode.id.clone(),
            description: mode.description.clone(),
            mcp_all,
            selected_mcps,
            mcp_filter: String::new(),
            mcp_cursor: 0,
            skills_all,
            selected_skills,
            skills_filter: String::new(),
            skills_cursor: 0,
            notice: None,
        }
    }

    fn id_editable(&self) -> bool {
        self.is_new
    }

    fn sync_auto_id(&mut self) {
        if self.is_new && !self.id_touched {
            self.id = modes::slugify_id(&self.name);
        }
    }

    fn to_mode_config(&self) -> ModeConfig {
        let id = if self.is_new {
            if self.id.trim().is_empty() {
                modes::slugify_id(&self.name)
            } else {
                modes::slugify_id(&self.id)
            }
        } else {
            self.original_id.clone().unwrap_or_else(|| self.id.clone())
        };
        let mcp_servers = if self.mcp_all {
            ResourceFilter::All
        } else {
            ResourceFilter::selected(self.selected_mcps.iter().cloned())
        };
        let skills = if self.skills_all {
            ResourceFilter::All
        } else {
            ResourceFilter::selected(self.selected_skills.iter().cloned())
        };
        ModeConfig {
            id,
            name: self.name.trim().to_owned(),
            description: self.description.trim().to_owned(),
            mcp_servers,
            skills,
        }
    }
}

#[derive(Clone, Debug)]
struct DeleteTarget {
    id: String,
    name: String,
}

#[derive(Clone, Debug)]
enum View {
    Overview,
    Editor(EditorState),
    ConfirmDelete(DeleteTarget),
}

enum OverviewItem<'a> {
    Mode(&'a ModeConfig),
    AddNew,
}

struct PanelState {
    workspace: PathBuf,
    store: ModesStore,
    catalog: ResourceCatalog,
    filter: String,
    selected: usize,
    notice: Option<String>,
    view: View,
    changed: bool,
}

impl PanelState {
    fn new(workspace: PathBuf, store: ModesStore, catalog: ResourceCatalog) -> Self {
        let active_id = store.active_id_for_workspace(Some(&workspace)).to_owned();
        let selected = store
            .modes
            .iter()
            .position(|m| m.id == active_id)
            .unwrap_or(0);
        Self {
            workspace,
            store,
            catalog,
            filter: String::new(),
            selected,
            notice: None,
            view: View::Overview,
            changed: false,
        }
    }

    fn active_mode_id(&self) -> &str {
        self.store.active_id_for_workspace(Some(&self.workspace))
    }

    fn reload(&mut self, paths: &RuntimePaths) {
        self.store = modes::load(&paths.data_dir);
    }

    fn filtered_modes(&self) -> Vec<&ModeConfig> {
        let q = self.filter.trim().to_lowercase();
        self.store
            .modes
            .iter()
            .filter(|m| {
                q.is_empty()
                    || m.id.to_lowercase().contains(&q)
                    || m.name.to_lowercase().contains(&q)
                    || m.description.to_lowercase().contains(&q)
            })
            .collect()
    }

    fn overview_items(&self) -> Vec<OverviewItem<'_>> {
        let mut items: Vec<OverviewItem<'_>> = self
            .filtered_modes()
            .into_iter()
            .map(OverviewItem::Mode)
            .collect();
        items.push(OverviewItem::AddNew);
        items
    }
}

fn pad_display(text: &str, width: usize) -> String {
    let pad = width.saturating_sub(UnicodeWidthStr::width(text));
    if pad == 0 {
        text.to_owned()
    } else {
        format!("{text}{}", " ".repeat(pad))
    }
}

fn overview_header_lines(active_mode: &str, width: usize) -> Vec<DisplayLine> {
    let rule = "\u{2500}".repeat(width);
    let no_color = std::env::var_os("NO_COLOR").is_some();
    let title = if no_color {
        "[mode]".to_owned()
    } else {
        "\x1b[1;38;2;215;119;87mmode\x1b[0m".to_owned()
    };
    let active = if no_color {
        format!("active: {active_mode}")
    } else {
        format!("\x1b[38;2;153;153;153mactive: {active_mode}\x1b[0m")
    };
    let bar = format!("  {title}    {active}");
    vec![(rule, TextStyle::Border), (bar, TextStyle::Plain)]
}

fn editor_header_lines(editor: &EditorState, catalog: &ResourceCatalog, width: usize) -> Vec<DisplayLine> {
    let rule = "\u{2500}".repeat(width);
    let no_color = std::env::var_os("NO_COLOR").is_some();
    let label = |t: EditorTab, text: &str| {
        if no_color {
            if t == editor.tab {
                format!("[{text}]")
            } else {
                text.to_owned()
            }
        } else if t == editor.tab {
            format!("\x1b[1;38;2;215;119;87m{text}\x1b[0m")
        } else {
            format!("\x1b[38;2;153;153;153m{text}\x1b[0m")
        }
    };
    let mcp_label = format!(
        "MCP Servers ({}/{})",
        editor.selected_mcps.len(),
        catalog.mcp_servers.len()
    );
    let skills_label = format!(
        "Skills ({}/{})",
        editor.selected_skills.len(),
        catalog.skills.len()
    );
    let bar = format!(
        "  {}    {}    {}",
        label(EditorTab::Details, "Details"),
        label(EditorTab::Mcp, &mcp_label),
        label(EditorTab::Skills, &skills_label),
    );
    vec![(rule, TextStyle::Border), (bar, TextStyle::Plain)]
}

fn search_box_lines(query: &str, width: usize) -> (Vec<DisplayLine>, usize, usize) {
    let inner = width.saturating_sub(2).max(4);
    let top = format!("\u{250c}{}\u{2510}", "\u{2500}".repeat(inner));
    let body = clipped(&format!("\u{2502} {query}"), width);
    let bottom = format!("\u{2514}{}\u{2518}", "\u{2500}".repeat(inner));
    let cursor_col = (2 + UnicodeWidthStr::width(query)).min(width.saturating_sub(1));
    (
        vec![
            (top, TextStyle::Border),
            (body, TextStyle::Plain),
            (bottom, TextStyle::Border),
        ],
        1,
        cursor_col,
    )
}

fn mcp_summary(mode: &ModeConfig, catalog: &ResourceCatalog) -> String {
    let total = catalog.mcp_servers.len();
    let enabled = match &mode.mcp_servers {
        ResourceFilter::All => catalog
            .mcp_servers
            .iter()
            .filter(|s| s.enabled && s.state != McpState::Off)
            .count(),
        ResourceFilter::Selected { items } => items.len(),
    };
    format!("{enabled}/{total} MCPs")
}

fn skills_summary(mode: &ModeConfig, catalog: &ResourceCatalog) -> String {
    let total = catalog.skills.len();
    let enabled = match &mode.skills {
        ResourceFilter::All => catalog
            .skills
            .iter()
            .filter(|s| s.state != SkillState::Off)
            .count(),
        ResourceFilter::Selected { items } => items.len(),
    };
    format!("{enabled}/{total} skills")
}

fn render(state: &PanelState, cols: usize, rows: usize) -> (Vec<DisplayLine>, usize, usize) {
    let width = cols.saturating_sub(1).max(40);
    let height = rows.max(12);
    match &state.view {
        View::Overview => render_overview(state, width, height),
        View::Editor(editor) => render_editor(editor, &state.catalog, width, height),
        View::ConfirmDelete(target) => render_confirm_delete(state.active_mode_id(), target, width),
    }
}

fn render_overview(state: &PanelState, width: usize, height: usize) -> (Vec<DisplayLine>, usize, usize) {
    let active_mode = state.active_mode_id();
    let mut lines = overview_header_lines(active_mode, width);
    let (box_lines, box_row_offset, cursor_col) = search_box_lines(&state.filter, width);
    let cursor_row = lines.len() + box_row_offset;
    lines.extend(box_lines);

    let filtered = state.filtered_modes();
    let total_selectable = filtered.len() + 1; // + Add new mode
    let selected = state.selected.min(total_selectable.saturating_sub(1));

    enum RowKind {
        Header(String),
        Mode(usize, String, bool),
        AddNew(usize, String, bool),
    }

    let name_width = filtered
        .iter()
        .map(|m| UnicodeWidthStr::width(m.name.as_str()) + 6)
        .max()
        .unwrap_or(18)
        .clamp(16, 28);
    let id_width = filtered
        .iter()
        .map(|m| UnicodeWidthStr::width(m.id.as_str()) + 2)
        .max()
        .unwrap_or(12)
        .clamp(10, 22);

    let mut all_rows: Vec<RowKind> = Vec::new();
    all_rows.push(RowKind::Header("  modes".into()));
    for (idx, mode) in filtered.iter().enumerate() {
        let is_sel = idx == selected;
        let is_active = mode.id == active_mode;
        let prefix = match (is_sel, is_active) {
            (true, true) => "> \u{2022} ",
            (true, false) => ">   ",
            (false, true) => "  \u{2022} ",
            (false, false) => "    ",
        };
        let name_cell = pad_display(&format!("{prefix}{}", mode.name), name_width);
        let id_cell = pad_display(&mode.id, id_width);
        let mut details = format!(
            "{} \u{b7} {}",
            mcp_summary(mode, &state.catalog),
            skills_summary(mode, &state.catalog)
        );
        if mode.is_builtin() {
            details.push_str(" \u{b7} default");
        }
        if !mode.description.is_empty() {
            details.push_str(" \u{b7} ");
            details.push_str(&mode.description);
        }
        let line = clipped(&format!("{name_cell}{id_cell}{details}"), width);
        all_rows.push(RowKind::Mode(idx, line, is_sel));
    }

    let add_idx = filtered.len();
    let add_sel = selected == add_idx;
    all_rows.push(RowKind::Header("  actions".into()));
    let add_prefix = if add_sel { ">   " } else { "    " };
    all_rows.push(RowKind::AddNew(
        add_idx,
        clipped(&format!("{add_prefix}+ Add new mode"), width),
        add_sel,
    ));

    let selected_row_pos = all_rows
        .iter()
        .position(|r| match r {
            RowKind::Mode(i, _, _) | RowKind::AddNew(i, _, _) => *i == selected,
            RowKind::Header(_) => false,
        })
        .unwrap_or(0);

    let reserve = 4 + usize::from(state.notice.is_some());
    let viewport = height.saturating_sub(lines.len() + reserve).max(3);
    let scroll = if selected_row_pos >= viewport {
        selected_row_pos + 1 - viewport
    } else {
        0
    };
    for row in all_rows.iter().skip(scroll).take(viewport) {
        match row {
            RowKind::Header(text) => lines.push((clipped(text, width), TextStyle::Muted)),
            RowKind::Mode(_, text, is_sel) | RowKind::AddNew(_, text, is_sel) => {
                let style = if *is_sel {
                    TextStyle::Selected
                } else {
                    TextStyle::Plain
                };
                lines.push((text.clone(), style));
            }
        }
    }

    lines.push((String::new(), TextStyle::Plain));
    if let Some(notice) = &state.notice {
        lines.push((clipped(&format!("  {notice}"), width), TextStyle::Selected));
    }
    let footer = if selected < filtered.len() {
        "  \u{2191}\u{2193} select \u{b7} Enter use \u{b7} Tab/\u{2192} edit \u{b7} Ctrl+N new \u{b7} Del delete \u{b7} Esc close"
    } else {
        "  \u{2191}\u{2193} select \u{b7} Enter create new mode \u{b7} Esc close"
    };
    lines.push((clipped(footer, width), TextStyle::Muted));

    (lines, cursor_row, cursor_col)
}

fn render_editor(
    editor: &EditorState,
    catalog: &ResourceCatalog,
    width: usize,
    height: usize,
) -> (Vec<DisplayLine>, usize, usize) {
    match editor.tab {
        EditorTab::Details => render_editor_details(editor, catalog, width),
        EditorTab::Mcp => render_editor_mcp(editor, catalog, width, height),
        EditorTab::Skills => render_editor_skills(editor, catalog, width, height),
    }
}

fn render_editor_details(
    editor: &EditorState,
    catalog: &ResourceCatalog,
    width: usize,
) -> (Vec<DisplayLine>, usize, usize) {
    let mut lines = editor_header_lines(editor, catalog, width);
    let subtitle = if editor.is_new {
        "  new mode".to_owned()
    } else if editor.id == DEFAULT_MODE_ID {
        format!("  edit mode {} (built-in default)", editor.id)
    } else {
        format!("  edit mode {}", editor.id)
    };
    lines.push((clipped(&subtitle, width), TextStyle::Muted));
    lines.push((String::new(), TextStyle::Plain));

    let label_col = 12;
    let mut cursor_row = lines.len();
    let mut cursor_col = 2 + label_col;

    let id_display = if editor.is_new && editor.id.is_empty() && !editor.name.trim().is_empty() {
        modes::slugify_id(&editor.name)
    } else {
        editor.id.clone()
    };

    let fields = [
        (DetailField::Name, "Name", editor.name.as_str(), true),
        (
            DetailField::Id,
            "ID",
            id_display.as_str(),
            editor.id_editable(),
        ),
        (
            DetailField::Description,
            "Description",
            editor.description.as_str(),
            true,
        ),
    ];

    for (field, label, value, editable) in fields {
        let sel = editor.field == field;
        let row_idx = lines.len();
        let suffix = if !editable { " (fixed)" } else { "" };
        let line = format!(
            "{} {:<width$}{}{}",
            if sel { ">" } else { " " },
            label,
            value,
            suffix,
            width = label_col
        );
        lines.push((
            clipped(&line, width),
            if sel {
                TextStyle::Selected
            } else if !editable {
                TextStyle::Muted
            } else {
                TextStyle::Plain
            },
        ));
        if sel {
            cursor_row = row_idx;
            cursor_col = (2 + label_col + UnicodeWidthStr::width(value)).min(width.saturating_sub(1));
        }
    }

    lines.push((String::new(), TextStyle::Plain));
    let mcp_info = if editor.mcp_all {
        format!(
            "  MCP servers   {}/{} enabled (follows global \u{b7} Tab to customize)",
            editor.selected_mcps.len(),
            catalog.mcp_servers.len()
        )
    } else {
        format!(
            "  MCP servers   {}/{} selected \u{b7} Tab to edit",
            editor.selected_mcps.len(),
            catalog.mcp_servers.len()
        )
    };
    let skills_info = if editor.skills_all {
        format!(
            "  Skills        {}/{} enabled (follows global \u{b7} Tab to customize)",
            editor.selected_skills.len(),
            catalog.skills.len()
        )
    } else {
        format!(
            "  Skills        {}/{} selected \u{b7} Tab to edit",
            editor.selected_skills.len(),
            catalog.skills.len()
        )
    };
    lines.push((clipped(&mcp_info, width), TextStyle::Muted));
    lines.push((clipped(&skills_info, width), TextStyle::Muted));
    lines.push((String::new(), TextStyle::Plain));

    if let Some(notice) = &editor.notice {
        lines.push((clipped(&format!("  {notice}"), width), TextStyle::Selected));
    }
    lines.push((
        clipped(
            "  \u{2191}\u{2193} field \u{b7} Tab next tab (MCP/Skills) \u{b7} Ctrl+S save \u{b7} Ctrl+U save & use \u{b7} Esc back",
            width,
        ),
        TextStyle::Muted,
    ));

    (lines, cursor_row, cursor_col)
}

fn filtered_mcp_indices(editor: &EditorState, catalog: &ResourceCatalog) -> Vec<usize> {
    let q = editor.mcp_filter.trim().to_lowercase();
    catalog
        .mcp_servers
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            q.is_empty()
                || s.id.to_lowercase().contains(&q)
                || s.name.to_lowercase().contains(&q)
        })
        .map(|(i, _)| i)
        .collect()
}

fn render_editor_mcp(
    editor: &EditorState,
    catalog: &ResourceCatalog,
    width: usize,
    height: usize,
) -> (Vec<DisplayLine>, usize, usize) {
    let mut lines = editor_header_lines(editor, catalog, width);
    let (box_lines, box_row_offset, cursor_col) = search_box_lines(&editor.mcp_filter, width);
    let cursor_row = lines.len() + box_row_offset;
    lines.extend(box_lines);

    let policy = if editor.mcp_all {
        "  mode: inherit all globally enabled MCP servers (Space toggles into custom list)"
    } else {
        "  mode: custom MCP allowlist (Ctrl+R inherit all)"
    };
    lines.push((clipped(policy, width), TextStyle::Muted));

    let indices = filtered_mcp_indices(editor, catalog);
    if indices.is_empty() {
        let msg = if catalog.mcp_servers.is_empty() {
            "  No MCP servers configured. Add servers with /mcp first."
        } else {
            "  No MCP servers match the filter."
        };
        lines.push((clipped(msg, width), TextStyle::Muted));
    } else {
        let cursor = editor.mcp_cursor.min(indices.len().saturating_sub(1));
        let reserve = 4 + usize::from(editor.notice.is_some());
        let viewport = height.saturating_sub(lines.len() + reserve).max(3);
        let scroll = if cursor >= viewport {
            cursor + 1 - viewport
        } else {
            0
        };
        let name_w = indices
            .iter()
            .map(|&i| UnicodeWidthStr::width(catalog.mcp_servers[i].name.as_str()) + 2)
            .max()
            .unwrap_or(18)
            .clamp(14, 28);
        for (pos, &idx) in indices.iter().enumerate().skip(scroll).take(viewport) {
            let server = &catalog.mcp_servers[idx];
            let is_sel = pos == cursor;
            let checked = if editor.mcp_all {
                server.enabled && server.state != McpState::Off
            } else {
                editor.selected_mcps.contains(&server.id)
            };
            let prefix = if is_sel { ">" } else { " " };
            let mark = if checked { "[x]" } else { "[ ]" };
            let status = if !server.enabled {
                "disabled globally"
            } else if server.running {
                "running"
            } else {
                server.state.label()
            };
            let name_cell = pad_display(&server.name, name_w);
            let line = format!(
                "{prefix} {mark} {name_cell}{} \u{b7} {status}",
                server.id
            );
            lines.push((
                clipped(&line, width),
                if is_sel {
                    TextStyle::Selected
                } else {
                    TextStyle::Plain
                },
            ));
        }
    }

    lines.push((String::new(), TextStyle::Plain));
    if let Some(notice) = &editor.notice {
        lines.push((clipped(&format!("  {notice}"), width), TextStyle::Selected));
    }
    lines.push((
        clipped(
            "  \u{2191}\u{2193} move \u{b7} Space toggle \u{b7} Ctrl+A all/none \u{b7} Tab Skills \u{b7} Ctrl+S save \u{b7} Ctrl+U save & use \u{b7} Esc back",
            width,
        ),
        TextStyle::Muted,
    ));

    (lines, cursor_row, cursor_col)
}

fn filtered_skill_indices(editor: &EditorState, catalog: &ResourceCatalog) -> Vec<usize> {
    let q = editor.skills_filter.trim().to_lowercase();
    catalog
        .skills
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            q.is_empty()
                || s.name.to_lowercase().contains(&q)
                || s.source.to_lowercase().contains(&q)
        })
        .map(|(i, _)| i)
        .collect()
}

fn render_editor_skills(
    editor: &EditorState,
    catalog: &ResourceCatalog,
    width: usize,
    height: usize,
) -> (Vec<DisplayLine>, usize, usize) {
    let mut lines = editor_header_lines(editor, catalog, width);
    let (box_lines, box_row_offset, cursor_col) = search_box_lines(&editor.skills_filter, width);
    let cursor_row = lines.len() + box_row_offset;
    lines.extend(box_lines);

    let policy = if editor.skills_all {
        "  mode: inherit all globally enabled skills (Space toggles into custom list)"
    } else {
        "  mode: custom skill allowlist (Ctrl+R inherit all)"
    };
    lines.push((clipped(policy, width), TextStyle::Muted));

    let indices = filtered_skill_indices(editor, catalog);
    if indices.is_empty() {
        let msg = if catalog.skills.is_empty() {
            "  No skills found."
        } else {
            "  No skills match the filter."
        };
        lines.push((clipped(msg, width), TextStyle::Muted));
    } else {
        let cursor = editor.skills_cursor.min(indices.len().saturating_sub(1));
        let reserve = 4 + usize::from(editor.notice.is_some());
        let viewport = height.saturating_sub(lines.len() + reserve).max(3);
        let scroll = if cursor >= viewport {
            cursor + 1 - viewport
        } else {
            0
        };
        let name_w = indices
            .iter()
            .map(|&i| UnicodeWidthStr::width(catalog.skills[i].name.as_str()) + 2)
            .max()
            .unwrap_or(20)
            .clamp(16, 34);
        for (pos, &idx) in indices.iter().enumerate().skip(scroll).take(viewport) {
            let skill = &catalog.skills[idx];
            let is_sel = pos == cursor;
            let checked = if editor.skills_all {
                skill.state != SkillState::Off
            } else {
                editor.selected_skills.contains(&skill.name)
            };
            let prefix = if is_sel { ">" } else { " " };
            let mark = if checked { "[x]" } else { "[ ]" };
            let name_cell = pad_display(&skill.name, name_w);
            let line = format!(
                "{prefix} {mark} {name_cell}{} \u{b7} {}",
                skill.source,
                skill.state.label()
            );
            lines.push((
                clipped(&line, width),
                if is_sel {
                    TextStyle::Selected
                } else {
                    TextStyle::Plain
                },
            ));
        }
    }

    lines.push((String::new(), TextStyle::Plain));
    if let Some(notice) = &editor.notice {
        lines.push((clipped(&format!("  {notice}"), width), TextStyle::Selected));
    }
    lines.push((
        clipped(
            "  \u{2191}\u{2193} move \u{b7} Space toggle \u{b7} Ctrl+A all/none \u{b7} Tab Details \u{b7} Ctrl+S save \u{b7} Ctrl+U save & use \u{b7} Esc back",
            width,
        ),
        TextStyle::Muted,
    ));

    (lines, cursor_row, cursor_col)
}

fn render_confirm_delete(
    active_mode: &str,
    target: &DeleteTarget,
    width: usize,
) -> (Vec<DisplayLine>, usize, usize) {
    let mut lines = overview_header_lines(active_mode, width);
    lines.push((String::new(), TextStyle::Plain));
    lines.push((
        clipped(
            &format!("  Delete mode '{}' ({})?", target.name, target.id),
            width,
        ),
        TextStyle::Selected,
    ));
    lines.push((String::new(), TextStyle::Plain));
    lines.push((
        clipped("  Enter confirm \u{b7} Esc cancel", width),
        TextStyle::Muted,
    ));
    (lines, 2, 2)
}

fn sanitize_paste(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

fn handle_paste(state: &mut PanelState, text: &str) {
    if text.is_empty() {
        return;
    }
    match &mut state.view {
        View::Overview => {
            state.filter.push_str(text);
            state.selected = 0;
        }
        View::Editor(editor) => match editor.tab {
            EditorTab::Details => match editor.field {
                DetailField::Name => {
                    editor.name.push_str(text);
                    editor.sync_auto_id();
                }
                DetailField::Id if editor.id_editable() => {
                    editor.id_touched = true;
                    editor.id.push_str(text);
                }
                DetailField::Description => {
                    editor.description.push_str(text);
                }
                _ => {}
            },
            EditorTab::Mcp => {
                editor.mcp_filter.push_str(text);
                editor.mcp_cursor = 0;
            }
            EditorTab::Skills => {
                editor.skills_filter.push_str(text);
                editor.skills_cursor = 0;
            }
        },
        View::ConfirmDelete(_) => {}
    }
}

enum Action {
    Continue,
    Close,
}

fn save_editor(
    paths: &RuntimePaths,
    state: &mut PanelState,
    activate: bool,
) {
    let View::Editor(editor) = &mut state.view else {
        return;
    };
    let mode = editor.to_mode_config();
    if mode.name.trim().is_empty() {
        editor.tab = EditorTab::Details;
        editor.field = DetailField::Name;
        editor.notice = Some("Mode name cannot be empty.".into());
        return;
    }
    if mode.id.trim().is_empty() {
        editor.tab = EditorTab::Details;
        editor.field = DetailField::Id;
        editor.notice = Some("Mode ID must contain at least one letter or digit.".into());
        return;
    }
    if editor.is_new && state.store.get(&mode.id).is_some() {
        editor.tab = EditorTab::Details;
        editor.field = DetailField::Id;
        editor.notice = Some(format!("Mode '{}' already exists. Choose another ID.", mode.id));
        return;
    }
    match modes::upsert_mode(&paths.data_dir, mode) {
        Ok(saved) => {
            let notice = if activate {
                match modes::set_workspace_mode(&paths.data_dir, &state.workspace, &saved.id) {
                    Ok(active) => format!("Saved and switched to mode '{}' ({})", active.name, active.id),
                    Err(error) => format!("Saved mode '{}', failed to activate: {error:#}", saved.id),
                }
            } else {
                format!("Saved mode '{}' ({}). Press Enter to use it.", saved.name, saved.id)
            };
            state.reload(paths);
            state.changed = true;
            state.filter.clear();
            state.selected = state
                .store
                .modes
                .iter()
                .position(|m| m.id == saved.id)
                .unwrap_or(0);
            state.view = View::Overview;
            state.notice = Some(notice);
        }
        Err(error) => {
            editor.notice = Some(format!("{error:#}"));
        }
    }
}

fn handle_key(
    paths: &RuntimePaths,
    state: &mut PanelState,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> Action {
    let control = modifiers.contains(KeyModifiers::CONTROL);
    match &state.view {
        View::Overview => handle_overview_key(paths, state, code, control),
        View::Editor(_) => handle_editor_key(paths, state, code, control),
        View::ConfirmDelete(_) => handle_confirm_delete_key(paths, state, code),
    }
}

fn handle_overview_key(
    paths: &RuntimePaths,
    state: &mut PanelState,
    code: KeyCode,
    control: bool,
) -> Action {
    state.notice = None;
    let items_len = state.overview_items().len();
    let selected = state.selected.min(items_len.saturating_sub(1));

    match code {
        KeyCode::Esc => return Action::Close,
        KeyCode::Up => {
            state.selected = selected.saturating_sub(1);
        }
        KeyCode::Down => {
            state.selected = (selected + 1).min(items_len.saturating_sub(1));
        }
        KeyCode::Char('n') if control => {
            state.view = View::Editor(EditorState::for_new());
        }
        KeyCode::Enter => {
            let selected_mode = {
                let items = state.overview_items();
                match items.get(selected) {
                    Some(OverviewItem::Mode(m)) => Some((*m).clone()),
                    Some(OverviewItem::AddNew) | None => None,
                }
            };
            match selected_mode {
                Some(mode) => match modes::set_workspace_mode(&paths.data_dir, &state.workspace, &mode.id) {
                    Ok(active) => {
                        state.reload(paths);
                        state.changed = true;
                        state.notice = Some(format!(
                            "Switched to mode '{}' ({})",
                            active.name, active.id
                        ));
                    }
                    Err(error) => {
                        state.notice = Some(format!("{error:#}"));
                    }
                },
                None => {
                    state.view = View::Editor(EditorState::for_new());
                }
            }
        }
        KeyCode::Tab | KeyCode::Right => {
            let selected_mode = {
                let items = state.overview_items();
                match items.get(selected) {
                    Some(OverviewItem::Mode(m)) => Some((*m).clone()),
                    _ => None,
                }
            };
            if let Some(mode) = selected_mode {
                state.view = View::Editor(EditorState::for_edit(&mode, &state.catalog));
            }
        }
        KeyCode::Char('e') if control => {
            let selected_mode = {
                let items = state.overview_items();
                match items.get(selected) {
                    Some(OverviewItem::Mode(m)) => Some((*m).clone()),
                    _ => None,
                }
            };
            if let Some(mode) = selected_mode {
                state.view = View::Editor(EditorState::for_edit(&mode, &state.catalog));
            }
        }
        KeyCode::Delete => {
            let selected_mode = {
                let items = state.overview_items();
                match items.get(selected) {
                    Some(OverviewItem::Mode(m)) => Some((*m).clone()),
                    _ => None,
                }
            };
            if let Some(mode) = selected_mode {
                if mode.is_builtin() {
                    state.notice = Some(format!(
                        "Cannot delete built-in '{DEFAULT_MODE_ID}' mode."
                    ));
                } else {
                    state.view = View::ConfirmDelete(DeleteTarget {
                        id: mode.id,
                        name: mode.name,
                    });
                }
            }
        }
        KeyCode::Char('d') if control => {
            let selected_mode = {
                let items = state.overview_items();
                match items.get(selected) {
                    Some(OverviewItem::Mode(m)) => Some((*m).clone()),
                    _ => None,
                }
            };
            if let Some(mode) = selected_mode {
                if mode.is_builtin() {
                    state.notice = Some(format!(
                        "Cannot delete built-in '{DEFAULT_MODE_ID}' mode."
                    ));
                } else {
                    state.view = View::ConfirmDelete(DeleteTarget {
                        id: mode.id,
                        name: mode.name,
                    });
                }
            }
        }
        KeyCode::Backspace => {
            state.filter.pop();
            state.selected = 0;
        }
        KeyCode::Char(ch) if !control => {
            state.filter.push(ch);
            state.selected = 0;
        }
        _ => {}
    }
    Action::Continue
}

fn handle_editor_key(
    paths: &RuntimePaths,
    state: &mut PanelState,
    code: KeyCode,
    control: bool,
) -> Action {
    if control && matches!(code, KeyCode::Char('s')) {
        save_editor(paths, state, false);
        return Action::Continue;
    }
    if control && matches!(code, KeyCode::Char('u')) {
        save_editor(paths, state, true);
        return Action::Continue;
    }
    if code == KeyCode::Esc {
        state.view = View::Overview;
        return Action::Continue;
    }

    let catalog = &state.catalog;
    let View::Editor(editor) = &mut state.view else {
        return Action::Continue;
    };
    editor.notice = None;

    match code {
        KeyCode::Tab => {
            editor.tab = editor.tab.next();
            return Action::Continue;
        }
        KeyCode::BackTab => {
            editor.tab = editor.tab.prev();
            return Action::Continue;
        }
        _ => {}
    }

    match editor.tab {
        EditorTab::Details => match code {
            KeyCode::Up => {
                editor.field = editor.field.prev(editor.id_editable());
            }
            KeyCode::Down => {
                editor.field = editor.field.next(editor.id_editable());
            }
            KeyCode::Enter => {
                if editor.field == DetailField::Description {
                    editor.tab = EditorTab::Mcp;
                } else {
                    editor.field = editor.field.next(editor.id_editable());
                }
            }
            KeyCode::Backspace => match editor.field {
                DetailField::Name => {
                    editor.name.pop();
                    editor.sync_auto_id();
                }
                DetailField::Id if editor.id_editable() => {
                    editor.id_touched = true;
                    editor.id.pop();
                }
                DetailField::Description => {
                    editor.description.pop();
                }
                _ => {}
            },
            KeyCode::Char(ch) if !control => match editor.field {
                DetailField::Name => {
                    editor.name.push(ch);
                    editor.sync_auto_id();
                }
                DetailField::Id if editor.id_editable() => {
                    editor.id_touched = true;
                    editor.id.push(ch);
                }
                DetailField::Description => {
                    editor.description.push(ch);
                }
                _ => {}
            },
            _ => {}
        },
        EditorTab::Mcp => {
            let indices = filtered_mcp_indices(editor, catalog);
            match code {
                KeyCode::Up => {
                    editor.mcp_cursor = editor.mcp_cursor.saturating_sub(1);
                }
                KeyCode::Down => {
                    editor.mcp_cursor =
                        (editor.mcp_cursor + 1).min(indices.len().saturating_sub(1));
                }
                KeyCode::Char(' ') => {
                    if let Some(&idx) = indices.get(editor.mcp_cursor.min(indices.len().saturating_sub(1))) {
                        let id = catalog.mcp_servers[idx].id.clone();
                        editor.mcp_all = false;
                        if !editor.selected_mcps.remove(&id) {
                            editor.selected_mcps.insert(id);
                        }
                    }
                }
                KeyCode::Char('a') if control => {
                    editor.mcp_all = false;
                    let all_checked = !indices.is_empty()
                        && indices
                            .iter()
                            .all(|&i| editor.selected_mcps.contains(&catalog.mcp_servers[i].id));
                    if all_checked {
                        for &i in &indices {
                            editor.selected_mcps.remove(&catalog.mcp_servers[i].id);
                        }
                    } else {
                        for &i in &indices {
                            editor
                                .selected_mcps
                                .insert(catalog.mcp_servers[i].id.clone());
                        }
                    }
                }
                KeyCode::Char('r') if control => {
                    editor.mcp_all = true;
                    editor.selected_mcps = catalog
                        .mcp_servers
                        .iter()
                        .filter(|s| s.enabled && s.state != McpState::Off)
                        .map(|s| s.id.clone())
                        .collect();
                }
                KeyCode::Enter => {
                    editor.tab = EditorTab::Skills;
                }
                KeyCode::Backspace => {
                    editor.mcp_filter.pop();
                    editor.mcp_cursor = 0;
                }
                KeyCode::Char(ch) if !control => {
                    editor.mcp_filter.push(ch);
                    editor.mcp_cursor = 0;
                }
                _ => {}
            }
        }
        EditorTab::Skills => {
            let indices = filtered_skill_indices(editor, catalog);
            match code {
                KeyCode::Up => {
                    editor.skills_cursor = editor.skills_cursor.saturating_sub(1);
                }
                KeyCode::Down => {
                    editor.skills_cursor =
                        (editor.skills_cursor + 1).min(indices.len().saturating_sub(1));
                }
                KeyCode::Char(' ') => {
                    if let Some(&idx) =
                        indices.get(editor.skills_cursor.min(indices.len().saturating_sub(1)))
                    {
                        let name = catalog.skills[idx].name.clone();
                        editor.skills_all = false;
                        if !editor.selected_skills.remove(&name) {
                            editor.selected_skills.insert(name);
                        }
                    }
                }
                KeyCode::Char('a') if control => {
                    editor.skills_all = false;
                    let all_checked = !indices.is_empty()
                        && indices
                            .iter()
                            .all(|&i| editor.selected_skills.contains(&catalog.skills[i].name));
                    if all_checked {
                        for &i in &indices {
                            editor.selected_skills.remove(&catalog.skills[i].name);
                        }
                    } else {
                        for &i in &indices {
                            editor
                                .selected_skills
                                .insert(catalog.skills[i].name.clone());
                        }
                    }
                }
                KeyCode::Char('r') if control => {
                    editor.skills_all = true;
                    editor.selected_skills = catalog
                        .skills
                        .iter()
                        .filter(|s| s.state != SkillState::Off)
                        .map(|s| s.name.clone())
                        .collect();
                }
                KeyCode::Enter => {
                    editor.tab = EditorTab::Details;
                }
                KeyCode::Backspace => {
                    editor.skills_filter.pop();
                    editor.skills_cursor = 0;
                }
                KeyCode::Char(ch) if !control => {
                    editor.skills_filter.push(ch);
                    editor.skills_cursor = 0;
                }
                _ => {}
            }
        }
    }
    Action::Continue
}

fn handle_confirm_delete_key(
    paths: &RuntimePaths,
    state: &mut PanelState,
    code: KeyCode,
) -> Action {
    let View::ConfirmDelete(target) = state.view.clone() else {
        return Action::Continue;
    };
    match code {
        KeyCode::Esc => {
            state.view = View::Overview;
        }
        KeyCode::Enter => {
            match modes::delete_mode(&paths.data_dir, &target.id) {
                Ok(()) => {
                    state.reload(paths);
                    state.changed = true;
                    state.selected = state
                        .selected
                        .min(state.store.modes.len().saturating_sub(1));
                    state.notice = Some(format!("Deleted mode '{}' ({})", target.name, target.id));
                }
                Err(error) => {
                    state.notice = Some(format!("{error:#}"));
                }
            }
            state.view = View::Overview;
        }
        _ => {}
    }
    Action::Continue
}

fn skill_source_label(name: &str, path: &Path, workspace: &Path, data_dir: &Path) -> String {
    if name.starts_with("synced:") {
        return "synced".to_owned();
    }
    if let Some((plugin, _)) = name.split_once(':') {
        return plugin.to_owned();
    }
    if deepseek_code_core::skills::discovery::is_bundled_path(path, data_dir) {
        return "built-in".to_owned();
    }
    if path.starts_with(workspace.join(".claude")) || path.starts_with(workspace.join(".agents")) {
        return "project".to_owned();
    }
    "user".to_owned()
}

pub(crate) async fn load_catalog(
    paths: &RuntimePaths,
    workspace: &Path,
    session: Option<&Session>,
) -> Result<ResourceCatalog> {
    let context = crate::services::context(paths)?;
    let _ = deepseek_code_core::skills::SkillsManager::with_path(paths.data_dir.join("skills"))
        .ensure_installed();

    let mut commands =
        deepseek_code_core::skills::discovery::discover_unfiltered(&paths.data_dir, workspace);
    if let Ok(plugin_skills) = deepseek_code_core::services::plugins::all_skill_commands(&context) {
        commands.extend(plugin_skills);
    }
    let stored_skill_states = skill_states::load(&paths.data_dir);
    let bundled = deepseek_code_core::skills::discovery::bundled_dir(&paths.data_dir);
    let mut skills: Vec<SkillOption> = commands
        .into_iter()
        .map(|(name, cmd)| {
            let is_bundled = cmd.path.starts_with(&bundled);
            let state = skill_states::effective_in(&stored_skill_states, &name, is_bundled);
            let source = skill_source_label(&name, &cmd.path, workspace, &paths.data_dir);
            SkillOption {
                name,
                source,
                state,
            }
        })
        .collect();
    skills.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let stored_mcp_states = mcp_states::load(&paths.data_dir);
    let server_rows = if let Some(session) = session {
        use deepseek_code_core::services::session_worker::{McpOp, McpResult};
        match session.mcp_call(McpOp::ListServers).await {
            Ok(McpResult::Servers { servers, .. }) => servers,
            _ => Vec::new(),
        }
    } else {
        let manager =
            deepseek_code_core::mcp::McpServerManager::new(paths.data_dir.join("mcp-servers.json"));
        let _ = manager.initialize().await;
        manager.list_servers().await
    };
    let mut mcp_servers: Vec<McpOption> = server_rows
        .into_iter()
        .filter(|server| !crate::mcp_menu::untouched_preset(server))
        .map(|server| {
            let state = mcp_states::shown(&stored_mcp_states, &server.id, server.enabled);
            McpOption {
                id: server.id,
                name: server.name,
                enabled: server.enabled,
                running: server.running,
                state,
            }
        })
        .collect();
    mcp_servers.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    Ok(ResourceCatalog {
        mcp_servers,
        skills,
    })
}

/// Run the interactive `/mode` panel inside a REPL session.
/// Returns `Ok(true)` if modes or the active mode changed.
pub async fn run(paths: &RuntimePaths, session: &mut Session) -> Result<bool> {
    let catalog = load_catalog(paths, &session.workspace, Some(session)).await?;
    run_with_catalog(paths, session.workspace.clone(), catalog)
}

/// Run the interactive `dcl mode` panel outside an active REPL session.
pub async fn run_standalone(paths: &RuntimePaths, workspace: &Path) -> Result<bool> {
    let catalog = load_catalog(paths, workspace, None).await?;
    run_with_catalog(paths, workspace.to_path_buf(), catalog)
}

fn run_with_catalog(paths: &RuntimePaths, workspace: PathBuf, catalog: ResourceCatalog) -> Result<bool> {
    let _guard = PanelScreen::enter()?;
    let mut reader = Reader::new()?;
    let mut screen = Screen::default();
    let store = modes::load(&paths.data_dir);
    let mut state = PanelState::new(workspace, store, catalog);

    loop {
        let (cols, rows) = crate::terminal::size();
        let (lines, cursor_row, cursor_col) = render(&state, cols as usize, rows as usize);
        screen.draw(&lines, cursor_row, cursor_col)?;

        let Some(event) = reader.next(Duration::from_millis(100))? else {
            continue;
        };
        match event {
            Event::Resize(_, rows) => {
                screen.resized(rows)?;
                screen.reflow();
            }
            Event::Paste(text) => {
                let clean = sanitize_paste(&text);
                handle_paste(&mut state, &clean);
            }
            Event::Key(key) if key.kind == KeyEventKind::Release => {}
            Event::Key(key) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    return Ok(state.changed);
                }
                match handle_key(paths, &mut state, key.code, key.modifiers) {
                    Action::Continue => {}
                    Action::Close => return Ok(state.changed),
                }
            }
            _ => {}
        }
    }
}

/// Format a plain-text listing of modes for non-interactive `/mode list` or `dcl mode list`.
pub async fn format_modes_list(
    paths: &RuntimePaths,
    workspace: &Path,
    session: Option<&Session>,
) -> String {
    let store = modes::load(&paths.data_dir);
    let active_id = store.active_id_for_workspace(Some(workspace));
    let catalog = load_catalog(paths, workspace, session)
        .await
        .unwrap_or_default();
    let mut out = Vec::new();
    for mode in &store.modes {
        let active = if mode.id == active_id { "*" } else { " " };
        let mcp = mcp_summary(mode, &catalog);
        let skills = skills_summary(mode, &catalog);
        let mut line = format!("{active} {} ({})  {mcp} \u{b7} {skills}", mode.id, mode.name);
        if !mode.description.is_empty() {
            line.push_str("  — ");
            line.push_str(&mode.description);
        }
        out.push(line);
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_catalog() -> ResourceCatalog {
        ResourceCatalog {
            mcp_servers: vec![
                McpOption {
                    id: "gh".into(),
                    name: "GitHub".into(),
                    enabled: true,
                    running: true,
                    state: McpState::User,
                },
                McpOption {
                    id: "fs".into(),
                    name: "Filesystem".into(),
                    enabled: true,
                    running: false,
                    state: McpState::OnDemand,
                },
            ],
            skills: vec![
                SkillOption {
                    name: "deep-research".into(),
                    source: "built-in".into(),
                    state: SkillState::User,
                },
                SkillOption {
                    name: "docx".into(),
                    source: "built-in".into(),
                    state: SkillState::Off,
                },
            ],
        }
    }

    #[test]
    fn panel_creates_configures_and_activates_new_mode() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let ws_a = dir.path().join("proj-a");
        let ws_b = dir.path().join("proj-b");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let mut state = PanelState::new(ws_a.clone(), modes::load(&paths.data_dir), test_catalog());

        // Default active mode is code.
        assert_eq!(state.active_mode_id(), "code");

        // Ctrl+N opens new mode editor.
        handle_key(&paths, &mut state, KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert!(matches!(state.view, View::Editor(_)));

        // Type mode name "Research".
        for ch in "Research".chars() {
            handle_key(&paths, &mut state, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        // Tab to MCP Servers tab and toggle first MCP ("gh").
        handle_key(&paths, &mut state, KeyCode::Tab, KeyModifiers::NONE);
        handle_key(&paths, &mut state, KeyCode::Char(' '), KeyModifiers::NONE);

        // Tab to Skills tab, move down to "docx", and toggle it on.
        handle_key(&paths, &mut state, KeyCode::Tab, KeyModifiers::NONE);
        handle_key(&paths, &mut state, KeyCode::Down, KeyModifiers::NONE);
        handle_key(&paths, &mut state, KeyCode::Char(' '), KeyModifiers::NONE);

        // Ctrl+U saves and activates immediately for proj-a only.
        handle_key(&paths, &mut state, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert!(matches!(state.view, View::Overview));
        assert!(state.changed);

        let reloaded = modes::load(&paths.data_dir);
        assert_eq!(reloaded.active_id_for_workspace(Some(&ws_a)), "research");
        assert_eq!(reloaded.active_id_for_workspace(Some(&ws_b)), "code");
        let research = reloaded.get("research").unwrap();
        assert_eq!(research.name, "Research");
        assert_eq!(
            research.mcp_servers,
            ResourceFilter::selected(["gh".into()])
        );
        assert_eq!(research.skills, ResourceFilter::selected(["docx".into()]));
    }

    #[test]
    fn panel_prevents_deleting_builtin_code_mode() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let mut state = PanelState::new(
            dir.path().to_path_buf(),
            modes::load(&paths.data_dir),
            test_catalog(),
        );

        handle_key(&paths, &mut state, KeyCode::Delete, KeyModifiers::NONE);
        assert!(matches!(state.view, View::Overview));
        assert!(state
            .notice
            .as_deref()
            .unwrap_or_default()
            .contains("Cannot delete built-in"));
    }

    #[test]
    fn panel_renders_without_panicking_on_narrow_terminals() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let mut state = PanelState::new(
            dir.path().to_path_buf(),
            modes::load(&paths.data_dir),
            test_catalog(),
        );
        let (lines, _, _) = render(&state, 80, 20);
        assert!(lines.iter().any(|(l, _)| l.contains("Code")));
        assert!(
            lines
                .iter()
                .any(|(l, _)| l.contains("2/2 MCPs") && l.contains("1/2 skills")),
            "Code mode should show actual enabled/total counts, not all MCPs / all skills"
        );

        handle_key(&paths, &mut state, KeyCode::Char('n'), KeyModifiers::CONTROL);
        let (lines, _, _) = render(&state, 60, 20);
        assert!(lines.iter().any(|(l, _)| l.contains("Name")));
    }
}
