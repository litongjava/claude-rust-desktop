//! Project aliases apply at user prompt entry points, before worker dispatch.
use crate::{
    args::Cli,
    sdk_input::{UserMessage, UserSource},
    session::{Session, TurnOrigin},
    terminal::input::TerminalInput,
};
use anyhow::Result;
use deepseek_code_core::skills::aliases;
use serde_json::Value;

pub(crate) async fn terminal(
    cli: &Cli,
    session: &mut Session,
    typed: &str,
    input: &mut Option<TerminalInput>,
    origin: TurnOrigin<'_>,
) -> Result<()> {
    if origin == TurnOrigin::User(typed)
        && std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV)
            .is_none()
    {
        if let Some(expanded) =
            aliases::resolve(&session.paths.data_dir, &session.workspace, typed)?
        {
            return crate::prompt_turn(cli, session, &expanded, input, TurnOrigin::Alias(typed))
                .await;
        }
    }
    crate::prompt_turn(cli, session, typed, input, origin).await
}

/// Only the first text block can start an alias submission. Other blocks keep their
/// original position and content, including captions following an image.
pub(crate) fn sdk(
    session: &Session,
    cli: &Cli,
    message: &mut UserMessage,
    blocks: &mut Option<Value>,
) -> Result<Option<String>> {
    if message.source == UserSource::SessionStartHook
        || (message.source == UserSource::CommandLine
            && TurnOrigin::command_line(cli, &message.text) != TurnOrigin::User(&message.text))
    {
        return Ok(None);
    }
    let block = message.content.as_array().and_then(|blocks| {
        blocks.iter().position(|b| {
            b["type"] == "text" && b["text"].as_str().is_some_and(|s| !s.trim().is_empty())
        })
    });
    let typed = block
        .and_then(|i| message.content[i]["text"].as_str())
        .unwrap_or(&message.text);
    let Some(text) = aliases::resolve(&session.paths.data_dir, &session.workspace, typed)? else {
        return Ok(None);
    };
    let display = if let Some(i) = block {
        let content = blocks.get_or_insert_with(|| std::mem::take(&mut message.content));
        content[i]["text"] = Value::String(text);
        content
            .as_array()
            .expect("SDK block array")
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text
    };
    Ok(Some(std::mem::replace(&mut message.text, display)))
}
