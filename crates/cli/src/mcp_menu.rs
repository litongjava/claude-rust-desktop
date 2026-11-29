//! `/mcp` as in the reference CLI: the session's servers with their state,
//! and per server its tools, Reconnect, and Enable/Disable.
use crate::session::Session;
use crate::terminal::input::editor::DisplayLine;
use crate::terminal::picker::{Entry, Picker, PickerState, PickerStep};
use anyhow::{bail, ensure, Result};
use crossterm::event::KeyEvent;
use deepseek_code_core::mcp::states::{self, McpState};
use deepseek_code_core::mcp::{McpServerStatus, McpTool};
use deepseek_code_core::services::session_worker::{McpOp, McpResult};
use std::collections::BTreeMap;

/// The error the `/mcp` menu shows for a failed server, if any.
pub(crate) fn failure(server: &McpServerStatus) -> Option<&str> {
    match (server.enabled, server.error.as_deref()) {
        (true, Some(error)) => Some(error),
        _ => None,
    }
}

fn state(server: &McpServerStatus) -> String {
    match (server.enabled, server.running, failure(server)) {
        (false, _, _) => "\u{25cb} disabled".into(),
        (true, _, Some(error)) => format!("\u{2718} failed \u{b7} {}", error.lines().next().unwrap_or_default()),
        (true, true, None) => format!(
            "\u{2714} connected \u{b7} {} tool{}",
            server.tools_count,
            if server.tools_count == 1 { "" } else { "s" }
        ),
        (true, false, None) => "\u{25cb} not running".into(),
    }
}

/// A bundled preset nobody has turned on or changed; the reference CLI has
/// no presets, so these stay out of the list.
pub(crate) fn untouched_preset(server: &McpServerStatus) -> bool {
    !server.enabled
        && deepseek_code_core::mcp::default_servers()
            .iter()
            .any(|preset| preset.id == server.id && preset.command == server.command && preset.args == server.args)
}

/// Enabling restores the state the user stored before turning the server off;
/// a stored `off` still means `user` once enabled.
pub(crate) fn enable_target_state(stored: &BTreeMap<String, McpState>, server_id: &str) -> McpState {
    let current = states::shown(stored, server_id, true);
    if current == McpState::Off {
        McpState::User
    } else {
        current
    }
}

fn visible_servers(all: Vec<McpServerStatus>) -> (Vec<McpServerStatus>, usize) {
    let hidden = all.iter().filter(|server| untouched_preset(server)).count();
    let mut servers: Vec<McpServerStatus> = all
        .into_iter()
        .filter(|server| !untouched_preset(server))
        .collect();
    servers.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    (servers, hidden)
}

fn server_entries(servers: &[McpServerStatus], stored: &BTreeMap<String, McpState>) -> Vec<Entry> {
    servers
        .iter()
        .map(|server| Entry {
            title: server.name.clone(),
            detail: format!(
                "{} \u{b7} {}",
                state(server),
                states::shown(stored, &server.id, server.enabled).label()
            ),
        })
        .collect()
}

fn server_subtitle(servers: &[McpServerStatus], hidden: usize) -> String {
    let mut count = format!(
        "{} server{}",
        servers.len(),
        if servers.len() == 1 { "" } else { "s" }
    );
    if hidden > 0 {
        count.push_str(&format!(" \u{b7} {hidden} disabled presets hidden (/mcp list)"));
    }
    count
}

fn action_names(server: &McpServerStatus) -> Vec<&'static str> {
    let mut actions = Vec::new();
    if server.enabled {
        if server.running {
            actions.push("View tools");
        }
        actions.push("Set state");
        actions.push("Reconnect");
        actions.push("Disable");
    } else {
        actions.push("Enable");
    }
    actions
}

fn action_entries(actions: &[&str]) -> Vec<Entry> {
    actions
        .iter()
        .map(|action| Entry {
            title: (*action).to_string(),
            detail: String::new(),
        })
        .collect()
}

fn tool_entries(server: &McpServerStatus, tools: &[McpTool]) -> Vec<Entry> {
    tools
        .iter()
        .filter(|tool| tool.server_name == server.name || tool.server_name == server.id)
        .map(|tool| Entry {
            title: tool.name.clone(),
            detail: tool.description.lines().next().unwrap_or_default().to_owned(),
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum McpMenuRequest {
    Refresh,
    SetState {
        server_id: String,
        server_name: String,
        label: String,
        enabling: bool,
    },
    Reconnect {
        server_id: String,
        server_name: String,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct McpMenuUpdate {
    pub servers: Option<Vec<McpServerStatus>>,
    pub tools: Option<Vec<McpTool>>,
    pub stored: Option<BTreeMap<String, McpState>>,
    pub notice: Option<String>,
    pub error: Option<String>,
    pub return_to_servers: bool,
}

pub(crate) enum LiveMcpAction {
    Menu(McpMenuRequest),
    Command(String),
}

pub(crate) enum LiveMcpOutcome {
    Menu(McpMenuUpdate),
    Command { prompt: String, result: Result<String> },
}

pub(crate) async fn run_live_mcp(session: &Session, action: LiveMcpAction) -> LiveMcpOutcome {
    match action {
        LiveMcpAction::Menu(req) => LiveMcpOutcome::Menu(execute_live_request(session, req).await),
        LiveMcpAction::Command(prompt) => {
            let result = execute_live_command(session, &prompt).await;
            LiveMcpOutcome::Command { prompt, result }
        }
    }
}

pub(crate) fn apply_live_outcome(
    display: &mut crate::terminal::live::TurnDisplay,
    outcome: LiveMcpOutcome,
) {
    match outcome {
        LiveMcpOutcome::Menu(update) => display.mcp_menu_update(update),
        LiveMcpOutcome::Command { prompt, result } => match result {
            Ok(text) => display.inspection(&prompt, &text),
            Err(error) => display.notice(&format!("MCP: {error:#}")),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuEffect {
    None,
    Close,
    Request(McpMenuRequest),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MenuLevel {
    Servers,
    Actions { server_id: String },
    Tools { server_id: String },
    SetState { server_id: String },
}

pub(crate) struct MenuState {
    level: MenuLevel,
    picker: PickerState,
    server_selected: usize,
    servers: Vec<McpServerStatus>,
    tools: Vec<McpTool>,
    stored: BTreeMap<String, McpState>,
    hidden: usize,
    loading: Option<String>,
    status_notice: Option<String>,
}

impl MenuState {
    pub(crate) fn new_loading() -> Self {
        Self {
            level: MenuLevel::Servers,
            picker: PickerState::default(),
            server_selected: 0,
            servers: Vec::new(),
            tools: Vec::new(),
            stored: BTreeMap::new(),
            hidden: 0,
            loading: Some("Loading MCP servers\u{2026}".into()),
            status_notice: None,
        }
    }

    pub(crate) fn apply_update(&mut self, update: McpMenuUpdate) {
        self.loading = None;
        if let Some(servers) = update.servers {
            let (visible, hidden) = visible_servers(servers);
            self.servers = visible;
            self.hidden = hidden;
        }
        if let Some(tools) = update.tools {
            self.tools = tools;
        }
        if let Some(stored) = update.stored {
            self.stored = stored;
        }
        self.status_notice = update.error.or(update.notice);
        if update.return_to_servers {
            self.level = MenuLevel::Servers;
            self.picker.reset(self.server_selected.min(self.servers.len().saturating_sub(1)));
            return;
        }
        let missing_current = match &self.level {
            MenuLevel::Servers => false,
            MenuLevel::Actions { server_id }
            | MenuLevel::Tools { server_id }
            | MenuLevel::SetState { server_id } => !self.servers.iter().any(|s| s.id == *server_id),
        };
        if missing_current {
            self.level = MenuLevel::Servers;
            self.picker.reset(self.server_selected.min(self.servers.len().saturating_sub(1)));
        }
    }

    fn current_server(&self, server_id: &str) -> Option<&McpServerStatus> {
        self.servers.iter().find(|server| server.id == server_id)
    }

    pub(crate) fn render(&self, width: usize, height: usize) -> (Vec<DisplayLine>, usize) {
        if self.servers.is_empty() {
            let subtitle = if let Some(loading) = &self.loading {
                loading.clone()
            } else if let Some(notice) = &self.status_notice {
                notice.clone()
            } else if self.hidden > 0 {
                format!(
                    "No MCP servers configured ({} disabled presets hidden; use /mcp list).",
                    self.hidden
                )
            } else {
                "No MCP servers configured.".to_owned()
            };
            let picker = Picker {
                heading: "Manage MCP servers",
                subtitle: Some(&subtitle),
                entries: &[],
                search: false,
                hint: "Esc to close",
                selected: 0,
            };
            return picker.render_lines(0, "", width, height, false);
        }

        match &self.level {
            MenuLevel::Servers => {
                let entries = server_entries(&self.servers, &self.stored);
                let mut subtitle = server_subtitle(&self.servers, self.hidden);
                if let Some(status) = self.loading.as_deref().or(self.status_notice.as_deref()) {
                    subtitle.push('\n');
                    subtitle.push_str(status);
                }
                let picker = Picker {
                    heading: "Manage MCP servers",
                    subtitle: Some(&subtitle),
                    entries: &entries,
                    search: false,
                    hint: if self.loading.is_some() {
                        "Working\u{2026} \u{b7} Esc to close"
                    } else {
                        "Enter to view \u{b7} Esc to close"
                    },
                    selected: self.picker.selected,
                };
                picker.render_lines(self.picker.selected, "", width, height, false)
            }
            MenuLevel::Actions { server_id } => {
                let Some(server) = self.current_server(server_id) else {
                    return Picker {
                        heading: "Manage MCP servers",
                        subtitle: None,
                        entries: &[],
                        search: false,
                        hint: "Esc to go back",
                        selected: 0,
                    }
                    .render_lines(0, "", width, height, false);
                };
                let actions = action_names(server);
                let entries = action_entries(&actions);
                let heading = format!("{} MCP Server", server.name);
                let mut subtitle = format!(
                    "{} \u{b7} {} {}",
                    state(server),
                    server.command,
                    server.args.join(" ")
                )
                .trim_end()
                .to_owned();
                if let Some(status) = self.loading.as_deref().or(self.status_notice.as_deref()) {
                    subtitle.push('\n');
                    subtitle.push_str(status);
                }
                let picker = Picker {
                    heading: &heading,
                    subtitle: Some(&subtitle),
                    entries: &entries,
                    search: false,
                    hint: if self.loading.is_some() {
                        "Applying\u{2026} \u{b7} Esc to close"
                    } else {
                        "Enter to select \u{b7} Esc to go back"
                    },
                    selected: self.picker.selected,
                };
                picker.render_lines(self.picker.selected, "", width, height, false)
            }
            MenuLevel::Tools { server_id } => {
                let Some(server) = self.current_server(server_id) else {
                    return Picker {
                        heading: "Tools",
                        subtitle: None,
                        entries: &[],
                        search: false,
                        hint: "Esc to go back",
                        selected: 0,
                    }
                    .render_lines(0, "", width, height, false);
                };
                let entries = tool_entries(server, &self.tools);
                let heading = format!("Tools for {}", server.name);
                let count = format!(
                    "{} tool{}",
                    entries.len(),
                    if entries.len() == 1 { "" } else { "s" }
                );
                let picker = Picker {
                    heading: &heading,
                    subtitle: Some(&count),
                    entries: &entries,
                    search: true,
                    hint: "Type to search \u{b7} Esc to go back",
                    selected: self.picker.selected,
                };
                picker.render_lines(self.picker.selected, &self.picker.query, width, height, false)
            }
            MenuLevel::SetState { server_id } => {
                let Some(server) = self.current_server(server_id) else {
                    return Picker {
                        heading: "MCP state",
                        subtitle: None,
                        entries: &[],
                        search: false,
                        hint: "Esc to go back",
                        selected: 0,
                    }
                    .render_lines(0, "", width, height, false);
                };
                let current = states::shown(&self.stored, &server.id, server.enabled);
                let entries = crate::plugins_panel::mcp_state_entries(current);
                let heading = format!("MCP state: {}", server.name);
                let picker = Picker {
                    heading: &heading,
                    subtitle: self.loading.as_deref(),
                    entries: &entries,
                    search: false,
                    hint: if self.loading.is_some() {
                        "Applying\u{2026} \u{b7} Esc to close"
                    } else {
                        "Enter to set \u{b7} Esc to go back"
                    },
                    selected: self.picker.selected,
                };
                picker.render_lines(self.picker.selected, "", width, height, false)
            }
        }
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> MenuEffect {
        use crossterm::event::{KeyCode, KeyModifiers};
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.loading.is_some() {
            return if key.code == KeyCode::Esc || (control && key.code == KeyCode::Char('c')) {
                MenuEffect::Close
            } else {
                MenuEffect::None
            };
        }
        if control && key.code == KeyCode::Char('c') {
            return MenuEffect::Close;
        }
        if self.servers.is_empty() {
            return if key.code == KeyCode::Esc {
                MenuEffect::Close
            } else {
                MenuEffect::None
            };
        }

        match self.level.clone() {
            MenuLevel::Servers => {
                let entries = server_entries(&self.servers, &self.stored);
                let picker = Picker {
                    heading: "Manage MCP servers",
                    subtitle: None,
                    entries: &entries,
                    search: false,
                    hint: "",
                    selected: self.picker.selected,
                };
                match self.picker.handle_key(&picker, key) {
                    PickerStep::Cancel => MenuEffect::Close,
                    PickerStep::Chosen(index) => {
                        if let Some(server) = self.servers.get(index) {
                            self.server_selected = index;
                            self.level = MenuLevel::Actions {
                                server_id: server.id.clone(),
                            };
                            self.picker.reset(0);
                            self.status_notice = None;
                        }
                        MenuEffect::None
                    }
                    PickerStep::Continue => MenuEffect::None,
                }
            }
            MenuLevel::Actions { server_id } => {
                let Some(server) = self.current_server(&server_id).cloned() else {
                    self.level = MenuLevel::Servers;
                    self.picker.reset(0);
                    return MenuEffect::None;
                };
                let actions = action_names(&server);
                let entries = action_entries(&actions);
                let picker = Picker {
                    heading: "",
                    subtitle: None,
                    entries: &entries,
                    search: false,
                    hint: "",
                    selected: self.picker.selected,
                };
                match self.picker.handle_key(&picker, key) {
                    PickerStep::Cancel => {
                        self.level = MenuLevel::Servers;
                        self.picker.reset(
                            self.server_selected
                                .min(self.servers.len().saturating_sub(1)),
                        );
                        MenuEffect::None
                    }
                    PickerStep::Chosen(index) => match actions.get(index).copied() {
                        Some("View tools") => {
                            self.level = MenuLevel::Tools {
                                server_id: server.id,
                            };
                            self.picker.reset(0);
                            MenuEffect::None
                        }
                        Some("Set state") => {
                            let current = states::shown(&self.stored, &server.id, server.enabled);
                            self.level = MenuLevel::SetState {
                                server_id: server.id,
                            };
                            self.picker
                                .reset(crate::plugins_panel::mcp_state_index(current));
                            MenuEffect::None
                        }
                        Some("Reconnect") => {
                            self.loading = Some(format!("Reconnecting to {}\u{2026}", server.name));
                            MenuEffect::Request(McpMenuRequest::Reconnect {
                                server_id: server.id,
                                server_name: server.name,
                            })
                        }
                        Some("Disable") => {
                            self.loading = Some(format!("Disabling {}\u{2026}", server.name));
                            MenuEffect::Request(McpMenuRequest::SetState {
                                server_id: server.id,
                                server_name: server.name,
                                label: "off".into(),
                                enabling: false,
                            })
                        }
                        Some("Enable") => {
                            let target = enable_target_state(&self.stored, &server.id);
                            self.loading = Some(format!("Enabling {}\u{2026}", server.name));
                            MenuEffect::Request(McpMenuRequest::SetState {
                                server_id: server.id,
                                server_name: server.name,
                                label: target.label().into(),
                                enabling: true,
                            })
                        }
                        _ => MenuEffect::None,
                    },
                    PickerStep::Continue => MenuEffect::None,
                }
            }
            MenuLevel::Tools { server_id } => {
                let Some(server) = self.current_server(&server_id) else {
                    self.level = MenuLevel::Servers;
                    self.picker.reset(0);
                    return MenuEffect::None;
                };
                let entries = tool_entries(server, &self.tools);
                let picker = Picker {
                    heading: "",
                    subtitle: None,
                    entries: &entries,
                    search: true,
                    hint: "",
                    selected: self.picker.selected,
                };
                match self.picker.handle_key(&picker, key) {
                    PickerStep::Cancel | PickerStep::Chosen(_) => {
                        self.level = MenuLevel::Actions { server_id };
                        self.picker.reset(0);
                        MenuEffect::None
                    }
                    PickerStep::Continue => MenuEffect::None,
                }
            }
            MenuLevel::SetState { server_id } => {
                let Some(server) = self.current_server(&server_id).cloned() else {
                    self.level = MenuLevel::Servers;
                    self.picker.reset(0);
                    return MenuEffect::None;
                };
                let current = states::shown(&self.stored, &server.id, server.enabled);
                let entries = crate::plugins_panel::mcp_state_entries(current);
                let picker = Picker {
                    heading: "",
                    subtitle: None,
                    entries: &entries,
                    search: false,
                    hint: "",
                    selected: self.picker.selected,
                };
                match self.picker.handle_key(&picker, key) {
                    PickerStep::Cancel => {
                        self.level = MenuLevel::Actions { server_id };
                        self.picker.reset(0);
                        MenuEffect::None
                    }
                    PickerStep::Chosen(index) => match crate::plugins_panel::mcp_state_choice(index) {
                        crate::plugins_panel::McpStateChoice::State(target) => {
                            let label = target.label().to_owned();
                            self.loading =
                                Some(format!("Setting {} to {label}\u{2026}", server.name));
                            MenuEffect::Request(McpMenuRequest::SetState {
                                server_id: server.id,
                                server_name: server.name,
                                label,
                                enabling: target != McpState::Off,
                            })
                        }
                        crate::plugins_panel::McpStateChoice::Details => {
                            self.status_notice = Some(format!(
                                "{} \u{b7} {} \u{b7} {} tool{}",
                                server.name,
                                current.label(),
                                server.tools_count,
                                if server.tools_count == 1 { "" } else { "s" }
                            ));
                            self.level = MenuLevel::Actions { server_id };
                            self.picker.reset(0);
                            MenuEffect::None
                        }
                    },
                    PickerStep::Continue => MenuEffect::None,
                }
            }
        }
    }
}

pub(crate) async fn execute_live_request(session: &Session, req: McpMenuRequest) -> McpMenuUpdate {
    let mut notice = None;
    let mut error = None;
    let mut return_to_servers = false;
    match req {
        McpMenuRequest::Refresh => {}
        McpMenuRequest::SetState {
            server_id,
            server_name,
            label,
            enabling,
        } => {
            return_to_servers = true;
            match session
                .mcp_call(McpOp::State {
                    server: Some(server_id),
                    state: Some(label.clone()),
                })
                .await
            {
                Ok(McpResult::State {
                    failure: Some(failure),
                    ..
                }) => {
                    notice = Some(format!(
                        "{server_name} is now {label}; it failed to start: {failure}"
                    ));
                }
                Ok(McpResult::State { .. }) => {
                    notice = Some(if label == "off" {
                        format!("Disabled {server_name} (takes effect on next model step).")
                    } else if enabling {
                        format!("Enabled {server_name} as {label} (takes effect on next model step).")
                    } else {
                        format!("{server_name} is now {label} (takes effect on next model step).")
                    });
                }
                Ok(_) => error = Some("Session worker returned an unexpected MCP result".into()),
                Err(err) => error = Some(format!("{err:#}")),
            }
        }
        McpMenuRequest::Reconnect {
            server_id,
            server_name,
        } => {
            return_to_servers = true;
            match session
                .mcp_call(McpOp::Reconnect {
                    server: server_id,
                    respect_turn_admission: false,
                })
                .await
            {
                Ok(McpResult::Message { .. }) => {
                    notice = Some(format!(
                        "Reconnected to {server_name} (takes effect on next model step)."
                    ));
                }
                Ok(_) => error = Some("Unexpected MCP reconnect reply".into()),
                Err(err) => error = Some(format!("Failed to reconnect to {server_name}: {err:#}")),
            }
        }
    }
    match session.mcp_call(McpOp::ListServers).await {
        Ok(McpResult::Servers { servers, tools }) => McpMenuUpdate {
            servers: Some(servers),
            tools: Some(tools),
            stored: Some(states::load(&session.paths.data_dir)),
            notice,
            error,
            return_to_servers,
        },
        Ok(_) => McpMenuUpdate {
            servers: None,
            tools: None,
            stored: None,
            notice,
            error: error.or_else(|| Some("Session worker returned an unexpected MCP result".into())),
            return_to_servers,
        },
        Err(err) => McpMenuUpdate {
            servers: None,
            tools: None,
            stored: None,
            notice,
            error: error.or_else(|| Some(format!("{err:#}"))),
            return_to_servers,
        },
    }
}

fn parse_live_mcp_op(line: &str) -> Result<Option<McpOp>> {
    use clap::Parser;
    let trimmed = line.trim();
    let Some(rest) = trimmed.strip_prefix("/mcp") else {
        return Ok(None);
    };
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return Ok(None);
    }
    let mut words = crate::display_commands::split_arguments(rest)?;
    if words.is_empty() {
        words.push("list".into());
    }
    let parsed = crate::args::Cli::try_parse_from(
        ["dcl".into(), "mcp".into()].into_iter().chain(words),
    )?;
    let Some(crate::args::Commands::Mcp { action }) = parsed.command else {
        return Ok(None);
    };
    let op = crate::mcp_commands::operation(&action)?;
    Ok(op.allows_during_turn().then_some(op))
}

pub(crate) fn is_live_mcp_command(line: &str) -> bool {
    matches!(parse_live_mcp_op(line), Ok(Some(_)))
}

pub(crate) async fn execute_live_command(session: &Session, line: &str) -> Result<String> {
    let op = parse_live_mcp_op(line)?
        .ok_or_else(|| anyhow::anyhow!("MCP command is not available while working"))?;
    ensure!(
        op.allows_during_turn(),
        "MCP command is not available while working"
    );
    match session.mcp_call(op).await? {
        McpResult::State {
            text,
            failure: Some(error),
        } => Ok(format!("{text}; it failed to start: {error}")),
        McpResult::State { text, .. } => Ok(text),
        McpResult::Json { value } => Ok(serde_json::to_string_pretty(&value)?),
        McpResult::Message { text } => Ok(text),
        _ => bail!("Unexpected MCP command reply"),
    }
}

pub async fn run(session: &Session) -> Result<()> {
    let mut selected = 0;
    loop {
        // A worker-backed session lists the servers its worker actually owns.
        let all = match session.mcp_call(McpOp::ListServers).await? {
            McpResult::Servers { servers, .. } => servers,
            _ => anyhow::bail!("Session worker returned an unexpected MCP result"),
        };
        let (servers, hidden) = visible_servers(all);
        if servers.is_empty() {
            eprintln!("No MCP servers configured. Run /doctor if this is unexpected. Otherwise, run dcl mcp --help to learn how to add one{}.", if hidden > 0 { format!(", or /mcp list to see the {hidden} bundled presets") } else { String::new() });
            return Ok(());
        }
        let stored = states::load(&session.paths.data_dir);
        let entries = server_entries(&servers, &stored);
        let count = server_subtitle(&servers, hidden);
        let picker = Picker {
            heading: "Manage MCP servers",
            subtitle: Some(&count),
            entries: &entries,
            search: false,
            hint: "Enter to view \u{b7} Esc to close",
            selected,
        };
        let Some(index) = picker.run()? else {
            return Ok(());
        };
        selected = index;
        server(session, &servers[index]).await?;
    }
}

async fn server(session: &Session, server: &McpServerStatus) -> Result<()> {
    let actions = action_names(server);
    let entries = action_entries(&actions);
    let heading = format!("{} MCP Server", server.name);
    let subtitle = format!("{} \u{b7} {} {}", state(server), server.command, server.args.join(" "));
    let picker = Picker {
        heading: &heading,
        subtitle: Some(subtitle.trim_end()),
        entries: &entries,
        search: false,
        hint: "Enter to select \u{b7} Esc to go back",
        selected: 0,
    };
    let Some(choice) = picker.run()? else {
        return Ok(());
    };
    match actions[choice] {
        "View tools" => {
            let tools = match session.mcp_call(McpOp::ListServers).await? {
                McpResult::Servers { tools, .. } => tools,
                _ => anyhow::bail!("Session worker returned an unexpected MCP result"),
            };
            let tools = tool_entries(server, &tools);
            let heading = format!("Tools for {}", server.name);
            let count = format!("{} tool{}", tools.len(), if tools.len() == 1 { "" } else { "s" });
            Picker { heading: &heading, subtitle: Some(&count), entries: &tools, search: true, hint: "Type to search \u{b7} Esc to go back", selected: 0 }.run()?;
        }
        "Set state" => {
            let stored = states::load(&session.paths.data_dir);
            let current =
                states::shown(&stored, &server.id, server.enabled);
            match crate::plugins_panel::pick_mcp_state(&server.name, current)? {
                Some(crate::plugins_panel::McpStateChoice::State(state)) => {
                    let label = state.label().to_owned();
                    let result = session
                        .mcp_call(McpOp::State {
                            server: Some(server.id.clone()),
                            state: Some(label.clone()),
                        })
                        .await?;
                    match result {
                        McpResult::State { failure: Some(failure), .. } => eprintln!(
                            "{} is now {}; it failed to start: {failure}",
                            server.name, label
                        ),
                        McpResult::State { .. } => {
                            eprintln!("{} is now {}.", server.name, label)
                        }
                        _ => anyhow::bail!("Session worker returned an unexpected MCP result"),
                    }
                }
                Some(crate::plugins_panel::McpStateChoice::Details) => eprintln!(
                    "{} \u{b7} {} \u{b7} {} tool{}",
                    server.name,
                    current.label(),
                    server.tools_count,
                    if server.tools_count == 1 { "" } else { "s" }
                ),
                None => {}
            }
        }
        "Reconnect" => {
            match session
                .mcp_call(McpOp::Reconnect {
                    server: server.id.clone(),
                    respect_turn_admission: false,
                })
                .await
            {
                Ok(McpResult::Message { .. }) => eprintln!("Reconnected to {}.", server.name),
                Ok(_) => anyhow::bail!("Unexpected MCP reconnect reply"),
                Err(error) => eprintln!("Failed to reconnect to {}: {error:#}", server.name),
            }
        }
        "Disable" => {
            let result = session
                .mcp_call(McpOp::State {
                    server: Some(server.id.clone()),
                    state: Some("off".into()),
                })
                .await?;
            match result {
                McpResult::State { .. } => eprintln!("Disabled {}.", server.name),
                _ => anyhow::bail!("Session worker returned an unexpected MCP result"),
            }
        }
        _ => {
            let stored = states::load(&session.paths.data_dir);
            let target = enable_target_state(&stored, &server.id);
            match session
                .mcp_call(McpOp::State {
                    server: Some(server.id.clone()),
                    state: Some(target.label().into()),
                })
                .await
            {
                Ok(McpResult::State { failure: Some(failure), .. }) => eprintln!(
                    "Enabled {}, but it failed to start: {failure}",
                    server.name
                ),
                Ok(McpResult::State { .. }) => eprintln!("Enabled {}.", server.name),
                Ok(_) => anyhow::bail!("Session worker returned an unexpected MCP result"),
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn status(id: &str, enabled: bool, running: bool) -> McpServerStatus {
        McpServerStatus {
            id: id.into(),
            name: id.into(),
            command: "node".into(),
            args: vec!["server.js".into()],
            env: None,
            cwd: None,
            enabled,
            running,
            pid: None,
            tools_count: if running { 2 } else { 0 },
            resources_count: 0,
            error: None,
            transport_type: "stdio".into(),
            url: None,
            headers: Default::default(),
        }
    }

    fn tool(server: &str, name: &str) -> McpTool {
        McpTool {
            name: name.into(),
            description: format!("Tool {name}"),
            input_schema: serde_json::json!({}),
            annotations: None,
            server_name: server.into(),
        }
    }

    #[test]
    fn menu_state_navigates_three_levels_and_emits_toggle_requests() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut menu = MenuState::new_loading();
        let (lines, _) = menu.render(80, 20);
        let text: Vec<String> = lines.into_iter().map(|(s, _)| s).collect();
        assert!(text.iter().any(|l| l.contains("Manage MCP servers")));
        assert!(text.iter().any(|l| l.contains("Loading MCP servers")));

        menu.apply_update(McpMenuUpdate {
            servers: Some(vec![status("alpha", true, true), status("beta", false, false)]),
            tools: Some(vec![tool("alpha", "search"), tool("alpha", "fetch")]),
            stored: Some(BTreeMap::from([("alpha".into(), McpState::OnDemand)])),
            notice: None,
            error: None,
            return_to_servers: false,
        });

        let (lines, _) = menu.render(80, 20);
        let text: Vec<String> = lines.into_iter().map(|(s, _)| s).collect();
        assert!(text.iter().any(|l| l.contains("alpha")));
        assert!(text.iter().any(|l| l.contains("connected")));

        // Enter alpha -> Actions -> View tools -> filter -> Esc back to Actions.
        assert_eq!(menu.handle_key(key(KeyCode::Enter)), MenuEffect::None);
        assert_eq!(menu.handle_key(key(KeyCode::Enter)), MenuEffect::None);
        assert_eq!(menu.handle_key(key(KeyCode::Char('f'))), MenuEffect::None);
        let (lines, _) = menu.render(80, 20);
        let text: Vec<String> = lines.into_iter().map(|(s, _)| s).collect();
        assert!(text.iter().any(|l| l.contains("fetch")));
        assert!(!text.iter().any(|l| l.contains("Tool search")));
        assert_eq!(menu.handle_key(key(KeyCode::Esc)), MenuEffect::None);

        // Actions: View tools (0), Set state (1), Reconnect (2), Disable (3).
        assert_eq!(menu.handle_key(key(KeyCode::Down)), MenuEffect::None);
        assert_eq!(menu.handle_key(key(KeyCode::Down)), MenuEffect::None);
        assert_eq!(menu.handle_key(key(KeyCode::Down)), MenuEffect::None);
        assert_eq!(
            menu.handle_key(key(KeyCode::Enter)),
            MenuEffect::Request(McpMenuRequest::SetState {
                server_id: "alpha".into(),
                server_name: "alpha".into(),
                label: "off".into(),
                enabling: false,
            })
        );
        assert!(menu.loading.is_some());

        menu.apply_update(McpMenuUpdate {
            servers: Some(vec![status("alpha", false, false), status("beta", false, false)]),
            tools: Some(vec![]),
            stored: Some(BTreeMap::from([("alpha".into(), McpState::Off)])),
            notice: Some("Disabled alpha".into()),
            error: None,
            return_to_servers: true,
        });
        assert!(menu.loading.is_none());
        assert_eq!(menu.handle_key(key(KeyCode::Esc)), MenuEffect::Close);
    }

    #[test]
    fn live_mcp_command_filter_allows_safe_ops_and_rejects_mutations() {
        assert!(is_live_mcp_command("/mcp list"));
        assert!(is_live_mcp_command("/mcp state"));
        assert!(is_live_mcp_command("/mcp state alpha off"));
        assert!(is_live_mcp_command("/mcp enable alpha"));
        assert!(is_live_mcp_command("/mcp disable alpha"));
        assert!(is_live_mcp_command("/mcp reconnect alpha"));

        assert!(!is_live_mcp_command("/mcp remove alpha"));
        assert!(!is_live_mcp_command("/mcp add alpha cmd"));
        assert!(!is_live_mcp_command("/mcp import-legacy foo.json"));
        assert!(!is_live_mcp_command("/mcp hosts"));
    }
}
