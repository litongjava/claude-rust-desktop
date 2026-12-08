pub use deepseek_code_core::cli_commands::{canonical, COMMANDS};

pub fn help() -> String {
    let mut text = String::from("Commands (type / to discover, Tab to complete):\n");
    for (name, description) in COMMANDS {
        text.push_str(&format!("  {name:<14} {description}\n"));
    }
    text.push_str("End a line with a single backslash to continue onto the next line.\nArrow keys edit/navigate session-only history; Ctrl+R searches history.\nCtrl+C discards unfinished composition; at the main prompt it exits.\nDuring a task, Ctrl+C cancels the task. Multiline content is sent literally.");
    text
}

#[cfg(test)]
#[test]
fn aliases_resolve_to_listed_commands() {
    for (alias, command) in [
        ("/new", "/clear"),
        ("/reset", "/clear"),
        ("/settings", "/config"),
        ("/checkpoint", "/rewind"),
        ("/help", "/help"),
    ] {
        assert_eq!(canonical(alias), command);
        assert!(COMMANDS.iter().any(|(name, _)| *name == command) || command == "/help");
    }
}

#[cfg(test)]
#[test]
fn provider_and_model_help_mention_refresh() {
    for command in ["/provider", "/model"] {
        let (_, description) = COMMANDS
            .iter()
            .find(|(name, _)| *name == command)
            .expect("the command is discoverable");
        assert!(description.contains("refresh"), "{command}: {description}");
    }
}

#[cfg(test)]
#[test]
fn search_config_is_discoverable() {
    let (_, description) = COMMANDS
        .iter()
        .find(|(name, _)| *name == "/search-config")
        .expect("the command is discoverable");
    assert!(description.contains("search"), "{description}");
}

/// Audit command literals independently of the catalog, including subcommand
/// roots and the live and headless dispatchers.
#[cfg(test)]
#[test]
fn native_dispatcher_words_are_reserved_for_project_aliases() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut dispatchers = ["main.rs", "mcp_menu.rs", "repl.rs", "terminal/live.rs"]
        .map(|file| src.join(file))
        .to_vec();
    for entry in std::fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("_commands.rs")
        {
            dispatchers.push(path);
        }
    }
    for path in dispatchers {
        let source = std::fs::read_to_string(&path).unwrap();
        for line in source.lines().take_while(|line| {
            !line.starts_with("mod tests {") && !line.starts_with("mod exit_tests {")
        }) {
            // Arguments for a child process (`tasklist /FI`, `taskkill /PID`)
            // are Windows switches, not dcl command names.
            if line.contains(".arg(") || line.contains(".args(") {
                continue;
            }
            for literal in line.split('"').skip(1).step_by(2) {
                let Some(name) = literal
                    .split_whitespace()
                    .next()
                    .and_then(|word| word.strip_prefix('/'))
                else {
                    continue;
                };
                if !name.is_empty()
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                {
                    assert!(
                        deepseek_code_core::cli_commands::is_reserved(name),
                        "native /{name} in {} is available as a project alias",
                        path.display()
                    );
                }
            }
        }
    }
    for name in ["doctor", "mcp__fixture__search"] {
        assert!(
            deepseek_code_core::cli_commands::is_reserved(name),
            "/{name}"
        );
    }
}
