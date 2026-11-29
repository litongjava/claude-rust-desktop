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

    pub fn from_snapshot(snapshot: &Value) -> Self {
        snapshot
            .get("normalizedUsage")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default()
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

}
