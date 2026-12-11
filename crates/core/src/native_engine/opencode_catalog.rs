//! Model limits stored from OpenCode's model catalogue.
//!
//! `src/data/opencodeModels.json` is generated from
//! `https://opencode.ai/inference/v1/models` plus the Go endpoint
//! `https://opencode.ai/inference/go/openai/v1/models`. A provider model whose
//! own configuration omits a limit resolves to the value OpenCode declares
//! instead of the conservative 80k fallback.
use serde_json::Value;
use std::sync::LazyLock;

static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../src/data/opencodeModels.json"))
        .expect("embedded OpenCode model catalogue")
});

/// Provider-qualified, path-qualified and batch suffixes are not part of an ID.
pub(super) fn normalize(model_id: &str) -> &str {
    let id = model_id.rsplit("::").next().unwrap_or(model_id);
    let id = id.rsplit('/').next().unwrap_or(id);
    let id = id.strip_suffix(":batch").unwrap_or(id);
    id.strip_suffix("[1m]")
        .or_else(|| id.strip_suffix("[1M]"))
        .unwrap_or(id)
}

pub(super) fn model(model_id: &str) -> Option<&'static Value> {
    let id = normalize(model_id);
    CATALOG["models"]
        .as_array()?
        .iter()
        .find(|entry| entry["id"] == id)
}

fn positive(entry: &Value, field: &str) -> Option<u32> {
    entry[field]
        .as_u64()
        .filter(|value| *value > 0)
        .and_then(|value| u32::try_from(value).ok())
}

/// Context window OpenCode declares for this model, if it is in the catalogue.
pub fn context_window(model_id: &str) -> Option<u32> {
    positive(model(model_id)?, "contextWindow")
}

/// Maximum output tokens OpenCode declares for this model, if it is in the catalogue.
pub fn max_tokens(model_id: &str) -> Option<u32> {
    positive(model(model_id)?, "outputTokens")
}

/// Whether OpenCode declares image input for this model.
pub fn supports_vision(model_id: &str) -> Option<bool> {
    let entry = model(model_id)?;
    if let Some(value) = entry["supportsVision"].as_bool() {
        return Some(value);
    }
    entry["inputTypes"].as_array().map(|types| {
        types
            .iter()
            .filter_map(Value::as_str)
            .any(|kind| kind.eq_ignore_ascii_case("image"))
    })
}

/// Whether the catalogue declares this non-text input kind.
///
/// `None` means the model is absent or declares no input kinds, so the
/// endpoint decides. Only `Some(false)` is evidence enough to reject locally.
pub fn accepts(model_id: &str, kind: &str) -> Option<bool> {
    let types = model(model_id)?["inputTypes"].as_array()?;
    Some(
        types
            .iter()
            .filter_map(Value::as_str)
            .any(|declared| declared.eq_ignore_ascii_case(kind)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_models_cover_the_live_catalogues() {
        let models = CATALOG["models"].as_array().unwrap();
        assert_eq!(models.len(), 124);
        assert_eq!(
            models.iter().filter(|entry| entry["go"] == true).count(),
            36,
            "the Go endpoint's models stay marked"
        );
        assert_eq!(context_window("kimi-k3.1-pro"), Some(1_048_576));
        assert_eq!(max_tokens("kimi-k3.1-pro"), Some(1_048_576));
        assert_eq!(context_window("gpt-6-luna"), Some(1_050_000));
        assert_eq!(max_tokens("gpt-6-luna"), Some(128_000));
        assert_eq!(supports_vision("kimi-k3.1-pro"), Some(true));
        assert_eq!(supports_vision("deepseek-v4-pro"), Some(false));
        assert_eq!(accepts("kimi-k3.1-pro", "video"), Some(true));
        assert_eq!(accepts("kimi-k3.1-pro", "audio"), Some(false));
        assert_eq!(accepts("kimi-k3.1-pro", "pdf"), Some(false));
        assert_eq!(accepts("deepseek-v4-pro", "video"), Some(false));
    }

    #[test]
    fn lookup_accepts_qualified_and_batch_ids() {
        for id in [
            "kimi-k3.1-pro",
            "cpa::kimi-k3.1-pro",
            "moonshotai/kimi-k3.1-pro",
            "kimi-k3.1-pro[1m]",
            "kimi-k3.1-pro:batch",
        ] {
            assert_eq!(
                context_window(id),
                Some(1_048_576),
                "lookup for {id}"
            );
        }
    }

    #[test]
    fn unknown_models_stay_unknown() {
        assert_eq!(context_window("not-a-real-model"), None);
        assert_eq!(max_tokens("not-a-real-model"), None);
        assert_eq!(supports_vision("not-a-real-model"), None);
        assert_eq!(accepts("not-a-real-model", "audio"), None);
    }
}
