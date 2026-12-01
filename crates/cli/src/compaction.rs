use crate::{args::Cli, config};
use anyhow::Result;
use deepseek_code_core::{
    cache::FileCache,
    native_engine::provider_manager::ProviderManager,
    runtime::{self, RuntimePaths, SessionStore},
    services::compaction::{completion_notice, CompactionResult},
};
use std::sync::Arc;
use tokio::sync::Mutex;
use unicode_width::UnicodeWidthStr;

pub async fn run(cli: &Cli, paths: &RuntimePaths, id: &str, instructions: &str) -> Result<()> {
    let db = paths.open_database()?;
    let store = SessionStore::new(db.clone());
    let session = store.resume(id)?;
    let workspace = store.workspace(id, &paths.data_dir.join("data/workspaces"))?;
    let context = crate::services::context(paths)?;
    let selected = config::select(
        cli,
        paths,
        session.model.as_deref(),
        session.provider.as_deref(),
    )?;
    deepseek_code_core::config::OrchestrationConfig::init_global()?;
    let manager = ProviderManager::in_memory(
        selected.providers,
        paths.layout().config_file("providers.json"),
    );
    let engine = runtime::create_engine(
        paths,
        db.clone(),
        Arc::new(Mutex::new(manager)),
        runtime::default_permissions(),
        Arc::new(FileCache::new()),
    );
    tokio::select! {
        result = crate::hook_progress::during(id, true, deepseek_code_core::services::compaction::compact_with_hooks(&engine, &context, &workspace, id, &selected.provider_id, &selected.model, instructions, "manual")) => crate::services::print(&result?),
        _ = crate::signals::interrupted() => anyhow::bail!("Compaction interrupted; check /history for a completed summary. Original transcript retained"),
    }
}

/// Persist notices for detached workers so an attaching frontend can replay them.
pub(crate) fn notice(message: &str) {
    let event = serde_json::json!({"type":"notice", "message":message});
    if !matches!(
        deepseek_code_core::services::session_worker::emit_event(&event),
        Ok(true)
    ) {
        eprintln!("{message}");
    }
}

/// Completion details shared by the manual, automatic, overflow-retry and
/// print entries: the count, the context estimate, the summary path on its own
/// line, and an export failure.
pub(crate) fn completion_details(report: &CompactionResult) -> Vec<String> {
    completion_notice(
        report.summarized_messages,
        report.context_tokens_before,
        report.context_tokens_after,
        report.summary_tokens,
        report.duration_ms,
        report.summary_path.as_deref(),
        report.export_error.as_deref(),
    )
}

/// One-line-per-detail report for entries without their own layout.
pub(crate) fn completion_report(report: &CompactionResult) -> String {
    completion_details(report).join("\n")
}

/// ` Conversation compacted ` centred in `─` across `width` display columns.
pub(crate) fn rule_line(width: usize) -> String {
    const LABEL: &str = " Conversation compacted ";
    let label = UnicodeWidthStr::width(LABEL);
    let width = width.max(label);
    let left = (width - label) / 2;
    let right = width - label - left;
    format!("{}{LABEL}{}", "─".repeat(left), "─".repeat(right))
}

/// Terminal columns for local output. `print_recorded` wraps at one column
/// less than the terminal width, so callers use `rule_width`.
pub(crate) fn terminal_width() -> usize {
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        let (columns, _) = crate::terminal::size();
        if columns > 0 {
            return columns as usize;
        }
    }
    100
}

/// The rule width that fits the printable area used by `print_recorded`. The
/// 100-column fallback has no wrapping recorder, so it is used in full.
pub(crate) fn rule_width() -> usize {
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        terminal_width().saturating_sub(1).max(1)
    } else {
        terminal_width()
    }
}

/// `/compact` output: the rule, the first notice line under `⎿`, the remaining
/// notice lines, then the full summary after one blank line.
pub(crate) fn compact_output(report: &CompactionResult, width: usize) -> String {
    let notice = completion_details(report);
    let mut lines = vec![rule_line(width)];
    if let Some((first, rest)) = notice.split_first() {
        lines.push(format!("  \u{23bf}  {first}"));
        lines.extend(rest.iter().map(|line| format!("     {line}")));
    }
    if let Some(summary) = report
        .summary
        .as_deref()
        .map(str::trim_end)
        .filter(|s| !s.is_empty())
    {
        lines.push(String::new());
        lines.push(summary.to_owned());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use deepseek_code_core::services::compaction::CompactionResult;

    fn report(path: Option<&str>, error: Option<&str>) -> CompactionResult {
        CompactionResult {
            message_id: "message".into(),
            summarized_messages: 2,
            warnings: Vec::new(),
            summary_path: path.map(str::to_owned),
            export_error: error.map(str::to_owned),
            context_tokens_before: Some(298_400),
            context_tokens_after: Some(15_900),
            summary_tokens: Some(2_100),
            summary: Some("## Summary\nDetails".into()),
            duration_ms: 65_000,
        }
    }

    #[test]
    fn completion_details_use_the_shared_notice() {
        let lines = super::completion_details(&report(Some("/tmp/a b/2026.md"), None));
        assert_eq!(
            lines,
            [
                "The original transcript remains in /history.",
                "2 messages summarized;  context 298.4k → ~15.9k (2.1k summary) · took 1m 5s",
                "Summary saved to:",
                "/tmp/a b/2026.md",
            ]
        );
        assert_eq!(
            super::completion_report(&report(Some("/tmp/a b/2026.md"), None)),
            lines.join("\n")
        );
        let failed = super::completion_details(&report(None, Some("read-only")));
        assert_eq!(failed.last().unwrap(), "Summary export failed: read-only");
    }

    #[test]
    fn rule_line_centres_the_label_in_the_requested_width() {
        assert_eq!(
            super::rule_line(40),
            format!("{} Conversation compacted {}", "─".repeat(8), "─".repeat(8))
        );
        assert_eq!(
            super::rule_line(100),
            format!(
                "{} Conversation compacted {}",
                "─".repeat(38),
                "─".repeat(38)
            )
        );
    }

    #[test]
    fn compact_output_orders_rule_notice_path_blank_line_and_summary() {
        let output = super::compact_output(&report(Some("/tmp/a b/2026.md"), None), 40);
        assert_eq!(
            output.lines().collect::<Vec<_>>(),
            [
                super::rule_line(40).as_str(),
                "  \u{23bf}  The original transcript remains in /history.",
                "     2 messages summarized;  context 298.4k → ~15.9k (2.1k summary) · took 1m 5s",
                "     Summary saved to:",
                "     /tmp/a b/2026.md",
                "",
                "## Summary",
                "Details",
            ]
        );
    }

    #[test]
    fn compaction_notices_are_retained_in_the_worker_event_log() {
        use deepseek_code_core::services::session_worker::set_event_sink;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.jsonl");
        std::fs::write(&path, "").unwrap();
        set_event_sink(Some(path.clone()));
        super::notice("Auto-compacting conversation");
        super::notice("Hook: expected failure");
        set_event_sink(None);
        let events: Vec<serde_json::Value> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["type"], "notice");
        assert_eq!(events[0]["message"], "Auto-compacting conversation");
        assert_eq!(events[1]["message"], "Hook: expected failure");
    }
}
