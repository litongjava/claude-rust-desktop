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
