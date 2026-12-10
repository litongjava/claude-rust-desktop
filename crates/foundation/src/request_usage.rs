//! Disjoint, provider-reported token counters for one physical model request.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RequestTokens {
    pub input_uncached: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub content: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_5m: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_audio: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_audio: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted_prediction: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected_prediction: Option<u64>,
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
            ..Default::default()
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
        let cache_write_5m = u["cache_creation"]["ephemeral_5m_input_tokens"].as_u64();
        let cache_write_1h = u["cache_creation"]["ephemeral_1h_input_tokens"].as_u64();
        let cache_write = u["cache_creation_input_tokens"].as_u64().or_else(|| {
            [cache_write_5m, cache_write_1h]
                .into_iter()
                .flatten()
                .reduce(u64::saturating_add)
        });
        Self {
            cache_write_5m,
            cache_write_1h,
            ..Self::split(
                u["input_tokens"].as_u64(),
                u["cache_read_input_tokens"].as_u64(),
                cache_write,
                u["output_tokens"].as_u64(),
            )
        }
    }

    fn chat(u: &Value) -> Self {
        let details = &u["prompt_tokens_details"];
        let prompt = u["prompt_tokens"].as_u64();
        let read = details["cached_tokens"]
            .as_u64()
            .or_else(|| u["cache_read_input_tokens"].as_u64())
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

    /// Catalog adapters transport a measurement beside the complete native report.
    pub fn from_report<'a>(api: &str, report: &'a Value) -> (&'a Value, Self) {
        if let (Some(raw), Some(tokens)) =
            (report.get("providerUsage"), report.get("normalizedUsage"))
        {
            if let Ok(tokens) = Self::deserialize(tokens) {
                return (raw, tokens);
            }
        }
        (report, Self::reported(api, report))
    }

    pub fn reported(api: &str, raw: &Value) -> Self {
        let mut tokens = if raw.get("prompt_tokens").is_some()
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
        };
        tokens.reasoning = raw["completion_tokens_details"]["reasoning_tokens"]
            .as_u64()
            .or_else(|| raw["output_tokens_details"]["reasoning_tokens"].as_u64())
            .or_else(|| raw["reasoning_tokens"].as_u64())
            .or_else(|| raw["thoughtsTokenCount"].as_u64());
        tokens.input_audio = raw["prompt_tokens_details"]["audio_tokens"]
            .as_u64()
            .or_else(|| raw["input_tokens_details"]["audio_tokens"].as_u64());
        tokens.output_audio = raw["completion_tokens_details"]["audio_tokens"]
            .as_u64()
            .or_else(|| raw["output_tokens_details"]["audio_tokens"].as_u64());
        tokens.accepted_prediction = raw["completion_tokens_details"]["accepted_prediction_tokens"]
            .as_u64()
            .or_else(|| raw["output_tokens_details"]["accepted_prediction_tokens"].as_u64());
        tokens.rejected_prediction = raw["completion_tokens_details"]["rejected_prediction_tokens"]
            .as_u64()
            .or_else(|| raw["output_tokens_details"]["rejected_prediction_tokens"].as_u64());
        tokens.content = tokens
            .output
            .zip(tokens.reasoning)
            .and_then(|(all, reasoning)| all.checked_sub(reasoning));
        tokens
    }

    pub fn input_including_cache(self) -> Option<u64> {
        UsageTotals::from(self).input().map(clamp)
    }

    pub fn total(self) -> Option<u64> {
        UsageTotals::from(self).total().map(clamp)
    }

    /// Build the result once, after all physical requests in the turn have been summed.
    pub fn sdk_usage(self, format: SdkUsageFormat, mut provider: Value) -> Value {
        if self == Self::default() {
            return provider;
        }
        let input = self.input_including_cache();
        let mut usage = json!(self);
        usage["input_including_cache"] = json!(input);
        match format {
            SdkUsageFormat::Anthropic => {
                if self.cache_write_5m.is_some() || self.cache_write_1h.is_some() {
                    usage["cache_creation"] = json!({
                        "ephemeral_5m_input_tokens": self.cache_write_5m,
                        "ephemeral_1h_input_tokens": self.cache_write_1h
                    });
                }
                usage["input_tokens"] = json!(self.input_uncached);
                usage["output_tokens"] = json!(self.output);
                usage["cache_read_input_tokens"] = json!(self.cache_read);
                usage["cache_creation_input_tokens"] = json!(self.cache_write);
            }
            SdkUsageFormat::Chat | SdkUsageFormat::Responses => {
                let mut prompt =
                    json!({"cached_tokens":self.cache_read,"cache_write_tokens":self.cache_write});
                let mut completion = json!({"reasoning_tokens":self.reasoning});
                if let Some(audio) = self.input_audio {
                    prompt["audio_tokens"] = json!(audio);
                }
                for (field, count) in [
                    ("audio_tokens", self.output_audio),
                    ("accepted_prediction_tokens", self.accepted_prediction),
                    ("rejected_prediction_tokens", self.rejected_prediction),
                ] {
                    if let Some(count) = count {
                        completion[field] = json!(count);
                    }
                }
                usage["prompt_tokens"] = json!(input);
                usage["prompt_cache_hit_tokens"] = json!(self.cache_read);
                usage["prompt_cache_miss_tokens"] = json!([self.input_uncached, self.cache_write]
                    .into_iter()
                    .flatten()
                    .reduce(u64::saturating_add));
                usage["completion_tokens"] = json!(self.output);
                usage["total_tokens"] = json!(self.total());
                usage["cache_creation_input_tokens"] = json!(self.cache_write);
                usage["cache_read_input_tokens"] = json!(self.cache_read);
                usage["prompt_tokens_details"] = prompt.clone();
                usage["completion_tokens_details"] = completion.clone();
                if format == SdkUsageFormat::Responses {
                    usage["input_tokens"] = json!(input);
                    usage["output_tokens"] = json!(self.output);
                    usage["input_tokens_details"] = prompt;
                    usage["output_tokens_details"] = completion;
                }
            }
        }
        overlay_aliases(&mut provider, usage);
        provider
    }

    pub fn from_snapshot(snapshot: &Value) -> Self {
        snapshot
            .get("normalizedUsage")
            .and_then(|value| Self::deserialize(value).ok())
            .unwrap_or_default()
    }

    /// Catalog streaming adapters expose Chat compatibility counters and retain
    /// the native object for the trace and for durable per-request storage.
    pub fn chat_event(api: &str, raw: &Value) -> Value {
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
            "completion_tokens_details":raw["output_tokens_details"],"providerUsage":raw,"providerApi":api,
            "normalizedUsage":tokens})
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SdkUsageFormat {
    Chat,
    Anthropic,
    Responses,
}

impl SdkUsageFormat {
    pub fn matches(self, protocol: &str) -> bool {
        matches!(
            (self, protocol),
            (Self::Chat, "openai" | "openai-completions")
                | (Self::Anthropic, "anthropic" | "anthropic-messages")
                | (
                    Self::Responses,
                    "openai-responses" | "openai-responses-compact"
                )
        )
    }
}

/// Usage members that break one request down by its input items. Their keys
/// are item ids, so a turn-wide sum would only collect every id of every
/// request: one subagent turn reached 0.5 MB this way and its result event no
/// longer fit the background report window.
const PER_ITEM_BREAKDOWNS: [&str; 1] = ["attribution"];

// Merge accumulated physical requests, distinct from patching one cumulative stream report.
pub fn add_provider_report(sum: &mut Value, report: Value) {
    match report {
        Value::Object(fields) => {
            if !sum.is_object() {
                *sum = json!({});
            }
            for (key, value) in fields {
                if PER_ITEM_BREAKDOWNS.contains(&key.as_str()) {
                    continue;
                }
                add_provider_report(&mut sum[key], value);
            }
        }
        Value::Array(items) => {
            if !sum.is_array() {
                *sum = json!([]);
            }
            let target = sum.as_array_mut().unwrap();
            target.resize_with(target.len().max(items.len()), || Value::Null);
            for (slot, value) in target.iter_mut().zip(items) {
                add_provider_report(slot, value);
            }
        }
        Value::Number(next) if sum.is_number() => {
            let prior = sum.as_number().unwrap();
            let integer = prior
                .as_i128()
                .zip(next.as_i128())
                .and_then(|(a, b)| serde_json::Number::from_i128(a + b));
            *sum = integer
                .map(Value::Number)
                .unwrap_or_else(|| json!(prior.as_f64().unwrap() + next.as_f64().unwrap()));
        }
        // A later request can omit a measurement explicitly. Keep the numeric
        // contribution already seen at this path (including nested counts).
        Value::Null if sum.is_number() || sum.is_object() || sum.is_array() => (),
        value => *sum = value,
    }
}

/// Preserve other native details at every level where a normalized alias is overlaid.
fn overlay_aliases(target: &mut Value, aliases: Value) {
    if let Value::Object(fields) = aliases {
        if !target.is_object() {
            *target = json!({});
        }
        for (key, value) in fields {
            overlay_aliases(&mut target[key], value);
        }
    } else {
        *target = aliases;
    }
}

/// Signed wide arithmetic also supports reversing projection deltas after a replacement.
#[derive(Clone, Debug, Default)]
pub struct UsageTotals {
    components: [Option<i128>; 12],
    requests: i64,
    measured: i64,
}

impl From<RequestTokens> for UsageTotals {
    fn from(tokens: RequestTokens) -> Self {
        let mut sum = Self::default();
        sum.add(tokens);
        sum
    }
}

fn clamp(n: i128) -> u64 {
    n.clamp(0, u64::MAX as i128) as u64
}

impl UsageTotals {
    pub fn requests(&self) -> i64 {
        self.requests
    }

    pub fn add(&mut self, record: RequestTokens) {
        self.apply(record, 1);
    }

    pub fn apply(&mut self, tokens: RequestTokens, direction: i64) {
        self.requests += direction;
        if tokens != RequestTokens::default() {
            self.measured += direction;
        }
        let fields = [
            tokens.input_uncached,
            tokens.cache_read,
            tokens.cache_write,
            tokens.output,
            tokens.reasoning,
            tokens.content,
            tokens.cache_write_5m,
            tokens.cache_write_1h,
            tokens.input_audio,
            tokens.output_audio,
            tokens.accepted_prediction,
            tokens.rejected_prediction,
        ];
        self.add_components(
            fields.map(|field| field.map(|n| i128::from(direction) * i128::from(n))),
        );
    }

    pub fn merge(&mut self, other: &Self) {
        self.requests += other.requests;
        self.measured += other.measured;
        self.add_components(other.components);
    }

    fn add_components(&mut self, fields: [Option<i128>; 12]) {
        for (sum, field) in self.components.iter_mut().zip(fields) {
            if let Some(count) = field {
                *sum = Some(sum.unwrap_or(0) + count);
            }
        }
    }

    pub fn tokens(&self) -> RequestTokens {
        let [input_uncached, cache_read, cache_write, output, reasoning, content, cache_write_5m, cache_write_1h, input_audio, output_audio, accepted_prediction, rejected_prediction] =
            self.components.map(|value| value.map(clamp));
        RequestTokens {
            input_uncached,
            cache_read,
            cache_write,
            output,
            reasoning,
            content,
            cache_write_5m,
            cache_write_1h,
            input_audio,
            output_audio,
            accepted_prediction,
            rejected_prediction,
        }
    }

    /// A group with no requests has a known zero total. An unreported
    /// component stays null for a nonempty group until a request measures it.
    pub fn report(&self) -> Value {
        let mut record = json!(self.tokens());
        record["input_including_cache"] = json!(self.input().map(clamp));
        record["total"] = json!(self.total().map(clamp));
        if self.requests == 0 {
            for field in record.as_object_mut().unwrap().values_mut() {
                *field = json!(0);
            }
        }
        record["requests"] = json!(self.requests);
        record["measured_requests"] = json!(self.measured);
        record
    }

    fn input(&self) -> Option<i128> {
        self.components[..3]
            .iter()
            .flatten()
            .copied()
            .reduce(std::ops::Add::add)
    }

    /// Uncached input, output, cache reads and writes for numeric statistics.
    pub fn stats_buckets(&self) -> [i128; 4] {
        let c = &self.components;
        [c[0], c[3], c[1], c[2]].map(Option::unwrap_or_default)
    }

    pub fn total(&self) -> Option<i128> {
        [self.input(), self.components[3]]
            .into_iter()
            .flatten()
            .reduce(std::ops::Add::add)
    }

    pub fn projection(&self) -> [i128; 3] {
        [self.input(), self.components[3], self.total()].map(Option::unwrap_or_default)
    }
}

impl FromIterator<RequestTokens> for UsageTotals {
    fn from_iter<I: IntoIterator<Item = RequestTokens>>(records: I) -> Self {
        let mut sum = Self::default();
        for record in records {
            sum.add(record);
        }
        sum
    }
}

pub fn deserialize_provider_usage<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Value>, D::Error> {
    Ok(Option::<serde_json::Map<String, Value>>::deserialize(d)?.map(Value::Object))
}

/// A catalog adapter already accumulated the raw fields and derived their measurement.
/// Replace that whole measurement so a corrected report can invalidate a derived field.
pub fn merge_transport_report(current: &mut Value, update: &Value) {
    if update.get("providerApi").is_some() && update.get("normalizedUsage").is_some() {
        *current = update.clone();
    } else {
        merge_report(current, update);
    }
}

/// Merge cumulative reports without erasing a previously reported counter.
pub fn merge_report(current: &mut Value, reported: &Value) {
    if let Some(fields) = reported.as_object() {
        if !current.is_object() {
            *current = json!({});
        }
        for (key, value) in fields {
            if !value.is_null() || current.get(key).is_none() {
                merge_report(&mut current[key], value);
            }
        }
    } else if !reported.is_null() {
        *current = reported.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_reports_sum_numeric_paths_and_keep_last_metadata() {
        let mut raw = json!({});
        for report in [
            json!({"vendor":{"n":4,"label":"first","values":[1, "old"]},"cost":0.25}),
            json!({"vendor":{"n":null,"label":"pending"},"cost":null}),
            json!({"vendor":{"n":-2,"label":"last","values":[3, "new"]},"cost":0.5}),
        ] {
            add_provider_report(&mut raw, report);
        }
        let result = RequestTokens::default().sdk_usage(SdkUsageFormat::Chat, raw);
        assert_eq!(
            result,
            json!({"vendor":{"n":2,"label":"last","values":[4,"new"]},"cost":0.75})
        );
    }

    #[test]
    fn per_item_breakdowns_are_not_summed_across_requests() {
        let mut raw = json!({});
        for item in ["fc_1", "fc_2"] {
            add_provider_report(
                &mut raw,
                json!({"input_tokens":10,"attribution":{"items":{item:{"input_tokens":10}}}}),
            );
        }
        assert_eq!(raw, json!({"input_tokens":20}));
    }

    #[test]
    fn flat_chat_cache_and_partial_reports_share_one_input_metric() {
        let flat = RequestTokens::reported(
            "openai",
            &json!({"prompt_tokens":100,
            "cache_read_input_tokens":75,"cache_creation_input_tokens":5,"completion_tokens":10,
            "completion_tokens_details":{"reasoning_tokens":7}}),
        );
        assert_eq!(flat.input_uncached, Some(20));
        assert_eq!(flat.cache_read, Some(75));
        assert_eq!(flat.cache_write, Some(5));
        assert_eq!((flat.reasoning, flat.content), (Some(7), Some(3)));
        let cached = RequestTokens::reported(
            "openai",
            &json!({"prompt_tokens_details":{"cached_tokens":75}}),
        );
        assert_eq!(cached.input_including_cache(), Some(75));
        let sum: UsageTotals = [flat, cached].into_iter().collect();
        assert_eq!(sum.report()["input_including_cache"], 175);
        assert_eq!(sum.projection(), [175, 10, 185]);
    }

    #[test]
    fn catalog_measurements_replace_derived_fields_after_a_provider_correction() {
        let mut report = Value::Null;
        let mut transport = Value::Null;
        for reasoning in [7, 12] {
            merge_report(
                &mut report,
                &json!({"output_tokens":10,"output_tokens_details":{"reasoning_tokens":reasoning}}),
            );
            let event = RequestTokens::chat_event("openai-responses", &report);
            merge_transport_report(&mut transport, &event);
            let (raw, tokens) = RequestTokens::from_report("openai", &transport);
            assert_eq!(raw, &report);
            assert_eq!(tokens.reasoning, Some(reasoning));
            assert_eq!(tokens.content, 10u64.checked_sub(reasoning));
        }
    }

    #[test]
    fn sdk_detail_counts_sum_across_requests_without_changing_output() {
        let tokens = RequestTokens::reported(
            "openai",
            &json!({"completion_tokens":10,
                "prompt_tokens_details":{"audio_tokens":1},
                "completion_tokens_details":{"audio_tokens":2,"accepted_prediction_tokens":3,"rejected_prediction_tokens":4}
            }),
        );
        let totals: UsageTotals = [tokens, tokens].into_iter().collect();
        let result = totals.tokens().sdk_usage(SdkUsageFormat::Chat, json!({}));
        assert_eq!(result["completion_tokens"], 20);
        assert_eq!(result["prompt_tokens_details"]["audio_tokens"], 2);
        assert_eq!(
            result["completion_tokens_details"],
            json!({"reasoning_tokens":null,
            "audio_tokens":4, "accepted_prediction_tokens":6,"rejected_prediction_tokens":8})
        );
    }

    #[test]
    fn anthropic_cache_lifetimes_sum_without_double_charging_input() {
        let totals: UsageTotals = [
            json!({"cache_creation_input_tokens":5,"cache_creation":{"ephemeral_5m_input_tokens":5}}),
            json!({"cache_creation":{"ephemeral_5m_input_tokens":2,"ephemeral_1h_input_tokens":3}}),
        ].iter().map(|raw| RequestTokens::reported("anthropic", raw)).collect();
        let result = totals
            .tokens()
            .sdk_usage(SdkUsageFormat::Anthropic, json!({}));
        assert_eq!(
            result["cache_creation"],
            json!({"ephemeral_5m_input_tokens":7,"ephemeral_1h_input_tokens":3})
        );
        assert_eq!(result["cache_creation_input_tokens"], 10);
        assert_eq!(result["input_including_cache"], 10);
    }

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
            RequestTokens {
                reasoning: Some(1),
                content: Some(2),
                ..RequestTokens::split(Some(25), Some(75), None, Some(3))
            }
        );
    }

}
