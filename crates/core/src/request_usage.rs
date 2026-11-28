//! Disjoint, provider-reported token counters for one physical model request.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RequestTokens {
    pub input_uncached: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
}

impl RequestTokens {
    fn split(
        input_uncached: Option<u64>,
        cache_read: Option<u64>,
        cache_write: Option<u64>,
        output: Option<u64>,
    ) -> Self {
        Self {
            input_uncached,
            cache_read,
            cache_write,
            output,
        }
    }

    fn inclusive(
        input: Option<u64>,
        read: Option<u64>,
        write: Option<u64>,
        output: Option<u64>,
    ) -> Self {
        Self::split(
            input.map(|n| {
                n.saturating_sub(read.unwrap_or(0))
                    .saturating_sub(write.unwrap_or(0))
            }),
            read,
            write,
            output,
        )
    }

    fn anthropic(u: &Value) -> Self {
        Self::split(
            u["input_tokens"].as_u64(),
            u["cache_read_input_tokens"].as_u64(),
            u["cache_creation_input_tokens"].as_u64(),
            u["output_tokens"].as_u64(),
        )
    }

    fn chat(u: &Value) -> Self {
        let details = &u["prompt_tokens_details"];
        let prompt = u["prompt_tokens"].as_u64();
        let read = details["cached_tokens"]
            .as_u64()
            .or_else(|| u["prompt_cache_hit_tokens"].as_u64())
            .or_else(|| u["cached_tokens"].as_u64())
            .or_else(|| {
                prompt
                    .zip(u["prompt_cache_miss_tokens"].as_u64())
                    .and_then(|(p, m)| p.checked_sub(m))
            });
        let write = details["cache_write_tokens"]
            .as_u64()
            .or_else(|| u["cache_creation_input_tokens"].as_u64());
        let mut tokens = Self::inclusive(prompt, read, write, u["completion_tokens"].as_u64());
        if tokens.input_uncached.is_none() {
            tokens.input_uncached = u["prompt_cache_miss_tokens"]
                .as_u64()
                .map(|n| n.saturating_sub(write.unwrap_or(0)));
        }
        tokens
    }

    fn responses(u: &Value) -> Self {
        let details = &u["input_tokens_details"];
        Self::inclusive(
            u["input_tokens"].as_u64(),
            details["cached_tokens"].as_u64(),
            details["cache_write_tokens"].as_u64(),
            u["output_tokens"].as_u64(),
        )
    }

    fn bedrock(u: &Value) -> Self {
        Self::split(
            u["inputTokens"].as_u64(),
            u["cacheReadInputTokens"].as_u64(),
            u["cacheWriteInputTokens"].as_u64(),
            u["outputTokens"].as_u64(),
        )
    }

    fn google(u: &Value) -> Self {
        let candidates = u["candidatesTokenCount"].as_u64();
        let reasoning = u["thoughtsTokenCount"].as_u64();
        let output = candidates.or(reasoning).map(|_| {
            candidates
                .unwrap_or(0)
                .saturating_add(reasoning.unwrap_or(0))
        });
        Self::inclusive(
            u["promptTokenCount"].as_u64(),
            u["cachedContentTokenCount"].as_u64(),
            None,
            output,
        )
    }

    pub fn reported(api: &str, raw: &Value) -> Self {
        if raw.get("prompt_tokens").is_some()
            || raw.get("completion_tokens").is_some()
            || raw.get("prompt_tokens_details").is_some()
            || raw.get("prompt_cache_hit_tokens").is_some()
            || raw.get("prompt_cache_miss_tokens").is_some()
        {
            Self::chat(raw)
        } else if api == "google-generative-ai" || raw.get("promptTokenCount").is_some() {
            Self::google(raw)
        } else if api.contains("responses") || raw.get("input_tokens_details").is_some() {
            Self::responses(raw)
        } else if api == "bedrock-converse-stream" || raw.get("inputTokens").is_some() {
            Self::bedrock(raw)
        } else {
            Self::anthropic(raw)
        }
    }

    pub fn input_including_cache(self) -> Option<u64> {
        self.input_uncached.map(|n| {
            n.saturating_add(self.cache_read.unwrap_or(0))
                .saturating_add(self.cache_write.unwrap_or(0))
        })
    }

    pub fn total(self) -> Option<u64> {
        self.input_including_cache()
            .zip(self.output)
            .map(|(i, o)| i.saturating_add(o))
    }

    pub fn accumulate(&mut self, other: Self) {
        fn add(a: &mut Option<u64>, b: Option<u64>) {
            if let Some(b) = b {
                *a = Some(a.unwrap_or(0).saturating_add(b));
            }
        }
        add(&mut self.input_uncached, other.input_uncached);
        add(&mut self.cache_read, other.cache_read);
        add(&mut self.cache_write, other.cache_write);
        add(&mut self.output, other.output);
    }

    /// Historical snapshots may contain only extracted columns, or a translated
    /// Chat payload. Old Bedrock used prompt_tokens for its uncached counter;
    /// the inclusive total distinguishes it from subsequent decoder versions.
    pub fn from_snapshot(s: &Value) -> Self {
        if let Some(value) = s.get("normalizedUsage") {
            if let Ok(tokens) = serde_json::from_value(value.clone()) {
                return tokens;
            }
        }
        let api = s["apiFormat"].as_str().unwrap_or_default();
        let raw = s.get("providerUsage").unwrap_or(&s["usage"]);
        if s.get("providerUsage").is_some() {
            return Self::reported(api, raw);
        }
        let measured = Self::reported(api, raw);
        let read = measured
            .cache_read
            .or_else(|| s["cacheReadTokens"].as_u64());
        let write = measured
            .cache_write
            .or_else(|| s["cacheWriteTokens"].as_u64());
        let output = measured.output.or_else(|| s["outputTokens"].as_u64());
        let input = raw["prompt_tokens"]
            .as_u64()
            .or_else(|| raw["input_tokens"].as_u64())
            .or_else(|| raw["inputTokens"].as_u64())
            .or_else(|| s["inputTokens"].as_u64());
        let total = raw["total_tokens"]
            .as_u64()
            .or_else(|| s["totalTokens"].as_u64());
        let split_total = input.zip(output).map(|(i, o)| {
            u128::from(i)
                + u128::from(o)
                + u128::from(read.unwrap_or(0))
                + u128::from(write.unwrap_or(0))
        });
        if api == "bedrock-converse-stream"
            && (raw.get("inputTokens").is_some()
                || input.is_some_and(|n| n < read.unwrap_or(0).saturating_add(write.unwrap_or(0)))
                || (total == Some(0)
                    && input.is_some_and(|n| n > 0)
                    && raw.get("prompt_tokens").is_some())
                || total.is_some() && total.map(u128::from) == split_total)
        {
            return Self::bedrock(&json!({"inputTokens":input,"cacheReadInputTokens":read,
                "cacheWriteInputTokens":write,"outputTokens":output}));
        }
        if raw.get("prompt_tokens").is_none()
            && (api.contains("responses") || raw.get("input_tokens_details").is_some())
        {
            return Self::responses(&json!({"input_tokens":input,"output_tokens":output,
                "input_tokens_details":{"cached_tokens":read,"cache_write_tokens":write}}));
        }
        if raw.get("prompt_tokens").is_none()
            && (api.contains("anthropic") || raw.get("input_tokens").is_some())
        {
            return Self::anthropic(&json!({"input_tokens":input,"cache_read_input_tokens":read,
                "cache_creation_input_tokens":write,"output_tokens":output}));
        }
        Self::chat(&json!({"prompt_tokens":input,"completion_tokens":output,
            "prompt_tokens_details":{"cached_tokens":read,"cache_write_tokens":write}}))
    }

    pub(crate) fn annotate(snapshot: &mut Value) {
        let tokens = Self::from_snapshot(snapshot);
        snapshot["normalizedUsage"] = json!(tokens);
        snapshot["inputTokens"] = json!(tokens.input_including_cache());
        snapshot["outputTokens"] = json!(tokens.output);
        snapshot["cacheReadTokens"] = json!(tokens.cache_read);
        snapshot["cacheWriteTokens"] = json!(tokens.cache_write);
        if let Some(total) = tokens.total() {
            snapshot["totalTokens"] = json!(total);
        }
    }

    /// Catalog streaming adapters expose Chat compatibility counters and retain
    /// the native object for the trace and for durable per-request storage.
    pub(crate) fn chat_event(api: &str, raw: &Value) -> Value {
        if !raw.is_object() {
            return Value::Null;
        }
        let tokens = Self::reported(api, raw);
        let mut details = raw["input_tokens_details"].clone();
        if let Some(read) = tokens.cache_read {
            details["cached_tokens"] = json!(read);
        }
        json!({"prompt_tokens":tokens.input_including_cache(),"completion_tokens":tokens.output,
            "total_tokens":raw["total_tokens"].as_u64().or_else(||raw["totalTokens"].as_u64()).or_else(||tokens.total()),
            "prompt_tokens_details":details,"cache_creation_input_tokens":tokens.cache_write,
            "completion_tokens_details":raw["output_tokens_details"],"providerUsage":raw,"providerApi":api})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_missing_counters_and_explicit_zero() {
        for api in [
            "anthropic",
            "openai",
            "openai-responses",
            "bedrock-converse-stream",
        ] {
            assert_eq!(
                RequestTokens::reported(api, &Value::Null),
                RequestTokens::default()
            );
        }
        let chat = RequestTokens::reported(
            "openai",
            &json!({"prompt_cache_miss_tokens":5,"prompt_cache_hit_tokens":0}),
        );
        assert_eq!(chat.input_including_cache(), Some(5));
        assert_eq!(chat.cache_read, Some(0));
        assert_eq!(chat.output, None);
        assert_eq!(
            RequestTokens::reported(
                "google-generative-ai",
                &json!({"promptTokenCount":100,"cachedContentTokenCount":75,"candidatesTokenCount":2,"thoughtsTokenCount":1})
            ),
            RequestTokens::split(Some(25), Some(75), None, Some(3))
        );
    }

    #[test]
    fn decodes_both_historical_bedrock_prompt_metrics() {
        for (prompt, total) in [(80, 103), (100, 103), (80, 0)] {
            let snapshot = json!({"apiFormat":"bedrock-converse-stream","usage":{
                "prompt_tokens":prompt,"prompt_tokens_details":{"cached_tokens":15},
                "cache_creation_input_tokens":5,"completion_tokens":3,"total_tokens":total}});
            assert_eq!(
                RequestTokens::from_snapshot(&snapshot),
                RequestTokens::split(Some(80), Some(15), Some(5), Some(3))
            );
        }
    }
}
