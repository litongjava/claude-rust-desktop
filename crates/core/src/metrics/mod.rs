//! Process-wide metrics in the Prometheus text exposition format.
//!
//! The engine only needs counters, gauges and histograms behind `/metrics` and
//! `/health`, so the types below implement exactly that surface over
//! `std::sync::atomic`. Keeping a metrics client library out of the dependency
//! graph means the CLI, the desktop shell and the worker share one
//! implementation instead of compiling a stack that only ever renders text.
//!
//! [`gather_metrics`] writes the family names, `# HELP`/`# TYPE` lines,
//! `_bucket`/`_sum`/`_count` suffixes and `le` labels a Prometheus scrape
//! expects, so existing scrapers need no change.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Instant;

/// Metrics are read for reporting, never to synchronize work, so relaxed
/// ordering is enough and keeps the hot paths free of fences.
const RELAXED: Ordering = Ordering::Relaxed;

/// Add `delta` to an `f64` held as raw bits, retrying until the
/// compare-and-swap wins.
fn add_f64(bits: &AtomicU64, delta: f64) {
    let mut current = bits.load(RELAXED);
    loop {
        let next = f64::from_bits(current) + delta;
        match bits.compare_exchange_weak(current, next.to_bits(), RELAXED, RELAXED) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

fn write_header(out: &mut String, name: &str, help: &str, kind: &str) {
    out.push_str("# HELP ");
    out.push_str(name);
    out.push(' ');
    for ch in help.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out.push('\n');
    out.push_str("# TYPE ");
    out.push_str(name);
    out.push(' ');
    out.push_str(kind);
    out.push('\n');
}

/// A monotonically increasing `f64` counter.
pub struct Counter {
    name: &'static str,
    help: &'static str,
    bits: AtomicU64,
}

impl Counter {
    fn new(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            help,
            bits: AtomicU64::new(0),
        }
    }

    pub fn inc(&self) {
        self.inc_by(1.0);
    }

    pub fn inc_by(&self, value: f64) {
        if value.is_finite() && value > 0.0 {
            add_f64(&self.bits, value);
        }
    }

    pub fn get(&self) -> f64 {
        f64::from_bits(self.bits.load(RELAXED))
    }

    fn render(&self, out: &mut String) {
        write_header(out, self.name, self.help, "counter");
        let _ = writeln!(out, "{} {}", self.name, self.get());
    }
}

/// A monotonically increasing integer counter.
pub struct IntCounter {
    name: &'static str,
    help: &'static str,
    value: AtomicU64,
}

impl IntCounter {
    fn new(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            help,
            value: AtomicU64::new(0),
        }
    }

    pub fn inc(&self) {
        self.inc_by(1);
    }

    pub fn inc_by(&self, value: u64) {
        self.value.fetch_add(value, RELAXED);
    }

    pub fn get(&self) -> u64 {
        self.value.load(RELAXED)
    }

    fn render(&self, out: &mut String) {
        write_header(out, self.name, self.help, "counter");
        let _ = writeln!(out, "{} {}", self.name, self.get());
    }
}

/// An integer that can go up and down.
pub struct IntGauge {
    name: &'static str,
    help: &'static str,
    value: AtomicI64,
}

impl IntGauge {
    fn new(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            help,
            value: AtomicI64::new(0),
        }
    }

    pub fn inc(&self) {
        self.value.fetch_add(1, RELAXED);
    }

    pub fn dec(&self) {
        self.value.fetch_sub(1, RELAXED);
    }

    pub fn set(&self, value: i64) {
        self.value.store(value, RELAXED);
    }

    pub fn get(&self) -> i64 {
        self.value.load(RELAXED)
    }

    fn render(&self, out: &mut String) {
        write_header(out, self.name, self.help, "gauge");
        let _ = writeln!(out, "{} {}", self.name, self.get());
    }
}

/// A histogram over fixed upper bounds, rendered with cumulative buckets.
pub struct Histogram {
    name: &'static str,
    help: &'static str,
    bounds: &'static [f64],
    /// Observations per bucket; the last slot counts everything above every
    /// bound. Cumulative counts are derived at render time.
    counts: Vec<AtomicU64>,
    sum_bits: AtomicU64,
    total: AtomicU64,
}

impl Histogram {
    fn new(name: &'static str, help: &'static str, bounds: &'static [f64]) -> Self {
        let mut counts = Vec::with_capacity(bounds.len() + 1);
        counts.resize_with(bounds.len() + 1, || AtomicU64::new(0));
        Self {
            name,
            help,
            bounds,
            counts,
            sum_bits: AtomicU64::new(0),
            total: AtomicU64::new(0),
        }
    }

    /// Record one observation, in the family's unit (seconds for durations).
    pub fn observe(&self, value: f64) {
        // NaN compares false against every bound and lands in the `+Inf` slot.
        let index = self
            .bounds
            .iter()
            .position(|bound| value <= *bound)
            .unwrap_or(self.bounds.len());
        self.counts[index].fetch_add(1, RELAXED);
        self.total.fetch_add(1, RELAXED);
        if value.is_finite() && value != 0.0 {
            add_f64(&self.sum_bits, value);
        }
    }

    /// Start a timer that records its elapsed time when dropped.
    pub fn start_timer(&self) -> HistogramTimer<'_> {
        HistogramTimer {
            histogram: self,
            start: Instant::now(),
        }
    }

    pub fn count(&self) -> u64 {
        self.total.load(RELAXED)
    }

    pub fn sum(&self) -> f64 {
        f64::from_bits(self.sum_bits.load(RELAXED))
    }

    fn render(&self, out: &mut String) {
        write_header(out, self.name, self.help, "histogram");
        let mut cumulative = 0u64;
        for (index, bound) in self.bounds.iter().enumerate() {
            cumulative += self.counts[index].load(RELAXED);
            let _ = writeln!(
                out,
                "{}_bucket{{le=\"{}\"}} {}",
                self.name, bound, cumulative
            );
        }
        cumulative += self.counts[self.bounds.len()].load(RELAXED);
        let _ = writeln!(out, "{}_bucket{{le=\"+Inf\"}} {}", self.name, cumulative);
        let _ = writeln!(out, "{}_sum {}", self.name, self.sum());
        // Reuse the bucket snapshot so a concurrent `observe` cannot make
        // `_count` disagree with the `+Inf` bucket in the same scrape.
        let _ = writeln!(out, "{}_count {}", self.name, cumulative);
    }
}

/// Records the elapsed time of its scope into a [`Histogram`] when dropped.
pub struct HistogramTimer<'a> {
    histogram: &'a Histogram,
    start: Instant,
}

impl Drop for HistogramTimer<'_> {
    fn drop(&mut self) {
        self.histogram.observe(self.start.elapsed().as_secs_f64());
    }
}

pub static HTTP_REQUESTS_TOTAL: LazyLock<Counter> = LazyLock::new(|| {
    Counter::new("http_requests_total", "Total HTTP requests")
});

pub static HTTP_REQUEST_DURATION: LazyLock<Histogram> = LazyLock::new(|| {
    Histogram::new(
        "http_request_duration_seconds",
        "HTTP request duration",
        &[0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0],
    )
});

pub static ACTIVE_SSE_CONNECTIONS: LazyLock<IntGauge> =
    LazyLock::new(|| IntGauge::new("active_sse_connections", "Active SSE connections"));

pub static TOOL_CALLS_TOTAL: LazyLock<Counter> =
    LazyLock::new(|| Counter::new("tool_calls_total", "Total tool calls"));

pub static TOOL_CALL_DURATION: LazyLock<Histogram> = LazyLock::new(|| {
    Histogram::new(
        "tool_call_duration_seconds",
        "Tool call duration",
        &[0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0],
    )
});

pub static TOKENS_CONSUMED: LazyLock<Counter> =
    LazyLock::new(|| Counter::new("tokens_consumed_total", "Total tokens consumed"));

pub static TOKENS_INPUT: LazyLock<IntCounter> =
    LazyLock::new(|| IntCounter::new("tokens_input_total", "Total input tokens"));

pub static TOKENS_OUTPUT: LazyLock<IntCounter> =
    LazyLock::new(|| IntCounter::new("tokens_output_total", "Total output tokens"));

pub static TOKENS_SAVED_COMPRESSION: LazyLock<IntCounter> = LazyLock::new(|| {
    IntCounter::new(
        "tokens_saved_compression_total",
        "Tokens saved through compression",
    )
});

pub static TOKENS_PROCESSED: LazyLock<IntCounter> =
    LazyLock::new(|| IntCounter::new("tokens_processed_total", "Total tokens processed"));

pub static MEMORY_SEGMENTS: LazyLock<IntGauge> =
    LazyLock::new(|| IntGauge::new("memory_segments_total", "Total memory segments"));

pub static RLM_FEEDBACK_COUNT: LazyLock<IntCounter> =
    LazyLock::new(|| IntCounter::new("rlm_feedback_total", "Total RLM feedback events"));

/// Render every registered family in the Prometheus text exposition format.
pub fn gather_metrics() -> String {
    let mut out = String::new();
    HTTP_REQUESTS_TOTAL.render(&mut out);
    HTTP_REQUEST_DURATION.render(&mut out);
    ACTIVE_SSE_CONNECTIONS.render(&mut out);
    TOOL_CALLS_TOTAL.render(&mut out);
    TOOL_CALL_DURATION.render(&mut out);
    TOKENS_CONSUMED.render(&mut out);
    TOKENS_INPUT.render(&mut out);
    TOKENS_OUTPUT.render(&mut out);
    TOKENS_SAVED_COMPRESSION.render(&mut out);
    TOKENS_PROCESSED.render(&mut out);
    MEMORY_SEGMENTS.render(&mut out);
    RLM_FEEDBACK_COUNT.render(&mut out);
    out
}

/// Convenience function to record token usage
pub fn record_tokens(input: u64, output: u64) {
    TOKENS_INPUT.inc_by(input);
    TOKENS_OUTPUT.inc_by(output);
    TOKENS_CONSUMED.inc_by((input + output) as f64);
}

/// Convenience function to record tokens saved by compression
pub fn record_tokens_saved(saved: u64, processed: u64) {
    TOKENS_SAVED_COMPRESSION.inc_by(saved);
    TOKENS_PROCESSED.inc_by(processed);
}

/// Convenience function to update memory segments count
pub fn set_memory_segments(count: i64) {
    MEMORY_SEGMENTS.set(count);
}

/// Convenience function to record RLM feedback
pub fn record_rlm_feedback() {
    RLM_FEEDBACK_COUNT.inc();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn counter_accumulates_fractional_increments() {
        let counter = Counter::new("test_counter_total", "test counter");
        counter.inc();
        counter.inc_by(2.5);
        counter.inc_by(0.0);
        assert_eq!(counter.get(), 3.5);
    }

    #[test]
    fn counter_ignores_non_positive_and_non_finite_increments() {
        let counter = Counter::new("guarded_total", "guarded counter");
        counter.inc_by(2.0);
        counter.inc_by(-1.0);
        counter.inc_by(0.0);
        counter.inc_by(f64::NAN);
        counter.inc_by(f64::INFINITY);
        counter.inc_by(f64::NEG_INFINITY);
        assert_eq!(counter.get(), 2.0);
    }

    #[test]
    fn counter_keeps_every_increment_across_threads() {
        static COUNTER: LazyLock<Counter> =
            LazyLock::new(|| Counter::new("threaded_total", "threaded counter"));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..1_000 {
                        COUNTER.inc();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("counter thread");
        }
        assert_eq!(COUNTER.get(), 8_000.0);
    }

    #[test]
    fn int_counter_only_grows_and_gauge_moves_both_ways() {
        let counter = IntCounter::new("test_int_total", "int counter");
        counter.inc();
        counter.inc_by(4);
        assert_eq!(counter.get(), 5);

        let gauge = IntGauge::new("test_gauge", "gauge");
        gauge.set(3);
        gauge.inc();
        gauge.dec();
        gauge.dec();
        assert_eq!(gauge.get(), 2);
        gauge.set(-2);
        assert_eq!(gauge.get(), -2);
    }

    #[test]
    fn histogram_renders_cumulative_buckets_sum_and_count() {
        let histogram = Histogram::new("test_seconds", "test histogram", &[0.1, 1.0]);
        histogram.observe(0.05);
        histogram.observe(0.5);
        histogram.observe(2.0);

        let mut text = String::new();
        histogram.render(&mut text);
        assert!(
            text.contains("test_seconds_bucket{le=\"0.1\"} 1"),
            "{text}"
        );
        assert!(text.contains("test_seconds_bucket{le=\"1\"} 2"), "{text}");
        assert!(
            text.contains("test_seconds_bucket{le=\"+Inf\"} 3"),
            "{text}"
        );
        assert!(text.contains("test_seconds_sum 2.55"), "{text}");
        assert!(text.contains("test_seconds_count 3"), "{text}");
    }

    #[test]
    fn histogram_puts_nan_observations_in_the_last_bucket() {
        let histogram = Histogram::new("nan_seconds", "nan histogram", &[1.0]);
        histogram.observe(f64::NAN);
        assert_eq!(histogram.count(), 1);
        let mut text = String::new();
        histogram.render(&mut text);
        assert!(text.contains("nan_seconds_bucket{le=\"+Inf\"} 1"), "{text}");
        assert!(text.contains("nan_seconds_sum 0"), "{text}");
    }

    #[test]
    fn histogram_timer_records_elapsed_time_on_drop() {
        let histogram = Histogram::new("timer_seconds", "timer", &[1.0]);
        {
            let _timer = histogram.start_timer();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(histogram.count(), 1);
        assert!(histogram.sum() >= 0.015, "sum {}", histogram.sum());
    }

    #[test]
    fn gather_metrics_renders_every_family_in_text_format() {
        HTTP_REQUESTS_TOTAL.inc();
        ACTIVE_SSE_CONNECTIONS.set(2);
        TOOL_CALL_DURATION.observe(0.2);
        let text = gather_metrics();

        for (name, kind) in [
            ("http_requests_total", "counter"),
            ("http_request_duration_seconds", "histogram"),
            ("active_sse_connections", "gauge"),
            ("tool_calls_total", "counter"),
            ("tool_call_duration_seconds", "histogram"),
            ("tokens_consumed_total", "counter"),
            ("tokens_input_total", "counter"),
            ("tokens_output_total", "counter"),
            ("tokens_saved_compression_total", "counter"),
            ("tokens_processed_total", "counter"),
            ("memory_segments_total", "gauge"),
            ("rlm_feedback_total", "counter"),
        ] {
            assert!(
                text.contains(&format!("# HELP {name} ")),
                "missing HELP for {name}"
            );
            assert!(
                text.contains(&format!("# TYPE {name} {kind}")),
                "missing TYPE {kind} for {name}"
            );
        }
        assert!(text.contains("http_request_duration_seconds_bucket{le=\"+Inf\"} "));
        assert!(text.contains("http_request_duration_seconds_sum "));
        assert!(text.contains("http_request_duration_seconds_count "));
        assert!(text.contains("active_sse_connections 2"));
        // Every sample line is `<name> <value>`; comments are `# ...`.
        for line in text.lines() {
            if line.starts_with('#') {
                continue;
            }
            assert_eq!(
                line.split_whitespace().count(),
                2,
                "malformed sample line: {line}"
            );
        }
    }

    #[test]
    fn recording_helpers_update_their_families() {
        let input = TOKENS_INPUT.get();
        let output = TOKENS_OUTPUT.get();
        let consumed = TOKENS_CONSUMED.get();
        record_tokens(5, 7);
        assert_eq!(TOKENS_INPUT.get(), input + 5);
        assert_eq!(TOKENS_OUTPUT.get(), output + 7);
        assert_eq!(TOKENS_CONSUMED.get(), consumed + 12.0);

        let saved = TOKENS_SAVED_COMPRESSION.get();
        let processed = TOKENS_PROCESSED.get();
        record_tokens_saved(3, 9);
        assert_eq!(TOKENS_SAVED_COMPRESSION.get(), saved + 3);
        assert_eq!(TOKENS_PROCESSED.get(), processed + 9);

        set_memory_segments(42);
        assert_eq!(MEMORY_SEGMENTS.get(), 42);

        let feedback = RLM_FEEDBACK_COUNT.get();
        record_rlm_feedback();
        assert_eq!(RLM_FEEDBACK_COUNT.get(), feedback + 1);
    }
}
