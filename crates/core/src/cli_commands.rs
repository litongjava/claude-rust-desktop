//! Discoverable commands shared by terminal hints, completion, and help.
pub const COMMANDS: &[(&str, &str)] = &[
    ("/worktree", "Inspect, retain/unbind, or explicitly clean a managed worktree: status|detach|remove"),
    ("/design", "Manage Design consent and project grants: [status|list|grants|grant ID|consent|revoke]"),
    ("/design-login", "Authorize separate Design read/write access"),
    ("/design-sync", "Plan or upload a verified prebuilt Design bundle: plan|show|upload"),
    ("/feedback", "Prepare, review and explicitly submit feedback: DESCRIPTION|show ID|send ID"),
    ("/bug", "Report an issue (alias for /feedback)"),
    ("/batch", "Plan and execute isolated worktree tasks: INSTRUCTION|status ID|run ID|cancel ID"),
    ("/powerup", "Explore feature lessons and track completion: [TOPIC|done TOPIC]"),
    ("/alias", "Manage this project's aliases; run them as /NAME or /FIRST && /SECOND"),
    ("/add-dir", "Add an additional working directory: PATH"),
    ("/list-dir", "List this session's working and added directories"),
    ("/cd", "Change this session's working directory: PATH"),
    ("/effort", "Set thinking effort for this and new sessions: default|off|low|medium|high|xhigh|max"),
    ("/role", "Show or set this session's Super Agent role: agent|router"),
    ("/recap", "Generate a one-sentence summary of this session"),
    ("/goal", "Set, inspect, or clear a goal checked after each turn"),
    ("/fork", "Copy to a background session; optionally run a prompt"),
    ("/subtask", "Run a background subtask with a copy of this context: PROMPT"),
    ("/background", "Background this session and free the terminal; optional task prompt"),
    ("/btw", "Ask a side question without adding to conversation history: QUESTION"),
    ("/workflows", "Browse running and completed workflows; list|run NAME|show NAME for saved ones"),
    ("/theme", "Choose a dark, light, accessible, or ANSI color theme"),
    ("/tui", "Switch terminal screen mode: default|fullscreen"),
    ("/color", "Set this session's prompt border color"),
    ("/focus", "Toggle progress and detail visibility: [on|off]"),
    ("/output-style", "List or select an output style"),
    ("/statusline", "Configure status line: setup [description]|command SCRIPT|off|show"),
    ("/diff", "Toggle the scrollable Git diff panel: [on|off|staged]"),
    ("/usage", "Show request tokens, configured cost estimates and Anthropic plan usage"),
    ("/cost", "Show this session's token usage and cost estimate (alias for /usage)"),
    ("/memory", "Manage instructions and long-term memories: [show|edit|local|entries]"),
    ("/plugin", "Manage installed plugins: list|install|enable|disable|remove"),
    ("/reload-plugins", "Reload the currently enabled plugin configuration"),
    ("/hooks", "Show lifecycle hooks, including auto-classifier PermissionDenied notifications"),
    ("/debug", "Write diagnostic logs to a local file: [on|off|status]"),
    ("/login", "Sign in to Anthropic for this application: [status]"),
    ("/logout", "Remove this application's Anthropic account credentials"),
    ("/fast", "Check and toggle first-party Opus fast mode: [on|off]"),
    ("/keybindings", "Edit and reload keyboard shortcuts"),
    ("/ide", "Connect an editor, inspect selection and diagnostics, or query LSP"),
    ("/init", "Initialize a new AGENTS.md file with codebase documentation"),
    ("/rewind", "List turn checkpoints or restore: preview|code|conversation|both ID"),
    (
        "/branch",
        "Branch this conversation and switch to it: [TITLE]",
    ),
    ("/config", "Show settings and commands to change them"),
    ("/search-config", "Configure web search provider, API key, base URL and model"),
    ("/copy", "Copy the latest assistant response: [N]"),
    ("/favorite", "Save the latest assistant response as Markdown with an AI-generated title"),
    ("/copy-session-id", "Copy the current session ID to the clipboard"),
    ("/export", "Export transcript: FILE or clipboard"),
    ("/agents", "Browse tasks across projects; definitions lists agent types; model shows or sets a type's default model"),
    ("/loop", "Repeat a prompt or command on an interval (e.g. /loop 5m /foo); omit the interval to let the model self-pace"),
    ("/scroll-speed", "Adjust mouse wheel scroll speed in the transcript pager: 1-10"),
    ("/subagents", "Inspect this session’s direct subagents: list|message|inbox|sent|read|definitions"),
    (
        "/tasks",
        "Manage tasks and sessions: list|show|attach|pending|answer|cancel|sessions|stop-session",
    ),
    ("/plan", "Enter planning mode (optionally with a task to plan), show the plan, or open it in an editor"),
    ("/vim", "Toggle vim-style editing of the prompt (Esc for normal mode)"),
    ("/im", "IM channels: account status, or setup steps for one: [status|wechat|feishu|lark|dingtalk|telegram|slack|qq] (/im slack manifest prints the Slack app manifest)"),
    ("/lsp", "Language server status and installs: [status] | install LANGUAGE (java, python, typescript, html, css, vue, csharp, go, rust)"),
    ("/remote-control", "Continue this session from a Remote Control client: [NAME] [--server URL [--save]]|listen [--host ADDR] [--port PORT]|status|disconnect|server (alias /rc)"),
    ("/rc", "Alias for /remote-control"),
    ("/reload-skills", "Reload installed skills from disk"),
    ("/resume", "Restore a saved conversation and wait for input: [ID]"),
    ("/continue", "Continue this conversation and enable automatic task notifications"),
    (
        "/terminal-setup",
        "Show terminal capabilities and keyboard shortcuts",
    ),
    ("/help", "Show commands"),
    ("/restart", "Restart dcl on this conversation; add --continue to continue unfinished work automatically"),
    ("/exit", "Exit (also /quit)"),
    ("/quit", "Exit"),
    ("/status", "Version, account, API and tool status; --check probes HTTP reachability"),
    ("/history", "Persisted conversation messages"),
    ("/rename", "Rename this session: /rename TITLE"),
    ("/sessions", "List saved sessions; resume with --resume ID"),
    ("/tools", "Built-in tools, skills, MCP servers and plugins: opens the Tools panel in a terminal"),
    ("/skills", "Installed skills: Installed, Errors and Stats; state NAME [off|user|name-only|user-only]"),
    ("/plugins", "Installed plugins: Installed, Errors and Stats"),
    ("/skill-doctor", "Skill usage and context costs (Stats tab of /skills; alias: /doctor skill)"),
    ("/experience-doctor", "Project experience index costs, reads and skipped files (alias: /doctor experience)"),
    ("/mcp", "Configured MCP servers"),
    ("/mode", "Inspect, create, configure, or switch modes (MCP & skill profiles): [ID|list|use ID|delete ID]"),
    ("/provider", "Inspect/configure providers: [ID|list|refresh [ID]|add|edit ID]"),
    ("/model", "Inspect/switch models: [ID|list|refresh]"),
    ("/test", "Test provider with an isolated request"),
    (
        "/compact",
        "Compress context into a summary: [instructions]",
    ),
    ("/clear", "Start a new session; keep previous history"),
    (
        "/context",
        "Inspect active history size and compaction boundary",
    ),
    (
        "/permissions",
        "Inspect/change mode: ask|accept-edits|plan|dont-ask|bypass|auto; auto-config show|set JSON|off",
    ),
    ("/new", "Alias for /clear"),
    ("/reset", "Alias for /clear"),
    ("/settings", "Alias for /config"),
    ("/checkpoint", "Alias for /rewind"),
    ("/multiline", "Compose multiple lines; /end sends"),
    ("/end", "Send a multiline prompt"),
    ("/cancel", "Discard an unfinished prompt"),
];

/// The command an alias stands for, as in the reference CLI.
pub fn canonical(command: &str) -> &str {
    match command {
        "/new" | "/reset" => "/clear",
        "/settings" => "/config",
        "/checkpoint" => "/rewind",
        other => other,
    }
}

/// Native dispatch roots that are not standalone entries in the help catalog.
pub const DOCTOR_COMMAND: &str = "/doctor";
pub const MCP_PROMPT_PREFIX: &str = "/mcp__";
/// Settings commands that `/config` dispatches by name. They are no longer
/// listed for discovery, but a project alias must not take their spelling.
pub const CONFIG_COMMANDS: &[&str] = &["/autocompact", "/compact-reminder", "/compact-min"];

/// A project alias must leave all built-in command spellings available.
pub fn is_reserved(name: &str) -> bool {
    let command = format!("/{name}");
    command == DOCTOR_COMMAND
        || command.starts_with(MCP_PROMPT_PREFIX)
        || CONFIG_COMMANDS.contains(&command.as_str())
        || canonical(&command) != command
        || COMMANDS
            .iter()
            .any(|(builtin, _)| builtin.split_whitespace().next() == Some(command.as_str()))
}
