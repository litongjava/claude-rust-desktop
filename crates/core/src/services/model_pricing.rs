//! Built-in list prices for models whose provider publishes a fixed per-token
//! rate. Used only when the provider reports no cost and the user configured
//! no price for the model.
use crate::request_usage::RequestTokens;
use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};

/// USD per million tokens at peak time.
struct Rates {
    cache_hit: f64,
    cache_miss: f64,
    output: f64,
}

/// DeepSeek list prices (api-docs.deepseek.com/quick_start/pricing, 2026-10).
/// The legacy V4 Flash names are billed at the Flash price.
fn rates(model: &str) -> Option<Rates> {
    let model = model.to_ascii_lowercase();
    let model = model.rsplit("::").next().unwrap_or(&model);
    if model == "deepseek-flash"
        || model.starts_with("deepseek-flash-")
        || model.starts_with("deepseek-v4.1-flash")
        || model.starts_with("deepseek-v4-flash")
    {
        Some(Rates { cache_hit: 0.006, cache_miss: 0.30, output: 1.20 })
    } else if model.starts_with("deepseek-v4-pro") {
        Some(Rates { cache_hit: 0.044, cache_miss: 1.32, output: 3.96 })
    } else {
        None
    }
}

/// DeepSeek peak hours: 01:00-04:00 and 06:00-10:00 UTC, Monday to Friday.
/// Other times are billed at half price. Chinese public holidays are also
/// off-peak but are not known here, so they are priced as ordinary days.
fn is_peak(time: DateTime<Utc>) -> bool {
    if matches!(time.weekday(), Weekday::Sat | Weekday::Sun) {
        return false;
    }
    matches!(time.hour(), 1..=3 | 6..=9)
}

/// Estimated cost of one recorded request, or None when the model has no
/// built-in price or the token counters are missing.
pub fn list_price(
    model: &str,
    started_at_ms: Option<i64>,
    usage: RequestTokens,
) -> Option<f64> {
    let rates = rates(model)?;
    let output = usage.output?;
    let cache_read = usage.cache_read.unwrap_or(0);
    let miss = usage
        .input_uncached?
        .saturating_add(usage.cache_write.unwrap_or(0));
    let factor = match started_at_ms.and_then(DateTime::<Utc>::from_timestamp_millis) {
        Some(time) if !is_peak(time) => 0.5,
        _ => 1.0,
    };
    let cost = (cache_read as f64 * rates.cache_hit
        + miss as f64 * rates.cache_miss
        + output as f64 * rates.output)
        * factor
        / 1_000_000.0;
    cost.is_finite().then_some(cost)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Option<i64> {
        Some(DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis())
    }

    fn counts(input_uncached: u64, cache_read: u64, output: u64) -> RequestTokens {
        RequestTokens {
            input_uncached: Some(input_uncached),
            cache_read: Some(cache_read),
            cache_write: None,
            output: Some(output),
            ..Default::default()
        }
    }

    #[test]
    fn deepseek_prices_split_cache_hits_and_peak_hours() {
        let usage = counts(1_000_000, 1_000_000, 1_000_000);
        let peak = list_price("deepseek-flash", at("2026-10-23T02:00:00Z"), usage).unwrap();
        assert!((peak - (0.006 + 0.30 + 1.20)).abs() < 1e-9);
        let weekend = list_price("deepseek-flash", at("2026-10-24T02:00:00Z"), usage).unwrap();
        assert!((weekend - peak / 2.0).abs() < 1e-9);
        let gap = list_price(
            "deepseek-v4-flash",
            at("2026-10-23T04:00:00Z"),
            counts(1_000_000, 0, 0),
        )
        .unwrap();
        assert!((gap - 0.15).abs() < 1e-9);
    }

    #[test]
    fn cached_prompt_tokens_use_the_hit_price_once() {
        let cost = list_price(
            "deepseek-v4-pro",
            at("2026-10-23T07:00:00Z"),
            counts(600_000, 400_000, 0),
        )
        .unwrap();
        assert!((cost - (0.4 * 0.044 + 0.6 * 1.32)).abs() < 1e-9);
        let cost = list_price(
            "cli::deepseek-v4-pro",
            at("2026-10-23T07:00:00Z"),
            counts(100_000, 900_000, 0),
        )
        .unwrap();
        assert!((cost - (0.9 * 0.044 + 0.1 * 1.32)).abs() < 1e-9);
    }

    #[test]
    fn unknown_models_and_missing_counters_stay_unpriced() {
        assert!(list_price("gpt-x", None, counts(1, 0, 1)).is_none());
        assert!(list_price("deepseek-flash", None, RequestTokens::default()).is_none());
    }
}
