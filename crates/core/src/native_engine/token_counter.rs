use serde_json::Value;
use std::collections::HashMap;

pub struct TokenCounter;

impl TokenCounter {
    /// Shared defaults for optional model windows; configured values take priority.
    pub fn default_context_window(model_id: &str) -> Option<u32> {
        let model_id = model_id.rsplit("::").next().unwrap_or(model_id);
        let model_id = model_id.rsplit('/').next().unwrap_or(model_id);
        let model_id = model_id.strip_suffix(":batch").unwrap_or(model_id);
        if model_id.eq_ignore_ascii_case("gpt-6-astra") {
            Some(256_000)
        } else if model_id.eq_ignore_ascii_case("gpt-6.2-astra") {
            Some(258_000)
        } else {
            None
        }
    }

    /// Use transport accounting, including structured tool arguments/results.
    pub fn estimate(messages: &[Value]) -> usize {
        let opaque_tokens: u64 = messages.iter().filter_map(|message| {
            let native = message.get("provider_content")?;
            (native["compaction"] == true).then(|| native["usage"]["output_tokens"].as_u64().unwrap_or(0))
        }).sum();
        // `provider_content` is an internal replay payload: for native compaction boundaries
        // its token count is already accounted for in `opaque_tokens`, and for normal assistant
        // turns it duplicates `content`/`tool_calls`/`reasoning_content`. Strip it so
        // `openai-completions` transport accounting does not double-count assistant turns.
        let normalized: Vec<Value> = messages
            .iter()
            .map(|message| {
                let Some(obj) = message.as_object() else {
                    return message.clone();
                };
                let Some(provider_content) = obj.get("provider_content") else {
                    return message.clone();
                };
                let is_compaction = provider_content["compaction"] == true;
                let has_canonical_payload = obj.get("content").is_some_and(|v| match v {
                    Value::String(s) => !s.is_empty(),
                    Value::Array(a) => !a.is_empty(),
                    Value::Null => false,
                    _ => true,
                }) || obj
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                    || obj
                        .get("reasoning_content")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty());
                if is_compaction || has_canonical_payload {
                    let mut clone = obj.clone();
                    clone.remove("provider_content");
                    Value::Object(clone)
                } else {
                    message.clone()
                }
            })
            .collect();
        super::request_context::ContextUsage::from_body(
            "openai-completions", &serde_json::json!({"messages": normalized}), None, 0,
        ).history.estimated_tokens.saturating_add(opaque_tokens).min(usize::MAX as u64) as usize
    }

    /// Text alone, using the same UTF-8 byte ratio as request accounting.
    pub fn estimate_text(text: &str) -> u64 {
        (text.len() as u64).div_ceil(3)
    }

    /// Estimate tokens for a single message
    pub fn estimate_message(msg: &Value) -> usize {
        Self::estimate(std::slice::from_ref(msg))
    }

    /// Check if token count exceeds threshold
    pub fn exceeds_threshold(messages: &[Value], threshold: usize) -> bool {
        Self::estimate(messages) > threshold
    }

    /// Get maximum context window size for common models
    pub fn get_model_context_limit(model_id: &str) -> usize {
        if let Some(limit) = Self::default_context_window(model_id) {
            return limit as usize;
        }
        let mut limits = HashMap::new();
        
        // OpenAI models
        limits.insert("gpt-4o", 128000);
        limits.insert("gpt-4o-2024-08-06", 128000);
        limits.insert("gpt-4o-2024-11-20", 128000);
        limits.insert("gpt-4o-mini", 128000);
        limits.insert("gpt-4-turbo", 128000);
        limits.insert("gpt-4-turbo-2024-04-09", 128000);
        limits.insert("gpt-4", 8192);
        limits.insert("gpt-4-32k", 32768);
        limits.insert("gpt-3.5-turbo", 16384);
        limits.insert("gpt-3.5-turbo-16k", 16384);
        
        // Anthropic models
        limits.insert("claude-3-5-sonnet-20241022", 200000);
        limits.insert("claude-3-opus-20240229", 200000);
        limits.insert("claude-3-sonnet-20240229", 200000);
        limits.insert("claude-3-haiku-20240307", 200000);
        limits.insert("claude-2.1", 200000);
        limits.insert("claude-2", 100000);
        
        // DeepSeek models
        limits.insert("deepseek-chat", 128000);
        limits.insert("deepseek-coder", 128000);
        
        // Default fallback for unknown models - use a conservative limit
        let default_limit = 80000;
        
        // Check if model_id contains any of the known patterns
        for (pattern, &limit) in &limits {
            if model_id.contains(pattern) {
                return limit;
            }
        }

        // Stored OpenCode values cover models the transport does not know.
        if let Some(limit) = super::opencode_catalog::context_window(model_id) {
            return limit as usize;
        }
        
        default_limit
    }

    /// Check if messages exceed a model's context limit, with safety margin
    pub fn exceeds_model_limit(messages: &[Value], model_id: &str, safety_margin: f64) -> bool {
        let model_limit = Self::get_model_context_limit(model_id);
        let estimated_tokens = Self::estimate(messages);
        let safe_limit = (model_limit as f64 * safety_margin) as usize;
        
        estimated_tokens > safe_limit
    }

    /// Calculate safe token limit for a model (with safety margin)
    pub fn get_safe_limit(model_id: &str, safety_margin: f64) -> usize {
        let model_limit = Self::get_model_context_limit(model_id);
        (model_limit as f64 * safety_margin) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn astra_context_budget_uses_256k_for_standard_model_ids() {
        for id in [
            "gpt-6-astra",
            "GPT-6-Astra",
            "openai/gpt-6-astra",
            "proxy::gpt-6-astra",
            "openai/gpt-6-astra:batch",
        ] {
            assert_eq!(TokenCounter::get_model_context_limit(id), 256_000);
            assert_eq!(TokenCounter::get_safe_limit(id, 0.9), 230_400);
        }
        assert_eq!(
            TokenCounter::default_context_window("gpt-6-astra-pro"),
            None
        );
        assert_eq!(
            TokenCounter::default_context_window("gpt-6-astra-fast"),
            None
        );
        assert_eq!(
            TokenCounter::get_model_context_limit("unknown-model"),
            80_000
        );
        assert_eq!(
            TokenCounter::get_model_context_limit("kimi-k3.1-pro"),
            1_048_576
        );
    }

    #[test]
    fn gpt_6_2_astra_context_budget_uses_258k_for_standard_model_ids() {
        for id in [
            "gpt-6.2-astra",
            "GPT-6.2-Astra",
            "openai/gpt-6.2-astra",
            "proxy::gpt-6.2-astra",
            "openai/gpt-6.2-astra:batch",
        ] {
            assert_eq!(TokenCounter::default_context_window(id), Some(258_000));
            assert_eq!(TokenCounter::get_model_context_limit(id), 258_000);
        }
    }

    #[test]
    fn estimate_excludes_duplicate_provider_content_and_base64_images() {
        let base_assistant = serde_json::json!({
            "role": "assistant",
            "content": "",
            "reasoning_content": "Inspecting the workspace files before editing.",
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {
                    "name": "Read",
                    "arguments": "{\"file_path\":\"src/main.rs\"}"
                }
            }]
        });
        let mut with_provider_content = base_assistant.clone();
        with_provider_content["provider_content"] = serde_json::json!({
            "api": "openai-responses",
            "items": [
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": "Inspecting the workspace files before editing."}]},
                {"type": "function_call", "call_id": "call_1", "name": "Read", "arguments": "{\"file_path\":\"src/main.rs\"}"}
            ]
        });
        assert_eq!(
            TokenCounter::estimate(&[with_provider_content]),
            TokenCounter::estimate(&[base_assistant]),
            "provider_content duplicating canonical fields must not double-count tokens"
        );

        let image_msg = serde_json::json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "Screenshot"},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", "A".repeat(300_000))}}
            ]
        });
        assert!(
            TokenCounter::estimate(&[image_msg]) < 100,
            "base64 image payload must not be counted as text tokens"
        );
    }
}
