//! Bottom status bar formatting with configurable items, `|` separators, and
//! automatic two-line wrapping for long session names or background shell hints.
use std::sync::OnceLock;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusBarData {
    pub active_mode: String,
    pub model: String,
    pub effort: String,
    pub user_host: Option<String>,
    pub current_dir: String,
    pub git_branch: Option<String>,
    pub project_name: Option<String>,
    pub thread_name: Option<String>,
    pub context_usage: Option<String>,
    pub context_window: Option<u64>,
    pub cost: Option<String>,
    pub missing_workspace: bool,
    pub use_theme_colors: bool,
    pub items: Vec<String>,
}

/// Format token counts compactly: `21300` -> `21.3k`, `256000` -> `256k`, `1000000` -> `1m`.
pub fn format_tokens_short(count: u64) -> String {
    if count >= 1_000_000 {
        let value = count as f64 / 1_000_000.0;
        let formatted = format!("{value:.1}");
        let trimmed = formatted.strip_suffix(".0").unwrap_or(&formatted);
        format!("{trimmed}m")
    } else if count >= 1_000 {
        let value = count as f64 / 1_000.0;
        if count >= 100_000 && count % 1_000 == 0 {
            format!("{}k", count / 1_000)
        } else {
            let formatted = format!("{value:.1}");
            let trimmed = formatted.strip_suffix(".0").unwrap_or(&formatted);
            format!("{trimmed}k")
        }
    } else {
        count.to_string()
    }
}

/// Format context usage as `(21.3k/256k)`. Returns `None` if `window == 0`.
pub fn format_context_usage(used: u64, window: u64) -> Option<String> {
    if window == 0 {
        return None;
    }
    Some(format!(
        "({}/{})",
        format_tokens_short(used),
        format_tokens_short(window)
    ))
}

/// Format session USD cost as `$0.12`. Omitted when unavailable or zero.
pub fn format_cost(usd: f64) -> Option<String> {
    if !usd.is_finite() || usd <= 0.0 {
        return None;
    }
    if usd < 0.01 {
        Some(format!("${usd:.4}"))
    } else {
        Some(format!("${usd:.2}"))
    }
}

/// Resolve `user@host` (e.g. `dev@debian`), cached once per process.
pub fn current_user_host() -> Option<String> {
    static CACHED: OnceLock<Option<String>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let user = std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())?;
            let host = resolve_hostname()?;
            Some(format!("{user}@{host}"))
        })
        .clone()
}

fn resolve_hostname() -> Option<String> {
    if let Ok(host) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")) {
        let short = host.trim().split('.').next().unwrap_or("").trim();
        if !short.is_empty() {
            return Some(short.to_owned());
        }
    }
    #[cfg(unix)]
    if let Ok(text) = std::fs::read_to_string("/etc/hostname") {
        let short = text.trim().split('.').next().unwrap_or("").trim();
        if !short.is_empty() {
            return Some(short.to_owned());
        }
    }
    let mut cmd = std::process::Command::new("hostname");
    #[cfg(unix)]
    cmd.arg("-s");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let short = raw.trim().split('.').next().unwrap_or("").trim();
    (!short.is_empty()).then(|| short.to_owned())
}

fn clip_with_ellipsis(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "\u{2026}".to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > max_width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('\u{2026}');
    out
}

fn clip_plain(text: &str, max_width: usize) -> String {
    super::input::editor::clip_cells(text, max_width).to_owned()
}

impl StatusBarData {
    /// Recalculate `context_usage` from the latest model response's context tokens.
    pub fn update_context_usage(&mut self, used: u64) -> bool {
        let Some(window) = self.context_window.filter(|window| *window > 0) else {
            return false;
        };
        let next = format_context_usage(used, window);
        if self.context_usage == next {
            return false;
        }
        self.context_usage = next;
        true
    }

    fn effective_items(&self) -> Vec<&str> {
        if self.items.is_empty() {
            deepseek_code_core::services::statusline_setup::DEFAULT_ITEMS.to_vec()
        } else {
            self.items.iter().map(String::as_str).collect()
        }
    }

    /// Render the status bar into 1 or 2 lines fitted to `width`.
    ///
    /// - Segments are separated by ` | `.
    /// - `background_label` (e.g. `1 shell · ↓ to manage`) is placed at the end.
    /// - If the single-line representation fits within `width`, render a single
    ///   line; otherwise `thread-name` and subsequent items wrap onto the second
    ///   line.
    pub fn render_lines(
        &self,
        mode: &str,
        background_label: Option<&str>,
        extra_tail: Option<&str>,
        width: usize,
    ) -> Vec<String> {
        let items = self.effective_items();
        let has_model_with_reasoning = items.contains(&"model-with-reasoning");
        let has_current_dir = items.contains(&"current-dir");
        let mut line1: Vec<String> = Vec::new();
        let mut thread_name: Option<String> = None;
        let mut tail: Vec<String> = Vec::new();
        let mut after_thread = false;

        let mut index = 0;
        while index < items.len() {
            let item = items[index];
            match item {
                "mode" => {
                    if !self.active_mode.is_empty() {
                        push_group(&mut line1, &mut tail, after_thread, self.active_mode.clone());
                    }
                }
                "permission-mode" => {
                    let label = crate::terminal::style::status_mode(mode);
                    if !label.is_empty() {
                        push_group(&mut line1, &mut tail, after_thread, label.to_owned());
                    }
                }
                "model-with-reasoning" => {
                    if !self.model.is_empty() {
                        let value = if self.effort.is_empty() {
                            self.model.clone()
                        } else {
                            format!("{} [{}]", self.model, self.effort)
                        };
                        push_group(&mut line1, &mut tail, after_thread, value);
                    }
                }
                "model" => {
                    if !has_model_with_reasoning && !self.model.is_empty() {
                        push_group(&mut line1, &mut tail, after_thread, self.model.clone());
                    }
                }
                "reasoning" => {
                    if !has_model_with_reasoning && !self.effort.is_empty() {
                        push_group(&mut line1, &mut tail, after_thread, self.effort.clone());
                    }
                }
                "user-host" => {
                    if let Some(user_host) = self.user_host.as_deref().filter(|v| !v.is_empty()) {
                        push_group(&mut line1, &mut tail, after_thread, user_host.to_owned());
                    }
                }
                "current-dir" => {
                    let next_is_branch = items.get(index + 1).copied() == Some("git-branch");
                    let value = if self.missing_workspace {
                        if next_is_branch {
                            index += 1;
                        }
                        format!("{} [read-only (directory missing)]", self.current_dir)
                    } else if next_is_branch {
                        index += 1;
                        match self.git_branch.as_deref().filter(|b| !b.is_empty()) {
                            Some(branch) => format!("{} [{branch}]", self.current_dir),
                            None => self.current_dir.clone(),
                        }
                    } else {
                        self.current_dir.clone()
                    };
                    if !value.is_empty() {
                        push_group(&mut line1, &mut tail, after_thread, value);
                    }
                }
                "git-branch" => {
                    let value = if self.missing_workspace {
                        Some("read-only (directory missing)".to_owned())
                    } else {
                        self.git_branch
                            .as_deref()
                            .filter(|b| !b.is_empty())
                            .map(str::to_owned)
                    };
                    if let Some(value) = value {
                        push_group(&mut line1, &mut tail, after_thread, value);
                    }
                }
                "project-name" => {
                    if let Some(project) = self.project_name.as_deref().filter(|v| !v.is_empty()) {
                        let redundant_with_dir = has_current_dir
                            && std::path::Path::new(&self.current_dir)
                                .file_name()
                                .and_then(|name| name.to_str())
                                == Some(project);
                        if !redundant_with_dir {
                            push_group(&mut line1, &mut tail, after_thread, project.to_owned());
                        }
                    }
                }
                "session-name" | "thread-name" => {
                    after_thread = true;
                    thread_name = self
                        .thread_name
                        .as_deref()
                        .map(|t| t.replace(['\r', '\n'], " "))
                        .map(|t| t.trim().to_owned())
                        .filter(|t| !t.is_empty());
                }
                "context-usage" => {
                    after_thread = true;
                    if let Some(usage) = self.context_usage.as_deref().filter(|v| !v.is_empty()) {
                        tail.push(usage.to_owned());
                    }
                }
                "cost" => {
                    after_thread = true;
                    if let Some(cost) = self.cost.as_deref().filter(|v| !v.is_empty()) {
                        tail.push(cost.to_owned());
                    }
                }
                _ => {}
            }
            index += 1;
        }

        if let Some(extra) = extra_tail.filter(|v| !v.is_empty()) {
            tail.push(extra.to_owned());
        }

        let mut line2_parts: Vec<String> = Vec::new();
        if let Some(ref name) = thread_name {
            line2_parts.push(name.clone());
        }
        line2_parts.extend(tail.iter().cloned());
        if let Some(bg) = background_label.filter(|v| !v.is_empty()) {
            line2_parts.push(bg.to_owned());
        }

        if line2_parts.is_empty() {
            return vec![clip_plain(&line1.join(" | "), width)];
        }
        if line1.is_empty() {
            return vec![fit_line2(
                thread_name.as_deref(),
                background_label,
                &tail,
                width,
            )];
        }

        let first_joined = line1.join(" | ");
        let second_joined = line2_parts.join(" | ");
        if first_joined.width() + 3 + second_joined.width() <= width {
            return vec![format!("{first_joined} | {second_joined}")];
        }

        vec![
            clip_plain(&first_joined, width),
            fit_line2(thread_name.as_deref(), background_label, &tail, width),
        ]
    }

    /// Single-line unclipped rendering (used for previews and legacy string callers).
    pub fn render_single_line(&self, mode: &str) -> String {
        self.render_lines(mode, None, None, usize::MAX)
            .join(" | ")
    }
}

fn push_group(line1: &mut Vec<String>, tail: &mut Vec<String>, after_thread: bool, value: String) {
    if after_thread {
        tail.push(value);
    } else {
        line1.push(value);
    }
}

/// Fit line 2 (`thread_name | tail... | background_label`) into `width`,
/// shortening `thread_name` with `…` first so metrics and background hints stay visible.
fn fit_line2(
    thread_name: Option<&str>,
    background_label: Option<&str>,
    tail: &[String],
    width: usize,
) -> String {
    let mut suffix_parts: Vec<&str> = Vec::new();
    for part in tail {
        if !part.is_empty() {
            suffix_parts.push(part.as_str());
        }
    }
    if let Some(bg) = background_label.filter(|v| !v.is_empty()) {
        suffix_parts.push(bg);
    }
    let suffix = suffix_parts.join(" | ");
    match thread_name.filter(|v| !v.is_empty()) {
        None => clip_plain(&suffix, width),
        Some(name) if suffix.is_empty() => clip_with_ellipsis(name, width),
        Some(name) => {
            if name.width() + 3 + suffix.width() <= width {
                format!("{name} | {suffix}")
            } else {
                let room = width.saturating_sub(3 + suffix.width());
                if room < 4 {
                    clip_plain(&suffix, width)
                } else {
                    format!("{} | {suffix}", clip_with_ellipsis(name, room))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StatusBarData {
        StatusBarData {
            active_mode: String::new(),
            model: "deepseek-v4.1-flash".into(),
            effort: "default".into(),
            user_host: Some("dev@debian".into()),
            current_dir: "/Users/ping".into(),
            git_branch: Some("main".into()),
            project_name: Some("deepseek-code".into()),
            thread_name: Some("CLI session".into()),
            context_usage: Some("70.2K/512K (14%)".into()),
            context_window: Some(512_000),
            cost: Some("$0.12".into()),
            missing_workspace: false,
            use_theme_colors: true,
            items: deepseek_code_core::services::statusline_setup::DEFAULT_ITEMS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }

    #[test]
    fn default_status_bar_uses_pipe_separator_and_hides_user_host_by_default() {
        let data = sample();
        let lines = data.render_lines("bypass", None, None, 200);
        assert_eq!(
            lines,
            vec!["bypass | deepseek-v4.1-flash [default] | /Users/ping [main] | CLI session | 70.2K/512K (14%) | $0.12"]
        );
    }

    #[test]
    fn mode_renders_first_and_can_be_disabled_via_statusline_items() {
        let mut data = sample();
        data.active_mode = "code".into();
        let lines = data.render_lines("bypass", None, None, 200);
        assert!(
            lines[0].starts_with("code | bypass | "),
            "mode should be first in status bar: {:?}",
            lines
        );

        data.items.retain(|item| item != "mode");
        let hidden = data.render_lines("bypass", None, None, 200);
        assert!(
            hidden[0].starts_with("bypass | "),
            "removing mode from items should hide it: {:?}",
            hidden
        );
    }

    #[test]
    fn cost_is_omitted_when_absent_or_zero() {
        assert_eq!(format_cost(0.0), None);
        assert_eq!(format_cost(-1.0), None);
        assert_eq!(format_cost(0.12), Some("$0.12".into()));
        assert_eq!(format_cost(0.0025), Some("$0.0025".into()));

        let mut data = sample();
        data.cost = None;
        let lines = data.render_lines("bypass", None, None, 200);
        assert_eq!(
            lines,
            vec!["bypass | deepseek-v4.1-flash [default] | /Users/ping [main] | CLI session | 70.2K/512K (14%)"]
        );
    }

    #[test]
    fn long_session_name_wraps_to_second_line() {
        let mut data = sample();
        data.thread_name = Some("A very long session name that will not fit on line one".into());
        let lines = data.render_lines("bypass", None, None, 100);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            "bypass | deepseek-v4.1-flash [default] | /Users/ping [main]"
        );
        assert_eq!(
            lines[1],
            "A very long session name that will not fit on line one | 70.2K/512K (14%) | $0.12"
        );
    }

    #[test]
    fn background_shell_label_appends_at_end_and_keeps_single_line_when_fitting() {
        let mut data = sample();
        data.current_dir = r"D:\".into();
        data.git_branch = None;
        data.thread_name = Some("D盘可删除文件".into());
        data.context_usage = Some("(26.5k/1m)".into());
        data.cost = Some("$0.02".into());
        let single = data.render_lines("bypass", Some("1 shell · ↓ to manage"), None, 120);
        assert_eq!(
            single,
            vec![r"bypass | deepseek-v4.1-flash [default] | D:\ | D盘可删除文件 | (26.5k/1m) | $0.02 | 1 shell · ↓ to manage"]
        );

        let mut wide = sample();
        wide.effort = "max".into();
        wide.current_dir = r"D:\code\project\project-harven\deepseek-code-build-speed".into();
        wide.thread_name = Some("# dcl 编译与链接优化".into());
        let wrapped = wide.render_lines("auto", Some("1 shell · ↓ to manage"), None, 120);
        assert_eq!(wrapped.len(), 2);
        assert_eq!(
            wrapped[0],
            r"auto | deepseek-v4.1-flash [max] | D:\code\project\project-harven\deepseek-code-build-speed [main]"
        );
        assert_eq!(
            wrapped[1],
            "# dcl 编译与链接优化 | 70.2K/512K (14%) | $0.12 | 1 shell · ↓ to manage"
        );
    }

    #[test]
    fn user_host_displays_before_workdir_when_enabled() {
        let mut data = sample();
        data.items = vec![
            "permission-mode".into(),
            "model-with-reasoning".into(),
            "user-host".into(),
            "current-dir".into(),
            "git-branch".into(),
            "session-name".into(),
        ];
        let lines = data.render_lines("bypass", None, None, 200);
        assert_eq!(
            lines,
            vec!["bypass | deepseek-v4.1-flash [default] | dev@debian | /Users/ping [main] | CLI session"]
        );
    }

    #[test]
    fn enabling_all_items_deduplicates_model_reasoning_and_redundant_project_name() {
        let mut data = sample();
        data.current_dir = "/Users/ping".into();
        data.project_name = Some("ping".into());
        data.items = deepseek_code_core::services::statusline_setup::ALL_ITEMS
            .iter()
            .map(|(id, _)| (*id).to_owned())
            .collect();
        let lines = data.render_lines("bypass", None, None, 240);
        assert_eq!(
            lines,
            vec!["bypass | deepseek-v4.1-flash [default] | dev@debian | /Users/ping [main] | CLI session | 70.2K/512K (14%) | $0.12"]
        );
    }

    #[test]
    fn context_usage_formatting_matches_expected_compact_style() {
        assert_eq!(
            format_context_usage(21_300, 256_000),
            Some("(21.3k/256k)".into())
        );
        assert_eq!(
            format_context_usage(70_200, 512_000),
            Some("(70.2k/512k)".into())
        );
        assert_eq!(
            format_context_usage(0, 1_000_000),
            Some("(0/1m)".into())
        );
        assert_eq!(
            format_context_usage(47_900, 258_000),
            Some("(47.9k/258k)".into())
        );
        assert_eq!(format_context_usage(100, 0), None);
    }

    #[test]
    fn update_context_usage_recalculates_for_each_response() {
        let mut data = StatusBarData {
            model: "gpt-6.2-astra".into(),
            context_window: Some(258_000),
            context_usage: format_context_usage(12_000, 258_000),
            ..Default::default()
        };
        assert_eq!(data.context_usage.as_deref(), Some("(12k/258k)"));
        assert!(data.update_context_usage(47_900));
        assert_eq!(data.context_usage.as_deref(), Some("(47.9k/258k)"));
        // Same rendered value reports unchanged.
        assert!(!data.update_context_usage(47_900));
        // Subsequent response updates immediately.
        assert!(data.update_context_usage(91_400));
        assert_eq!(data.context_usage.as_deref(), Some("(91.4k/258k)"));

        // Without a known window, updates are ignored.
        let mut without_window = StatusBarData::default();
        assert!(!without_window.update_context_usage(47_900));
        assert_eq!(without_window.context_usage, None);
    }
}
