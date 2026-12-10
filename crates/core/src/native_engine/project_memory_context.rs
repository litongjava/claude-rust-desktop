//! A compressed window starts with the active project's index. Keep previously
//! attached indexes out of summaries and provider-preserved user items.
use super::*;
use crate::native_engine::openai_client::OpenAIContentPart;

pub(super) fn is_index(block: &str) -> bool {
    block
        .strip_prefix("<system-reminder>\n")
        .is_some_and(|body| {
            body.starts_with("MEMORY.md changed.")
                || [
                    "global", "team", "project", "subagent", "session", "profile",
                ]
                .iter()
                .any(|scope| body.starts_with(&format!("<{scope}_memory>\n")))
        })
}

/// The first message carries every memory scope in one reminder. Drops one scope
/// from it; None when nothing else was in the reminder.
fn without_section(block: &str, section: &str) -> Option<String> {
    let body = crate::prompt::unwrap_system_reminder(block)?;
    let rest: Vec<_> = match body.split_once(section) {
        Some((before, after)) => [before.trim_end(), after.trim_start()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect(),
        None => return Some(block.to_owned()),
    };
    (!rest.is_empty()).then(|| {
        format!(
            "<system-reminder>\n{}\n</system-reminder>",
            rest.join("\n\n")
        )
    })
}

/// The initial Session path is not a compact-time Session index.
fn without_session_location(block: &str) -> Option<String> {
    const END: &str = "</session_memory_location>";
    let section = (is_index(block)
        || block.starts_with("<system-reminder>\n<session_memory_location>"))
    .then(|| {
        let start = block.find("<session_memory_location>")?;
        let end = start + block[start..].find(END)? + END.len();
        Some(&block[start..end])
    })
    .flatten();
    match section {
        Some(section) => without_section(block, section),
        None => Some(block.to_owned()),
    }
}

/// Responses may preserve visible user items alongside its opaque compaction item.
/// Only omit a host block if the native window already supplies that user text.
pub(super) fn boundary_reminders(
    before: &[String],
    native: &Value,
) -> Option<(usize, OpenAIMessage)> {
    let present = |block: &str| {
        native["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["role"] == "user")
            .any(|item| {
                let content = &item["content"];
                content.as_str() == Some(block)
                    || content.as_array().into_iter().flatten().any(|part| {
                        part["type"] == "input_text" && part["text"].as_str() == Some(block)
                    })
            })
    };
    let missing: Vec<_> = before
        .iter()
        .filter(|block| !present(block))
        .filter_map(|block| without_session_location(block))
        .filter(|block| !present(block))
        .collect();
    let before_summary = missing
        .iter()
        .any(|block| block.starts_with("<system-reminder>\n<session_memory>"));
    (!missing.is_empty()).then(|| {
        (
            usize::from(!native.is_null() && !before_summary),
            OpenAIMessage {
                role: "user".into(),
                content: OpenAIContent::Multi(
                    missing
                        .into_iter()
                        .map(|text| OpenAIContentPart::Text { text })
                        .collect(),
                ),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
        )
    })
}

/// Replace the single host attachment in a rendered window, or remove it when
/// nothing is left of it, but not later user quotes or tool results. Chat joins the prefix; Anthropic and Responses use text parts.
fn detach_profile<M: serde::Serialize + serde::de::DeserializeOwned>(
    rows: &mut [M],
    block: &str,
    rest: Option<&str>,
) -> Result<()> {
    for message in rows {
        let mut row = serde_json::to_value(&*message)?;
        if row["role"] != "user" || row["provider_content"]["compaction"] == true {
            continue;
        }
        match &mut row["content"] {
            Value::String(text) => {
                let Some(at) = text.find(block) else {
                    continue;
                };
                let end = at + block.len();
                if (at == 0 || text[..at].ends_with("\n\n")) && text[end..].starts_with("\n\n") {
                    match rest {
                        Some(rest) => text.replace_range(at..end, rest),
                        None => text.replace_range(at..end + 2, ""),
                    }
                } else {
                    continue;
                }
            }
            Value::Array(parts) => {
                let Some(at) = parts.iter().position(|p| p["text"].as_str() == Some(block)) else {
                    continue;
                };
                match rest {
                    Some(rest) => parts[at]["text"] = json!(rest),
                    None => {
                        parts.remove(at);
                    }
                }
            }
            _ => continue,
        }
        *message = serde_json::from_value(row)?;
        break;
    }
    Ok(())
}

impl ToolLoopExecutor {
    pub(super) fn refresh_memory<M: serde::Serialize + serde::de::DeserializeOwned>(
        &mut self,
        rows: &mut [M],
    ) -> Result<bool> {
        let Some(ExecutorHistory::Session(shard)) = &self.executor_history else {
            return Ok(false);
        };
        let (changed, enabled, project) =
            crate::services::memory_files::prompt::Admission::refresh(shard)?;
        // A sibling request may have refreshed the durable receipt already.
        // This executor must still discard its own former host attachments.
        let binding_changed = self
            .replay_project_index
            .as_ref()
            .is_some_and(|old| old != &project);
        self.replay_project_index = Some(project);
        if !enabled {
            if let Some(block) = self.session_reminders.profile_memory.take() {
                // The profile shares one reminder with the memory indexes.
                let section = crate::prompt::unwrap_system_reminder(&block).unwrap_or(&block);
                let attached = self
                    .context_reminders
                    .iter()
                    .position(|s| s == &block || (is_index(s) && s.contains(section)));
                let (block, rest) = match attached {
                    Some(at) => {
                        let whole = self.context_reminders.remove(at);
                        let rest = without_section(&whole, section);
                        if let Some(rest) = &rest {
                            self.context_reminders.insert(at, rest.clone());
                        }
                        (whole, rest)
                    }
                    None => (block, None),
                };
                if let Some(system) = &mut self.system_prompt {
                    let section = include_str!("../prompt/profile-memory.md").trim();
                    if let Some(at) = system.find(section) {
                        system.replace_range(at..at + section.len(), "");
                    }
                }
                detach_profile(rows, &block, rest.as_deref())?;
                if self.in_flight_window.is_some() {
                    detach_profile(&mut self.messages, &block, rest.as_deref())?;
                }
            }
        }
        Ok(changed || binding_changed)
    }

    pub(super) fn remove_compaction_indexes(&self, messages: &mut Vec<Value>) {
        let indexes: Vec<_> = self
            .context_reminders
            .iter()
            .chain(self.turn_context.iter().flat_map(|entry| &entry.blocks))
            .filter(|s| is_index(s))
            // A compacted window carries the reminder without the Session path.
            .flat_map(|s| [Some(s.clone()), without_session_location(s)])
            .flatten()
            .collect();
        if indexes.is_empty() {
            return;
        }
        messages.retain_mut(|m| {
            if m["role"] != "user" || !m["provider_content"].is_null() {
                return true;
            }
            match &mut m["content"] {
                Value::Array(parts) => {
                    parts.retain(|p| {
                        !indexes
                            .iter()
                            .any(|s| p["text"].as_str() == Some(s.as_str()))
                    });
                    !parts.is_empty()
                }
                Value::String(text) => {
                    for index in &indexes {
                        if text == index {
                            return false;
                        }
                        // Chat Completions joins the prefix, user text and turn
                        // attachments with blank lines.
                        if let Some(at) = text.find(index.as_str()) {
                            let end = at + index.len();
                            if (at == 0 || text[..at].ends_with("\n\n"))
                                && (end == text.len() || text[end..].starts_with("\n\n"))
                            {
                                if end < text.len() {
                                    text.replace_range(at..end + 2, "");
                                } else {
                                    text.truncate(at.saturating_sub(2));
                                }
                            }
                        }
                    }
                    true
                }
                _ => true,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCATION: &str =
        "<session_memory_location>\nIndex: /s/MEMORY.md\n</session_memory_location>";
    const GLOBAL: &str = "<global_memory>\nIndex: /g\n</global_memory>";
    const PROFILE: &str = "<profile_memory>\nFile: /p\n</profile_memory>";

    fn reminder(sections: &[&str]) -> String {
        format!(
            "<system-reminder>\n{}\n</system-reminder>",
            sections.join("\n\n")
        )
    }

    #[test]
    fn one_scope_leaves_a_merged_reminder_and_the_others_stay() {
        let merged = reminder(&[GLOBAL, LOCATION, PROFILE]);
        assert_eq!(
            without_session_location(&merged).unwrap(),
            reminder(&[GLOBAL, PROFILE])
        );
        assert_eq!(
            without_section(&merged, PROFILE).unwrap(),
            reminder(&[GLOBAL, LOCATION])
        );
        assert_eq!(without_session_location(&reminder(&[LOCATION])), None);
        assert_eq!(without_section(&reminder(&[PROFILE]), PROFILE), None);
        // A user quotation is not a host attachment.
        let quoted = format!("Please explain {LOCATION}");
        assert_eq!(without_session_location(&quoted), Some(quoted.clone()));
    }

    #[test]
    fn detaching_the_profile_keeps_the_indexes_in_both_message_shapes() {
        let merged = reminder(&[GLOBAL, PROFILE]);
        let rest = without_section(&merged, PROFILE);
        let mut rows = vec![
            json!({"role":"user","content":format!("{merged}\n\nHello {PROFILE}")}),
        ];
        detach_profile(&mut rows, &merged, rest.as_deref()).unwrap();
        assert_eq!(
            rows[0]["content"],
            format!("{}\n\nHello {PROFILE}", reminder(&[GLOBAL]))
        );
        let mut rows = vec![
            json!({"role":"user","content":[{"type":"text","text":merged},{"type":"text","text":"Hello"}]}),
        ];
        detach_profile(&mut rows, &merged, rest.as_deref()).unwrap();
        assert_eq!(rows[0]["content"][0]["text"], reminder(&[GLOBAL]));
        assert_eq!(rows[0]["content"][1]["text"], "Hello");
    }
}
