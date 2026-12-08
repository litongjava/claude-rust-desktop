//! Turning the saved history into request messages for each protocol.
use super::*;

impl ToolLoopExecutor {
    pub(in crate::native_engine) fn attach_turn_entry(
        &mut self,
        blocks: Vec<String>,
        skill: Option<crate::services::turn_context::InvokedSkill>,
    ) -> Result<()> {
        let Some(entry) = crate::services::turn_context::for_last(&self.messages, blocks) else {
            return Ok(());
        };
        let entry = crate::services::turn_context::Entry { skill, ..entry };
        let saved = match (
            self.search_config_path
                .as_deref()
                .and_then(crate::data_layout::data_root_of),
            self.conv_id.as_deref(),
        ) {
            (Some(root), Some(session)) => {
                crate::services::turn_context::save(root, session, &entry)
            }
            _ => Ok(()),
        };
        self.turn_context.push(entry);
        saved
    }

    /// Text blocks to place before and after each message's own content: the
    /// context reminders open the first user message, and recorded turn
    /// context follows the message it was recorded for.
    fn context_usage_reminder(&self) -> Option<String> {
        if self.compaction_queued {
            return None;
        }
        let (used, window) = self.context_usage?;
        if window == 0 || !self.compaction_requests_available() {
            return None;
        }
        let customization = self.customization().ok()?;
        if !customization.exposes("CompactContext", &self.loaded_tools)
            || !self.tool_is_allowed("CompactContext")
        {
            return None;
        }
        let history = self.session_search_storage()?;
        let threshold = crate::db::session_store::SessionAccess::select_session(&history, history.id())
            .ok()?
            .preference(crate::db::session_store::settings::PREFERENCES)
            .ok()?
            .unwrap_or_default()
            .compact_reminder_percent(window);
        if used.saturating_mul(100) < window.saturating_mul(u64::from(threshold)) {
            return None;
        }
        let percent = used.saturating_mul(100) / window;
        Some(format!("<system-reminder>\nEstimated context-window usage is now {percent}% ({used}/{window} tokens), reaching the {threshold}% compaction threshold.\n\nCall `CompactContext` once now. Set `keep` to a concise description of what compaction must preserve: the user's current goal and constraints, completed and pending work, key decisions, relevant file paths, verification results and unresolved failures, and the next steps.\n\nThis only queues compaction before the next user message; it does not compact the conversation immediately. After the call, continue the current task normally. If compaction is already queued or the tool refuses the request, do not retry in a loop.\n</system-reminder>"))
    }

    pub(super) fn message_additions(&self, messages: &[Value]) -> Vec<MessageAdditions> {
        let usage_reminder = self.context_usage_reminder();
        let target = (!self.context_reminders.is_empty())
            .then(|| {
                messages
                    .iter()
                    .position(|msg| msg.get("role").and_then(Value::as_str) == Some("user"))
            })
            .flatten();
        let usage_target = usage_reminder
            .is_some()
            .then(|| {
                messages
                    .iter()
                    .rposition(|msg| msg.get("role").and_then(Value::as_str) == Some("user"))
            })
            .flatten();
        let mut additions: Vec<_> =
            crate::services::turn_context::resolve(&self.turn_context, messages)
                .into_iter()
                .enumerate()
                .map(|(index, mut after)| {
                    (
                        {
                            let mut before = if Some(index) == target {
                                self.context_reminders.clone()
                            } else {
                                Vec::new()
                            };
                            if let Some(id) = messages[index]["id"].as_str() {
                                let key = format!("before-message:{id}");
                                for entry in self.turn_context.iter().filter(|e| e.key == key) {
                                    before.extend(entry.blocks.iter().cloned());
                                }
                            }
                            before
                        },
                        {
                            if Some(index) == usage_target {
                                if let Some(reminder) = &usage_reminder {
                                    after.push(reminder.clone());
                                }
                            }
                            after
                        },
                    )
                })
                .collect();
        if self.mid_turn_continuation_cue {
            if let Some(first) = messages.first() {
                let is_native = first
                    .get("provider_content")
                    .is_some_and(|v| v["compaction"] == true);
                if !is_native && first.get("role").and_then(Value::as_str) == Some("user") {
                    if let Some((_, after)) = additions.first_mut() {
                        after.push("<system-reminder>\nContext was automatically compacted mid-turn. Continue executing the current task immediately from where you left off without waiting for a new user prompt.\n</system-reminder>".into());
                    }
                }
            }
        }

        additions
    }

    pub(super) fn render_canonical_history<M>(
        &self,
        canonical: &[Value],
        encode: WireRowEncoder<M>,
    ) -> Result<RenderedHistory<M>> {
        // Saved turn context is keyed by the original content and its occurrence.
        let additions = self.message_additions(canonical);
        let mut normalized = canonical.to_vec();
        self.render_history(&mut normalized)?;
        multimodal::normalize_rows(&mut normalized)?;
        let wire_rows = encode(self, &normalized, &additions)?;
        Ok(RenderedHistory {
            normalized,
            wire_rows,
        })
    }

    pub(super) fn build_anthropic_messages(&self) -> Result<Vec<AnthropicMessage>> {
        if self.in_flight_window.is_some() {
            return Ok(self
                .messages
                .iter()
                .cloned()
                .map(serde_json::from_value)
                .collect::<serde_json::Result<_>>()?);
        }
        Ok(self
            .render_canonical_history(&self.messages, Self::render_anthropic_rows)?
            .wire_rows)
    }

    pub(super) fn render_anthropic_rows(
        &self,
        messages: &[Value],
        additions: &[MessageAdditions],
    ) -> Result<Vec<AnthropicMessage>> {
        Ok(messages
            .iter()
            .enumerate()
            .filter_map(|(index, msg)| {
                let role = msg.get("role")?.as_str()?;
                let content = msg.get("content")?;

                let anthropic_content = if content.is_string() {
                    AnthropicContent::Text(content.as_str()?.to_string())
                } else if content.is_array() {
                    let blocks: Vec<ContentBlock> = content
                        .as_array()?
                        .iter()
                        .filter_map(|block| {
                            let block_type = block.get("type")?.as_str()?;
                            match block_type {
                                "text" => {
                                    let text = block.get("text")?.as_str()?.to_string();
                                    Some(ContentBlock::Text { text })
                                }
                                "image_url" => {
                                    let url = block.get("image_url")?.get("url")?.as_str()?;
                                    let (media_type, data) =
                                        url.strip_prefix("data:")?.split_once(";base64,")?;
                                    Some(ContentBlock::Image {
                                        source:
                                            crate::native_engine::anthropic_client::ImageSource {
                                                source_type: "base64".into(),
                                                media_type: media_type.into(),
                                                data: data.into(),
                                            },
                                    })
                                }
                                "image" => {
                                    let source = block.get("source")?;
                                    Some(ContentBlock::Image {
                                        source:
                                            crate::native_engine::anthropic_client::ImageSource {
                                                source_type: source
                                                    .get("type")?
                                                    .as_str()?
                                                    .to_string(),
                                                media_type: source
                                                    .get("media_type")?
                                                    .as_str()?
                                                    .to_string(),
                                                data: source.get("data")?.as_str()?.to_string(),
                                            },
                                    })
                                }
                                "tool_result" => Some(ContentBlock::ToolResult {
                                    tool_use_id: block.get("tool_use_id")?.as_str()?.to_string(),
                                    content: block.get("content")?.clone(),
                                    is_error: block.get("is_error").and_then(|v| v.as_bool()),
                                }),
                                "tool_use" => Some(ContentBlock::ToolUse {
                                    id: block.get("id")?.as_str()?.to_string(),
                                    name: block.get("name")?.as_str()?.to_string(),
                                    input: block.get("input")?.clone(),
                                }),
                                _ => None,
                            }
                        })
                        .collect();
                    AnthropicContent::Blocks(blocks)
                } else {
                    return None;
                };
                let (before, after) = &additions[index];
                let anthropic_content = if before.is_empty() && after.is_empty() {
                    anthropic_content
                } else {
                    // One text block per addition, around the message's own content.
                    let mut blocks: Vec<ContentBlock> = before
                        .iter()
                        .map(|text| ContentBlock::Text { text: text.clone() })
                        .collect();
                    match anthropic_content {
                        AnthropicContent::Text(text) => blocks.push(ContentBlock::Text { text }),
                        AnthropicContent::Blocks(rest) => blocks.extend(rest),
                    }
                    blocks.extend(
                        after
                            .iter()
                            .map(|text| ContentBlock::Text { text: text.clone() }),
                    );
                    AnthropicContent::Blocks(blocks)
                };

                Some(AnthropicMessage {
                    role: role.to_string(),
                    content: anthropic_content,
                })
            })
            .collect())
    }

    pub(super) fn build_openai_messages(&self) -> Result<Vec<OpenAIMessage>> {
        if self.in_flight_window.is_some() {
            return Ok(self
                .messages
                .iter()
                .cloned()
                .map(serde_json::from_value)
                .collect::<serde_json::Result<_>>()?);
        }
        Ok(self
            .render_canonical_history(&self.messages, Self::render_openai_rows)?
            .wire_rows)
    }

    pub(super) fn render_openai_rows(
        &self,
        messages: &[Value],
        additions: &[MessageAdditions],
    ) -> Result<Vec<OpenAIMessage>> {
        // Responses accepts content arrays for user messages, so the stable
        // instruction blocks stay separate for caching. Chat Completions keeps
        // one string because several compatible servers reject arrays there.
        let separate_parts = super::super::provider_runtime::responses_api(&self.provider);

        let mut built: Vec<_> = messages
            .iter()
            .enumerate()
            .filter_map(|(index, msg)| {
                let role = msg.get("role")?.as_str()?;
                let content = msg.get("content")?;

                let openai_content = if content.is_string() {
                    OpenAIContent::Text(content.as_str()?.to_string())
                } else if content.is_array() {
                    let parts: Vec<crate::native_engine::openai_client::OpenAIContentPart> =
                        content
                            .as_array()?
                            .iter()
                            .filter_map(|part| {
                                let part_type = part.get("type")?.as_str()?;
                                match part_type {
                        "text" => {
                            Some(crate::native_engine::openai_client::OpenAIContentPart::Text {
                                text: part.get("text")?.as_str()?.to_string(),
                            })
                        }
                        "image_url" => {
                            let url_obj = part.get("image_url")?;
                            Some(crate::native_engine::openai_client::OpenAIContentPart::Image {
                                image_url: crate::native_engine::openai_client::ImageUrl {
                                    url: url_obj.get("url")?.as_str()?.to_string(),
                                },
                            })
                        }
                        _ => None,
                    }
                            })
                            .collect();
                    OpenAIContent::Multi(parts)
                } else {
                    return None;
                };
                let (before, after) = &additions[index];
                let openai_content = if before.is_empty() && after.is_empty() {
                    openai_content
                } else {
                    match openai_content {
                        // Responses keeps each instruction block, the user's text
                        // and each turn-context block as its own part.
                        OpenAIContent::Text(text) if separate_parts => {
                            let part = |text: &String| {
                                crate::native_engine::openai_client::OpenAIContentPart::Text {
                                    text: text.clone(),
                                }
                            };
                            OpenAIContent::Multi(
                                before
                                    .iter()
                                    .map(part)
                                    .chain([part(&text)])
                                    .chain(after.iter().map(part))
                                    .collect(),
                            )
                        }
                        // Plain-string content stays a string: some compatible
                        // servers accept only strings for user messages.
                        OpenAIContent::Text(text) => OpenAIContent::Text(
                            before
                                .iter()
                                .cloned()
                                .chain([text])
                                .chain(after.iter().cloned())
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        ),
                        OpenAIContent::Multi(rest) => {
                            let part = |text: &String| {
                                crate::native_engine::openai_client::OpenAIContentPart::Text {
                                    text: text.clone(),
                                }
                            };
                            OpenAIContent::Multi(
                                before
                                    .iter()
                                    .map(part)
                                    .chain(rest)
                                    .chain(after.iter().map(part))
                                    .collect(),
                            )
                        }
                    }
                };

                let tool_calls = msg
                    .get("tool_calls")
                    .and_then(|tc| serde_json::from_value(tc.clone()).ok());

                let tool_call_id = msg
                    .get("tool_call_id")
                    .and_then(|id| id.as_str())
                    .map(String::from);

                let reasoning_content = msg
                    .get("reasoning_content")
                    .and_then(|r| r.as_str())
                    .map(String::from);

                Some(OpenAIMessage {
                    role: role.to_string(),
                    content: openai_content,
                    tool_calls,
                    tool_call_id,
                    reasoning_content,
                    provider_content: msg.get("provider_content").cloned(),
                })
            })
            .collect();
        // Responses replays the compact window verbatim and ignores the display
        // text of its boundary row. A compact-time session reminder goes before
        // the opaque window, without changing any provider-issued item.
        if let Some(native) = built
            .first()
            .and_then(|m| m.provider_content.as_ref())
            .filter(|v| v["compaction"] == true)
        {
            if let Some((at, reminders)) =
                project_memory_context::boundary_reminders(&additions[0].0, native)
            {
                // Keep the sealed Git row directly after the complete opaque window.
                let after_git = at == 1
                    && messages
                        .get(1)
                        .is_some_and(|m| m["origin"] == "compaction_git");
                built.insert(at + usize::from(after_git), reminders);
            }
        }
        Ok(built)
    }
}
