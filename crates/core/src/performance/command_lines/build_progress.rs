//! Recognize package-manager status records, not arbitrary mentions of a build verb.
use regex::Regex;
use std::{borrow::Cow, sync::LazyLock};

pub(crate) fn records(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let end = text.find(['\r', '\n']).map_or(text.len(), |i| {
            i + if text[i..].starts_with("\r\n") { 2 } else { 1 }
        });
        let (record, rest) = text.split_at(end);
        text = rest;
        Some(record)
    })
}

pub(crate) fn plain(line: &str) -> Cow<'_, str> {
    static CSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    if line.contains('\x1b') {
        CSI.replace_all(line.trim(), "")
    } else {
        Cow::Borrowed(line.trim())
    }
}

pub(crate) fn kind(raw: &str) -> Option<(&'static str, &'static str)> {
    static CRATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w-]+ v[0-9]+\.").unwrap());
    static BAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(r"^(?:\[[#=\-> .█░▓]+\](?:\s*(?:\d|$))|[━╸─█░▓]{3,}\s+\d|",
            r"\([#⠂.]+\)\s+[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]\s+(?:reify|idealTree)\b|",
            r"[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏/|\\-](?:$|\s+(?i:resolving|fetching|installing|linking|reify|idealTree)\b))")).unwrap()
    });
    static YARN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\[\d+/\d+\] (Resolving|Fetching|Linking|Building) (packages|dependencies|fresh packages)\.\.\.$").unwrap()
    });
    let plain = plain(raw);
    let line = plain.trim();
    // Rust also prints a bare `|` in diagnostic gutters. A lone ASCII
    // spinner is only identifiable as a redraw (CR), not a regular log line.
    if matches!(line, "|" | "-" | "\\" | "/") && !raw.ends_with('\r') {
        return None;
    }
    if let Some((verb, rest)) = line.split_once(' ') {
        for action in [
            "Compiling",
            "Checking",
            "Downloaded",
            "Downloading",
            "Fresh",
            "Adding",
        ] {
            if verb == action && CRATE.is_match(rest.trim_start()) {
                return Some(("cargo", action));
            }
        }
        match (verb, rest) {
            ("Blocking", s) if s.trim_start().starts_with("waiting for file lock") => {
                return Some(("cargo", "Blocking"))
            }
            ("Updating", "crates.io index") => return Some(("cargo", "Updating")),
            ("Locking", s)
                if s.split_whitespace().next()?.parse::<usize>().is_ok()
                    && s.contains(" package") =>
            {
                return Some(("cargo", "Locking"))
            }
            ("Downloading", "crates ...") => return Some(("cargo", "Downloading")),
            ("Collecting", s) if !s.contains(' ') || s.contains(" (from ") => {
                return Some(("pip", "Collecting"))
            }
            _ => {}
        }
    }
    for action in ["Downloading", "Using cached"] {
        if let Some(rest) = line.strip_prefix(action).and_then(|s| s.strip_prefix(' ')) {
            if rest.starts_with("https://")
                || [".whl", ".tar.gz", ".zip"].iter().any(|s| rest.contains(s))
            {
                return Some(("pip", action));
            }
        }
    }
    if let Some(rest) = line.strip_prefix("npm http fetch ") {
        // npm also uses this channel to report failed requests. Keep those literal.
        let status = rest.split_whitespace().nth(1)?;
        if status
            .parse::<u16>()
            .is_ok_and(|code| (200..400).contains(&code))
        {
            return Some(("npm", "http fetch"));
        }
    }
    if line.starts_with("Progress: resolved ") && line.contains(", downloaded ") {
        return Some(("pnpm", "progress"));
    }
    if YARN.is_match(line) {
        return Some(("yarn", "progress"));
    }
    BAR.is_match(line)
        .then_some(("package manager", "progress"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bash_build_progress_recognizes_package_status_not_prose() {
        for row in [
            "Compiling thiserror v1.0.69",
            "Checking foo v0.2.3",
            "Downloading crates ...",
            "Downloading cfg-if v1.0.1",
            "Downloaded anyhow v1.0.1",
            "Fresh log v1.2.3",
            "Blocking waiting for file lock on build directory",
            "Updating crates.io index",
            "Locking 30 packages to latest compatible versions",
            "Adding libc v0.2.1",
        ] {
            assert_eq!(kind(row).unwrap().0, "cargo", "{row}");
        }
        for row in [
            "Collecting six>=1.2 (from wheel)",
            "  Downloading six-1.2.tar.gz (12 kB)",
            "  Using cached six-1.2-py3-none-any.whl.metadata",
        ] {
            assert_eq!(kind(row).unwrap().0, "pip", "{row}");
        }
        assert_eq!(
            kind("[2/4] Fetching packages..."),
            Some(("yarn", "progress"))
        );
        for row in [
            "warning: Compiling demo v1.0.0",
            "Downloading the full transcript",
            "Adding a regression test",
            "npm http fetch GET 503 https://example.test/",
        ] {
            assert_eq!(kind(row), None, "{row}");
        }
    }
}
