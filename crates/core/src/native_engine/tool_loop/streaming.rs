//! Tool calls assembled from streamed fragments.
use super::*;

/// Give every call in one response a distinct provider id, even when a
/// provider repeats or omits the raw id. Both sides of the outgoing
/// call/result pair use this canonical id.
pub(super) fn canonical_provider_id(
    raw: &str,
    used: &mut std::collections::HashSet<String>,
    ordinal: usize,
) -> String {
    let base = if raw.trim().is_empty() {
        format!("call_{ordinal}")
    } else {
        raw.to_owned()
    };
    if used.insert(base.clone()) {
        return base;
    }
    let mut duplicate = 1;
    loop {
        let candidate = format!("{base}__dup{duplicate}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        duplicate += 1;
    }
}

/// The Responses protocol replays the provider's native assistant items rather
/// than the `tool_calls` list, so a canonicalized id must be applied there too.
/// Otherwise two calls that repeated one raw id would be sent with one id but
/// two differently identified results.
pub(super) fn canonicalize_native_call_ids(native: &mut Value, pairs: &[(String, String)]) {
    if native["api"] != "openai-responses" {
        return;
    }
    let Some(items) = native["items"].as_array_mut() else {
        return;
    };
    let mut used = vec![false; pairs.len()];
    for item in items.iter_mut() {
        if item["type"] != "function_call" {
            continue;
        }
        let raw = item["call_id"].as_str().unwrap_or_default().to_owned();
        let Some(index) = pairs
            .iter()
            .enumerate()
            .position(|(position, (candidate, _))| !used[position] && candidate == &raw)
        else {
            continue;
        };
        used[index] = true;
        item["call_id"] = json!(pairs[index].1);
    }
}

/// OpenAI-compatible gateways can repeat `function.name` in every argument
/// delta, sending an empty string after the first chunk. Keep the accumulated
/// name instead of letting a later empty delta erase it; real fragments still
/// append.
pub(super) fn merge_tool_call_name(name: &mut String, delta: &str) {
    if delta.is_empty() || name.ends_with(delta) {
        return;
    }
    name.push_str(delta);
}

/// Record one visible fragment of the current attempt.
///
/// With staging on, an attempt's text and thinking are held in order — adjacent
/// fragments of the same kind coalesce — until the step is committed. With it
/// off, the fragment reaches the host immediately, as it always has.
pub(super) async fn emit_or_stage(
    sender: &tokio::sync::mpsc::Sender<EngineEvent>,
    staged: &mut Vec<(bool, String)>,
    thinking: bool,
    text: &str,
    staging: bool,
) {
    if !staging {
        let event = if thinking {
            EngineEvent::Thinking(text.to_owned())
        } else {
            EngineEvent::Text(text.to_owned())
        };
        let _ = sender.send(event).await;
        return;
    }
    match staged.last_mut() {
        Some((kind, held)) if *kind == thinking => held.push_str(text),
        _ => staged.push((thinking, text.to_owned())),
    }
}

/// Emit an attempt's staged fragments in order, exactly once, and return the
/// committed assistant text so the caller can append it to the turn's output.
pub(super) async fn flush_staged(
    sender: &tokio::sync::mpsc::Sender<EngineEvent>,
    staged: &mut Vec<(bool, String)>,
) -> String {
    let mut committed = String::new();
    for (thinking, text) in std::mem::take(staged) {
        if thinking {
            let _ = sender.send(EngineEvent::Thinking(text)).await;
        } else {
            committed.push_str(&text);
            let _ = sender.send(EngineEvent::Text(text)).await;
        }
    }
    committed
}

impl ToolLoopExecutor {
    pub(super) fn handle_streaming_tool_arg_delta(
        &mut self,
        invocation_id: &str,
        tool_name: &str,
        delta: &str,
    ) {
        let prev_args = self
            .streaming_tool_args
            .get(invocation_id)
            .map(|s| s.accumulated_args.clone())
            .unwrap_or_default();

        let merged = if prev_args == "{}" && delta != "{}" {
            delta.to_owned()
        } else {
            merge_tool_args(&prev_args, delta)
        };

        let delta_to_emit = if merged.starts_with(&prev_args) && !prev_args.is_empty() {
            merged[prev_args.len()..].to_string()
        } else {
            delta.to_string()
        };

        self.streaming_tool_args.insert(
            invocation_id.to_string(),
            StreamingToolCall {
                name: tool_name.to_string(),
                accumulated_args: merged,
            },
        );

        if !delta_to_emit.is_empty() {
            let _ = self.event_tx.try_send(EngineEvent::ToolArgDelta {
                tool_use_id: invocation_id.to_string(),
                delta: delta_to_emit,
            });
        }
    }

    pub(super) fn finalize_streaming_tool_args(&mut self, invocation_id: &str) -> Value {
        if let Some(stc) = self.streaming_tool_args.remove(invocation_id) {
            let parsed: Option<Value> = serde_json::from_str(&stc.accumulated_args).ok();
            parsed
                .or_else(|| recover_malformed_tool_input(&stc.name, &stc.accumulated_args))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        }
    }
}

#[cfg(test)]
#[test]
fn tool_name_fragments_append_and_empty_chunks_are_ignored() {
    let mut name = String::new();
    merge_tool_call_name(&mut name, "Re");
    merge_tool_call_name(&mut name, "");
    merge_tool_call_name(&mut name, "ad");
    assert_eq!(name, "Read");
    merge_tool_call_name(&mut name, "Read");
    assert_eq!(name, "Read");
}
