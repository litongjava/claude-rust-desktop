//! Facts about source output missing from the model's retained preview.
use crate::performance::command_lines::{Line, Lines, MAX_NOTABLE};
use crate::performance::command_output::{shown_extent, ByteLines, ReplacementWidths};
use std::{fmt::Write as _, ops::Range};

use crate::performance::command_lines::build_progress::{kind, plain, records};
pub(super) type SourceSpans = Vec<(Range<usize>, usize)>;

/// Fold before either byte cut. Only verbatim pieces have source coordinates;
/// notices must not count as visible bytes or shift the omitted-line index.
pub(super) fn build_body(text: &str, budget: usize) -> (String, SourceSpans) {
    let mut folded = String::new();
    let mut source = SourceSpans::new();
    let mut important = Vec::new();
    let mut rows = records(text).map(|row| (row, kind(row))).peekable();
    let mut diagnostic = false;
    while let Some((row, progress)) = rows.next() {
        if let Some((tool, verb)) = progress {
            let mut count = 1;
            while rows.next_if(|(_, next)| *next == progress).is_some() {
                count += 1;
            }
            let plural = if count == 1 { "line" } else { "lines" };
            let _ = writeln!(
                folded,
                "[... {count} {tool} \"{verb}\" {plural} omitted ...]"
            );
            diagnostic = false;
            continue;
        }
        let offset = row.as_ptr() as usize - text.as_ptr() as usize;
        let start = folded.len();
        if let Some((previous, _)) = source.last_mut().filter(|(r, _)| r.end == offset) {
            previous.end += row.len();
        } else {
            source.push((offset..offset + row.len(), start));
        }
        folded.push_str(row);
        let line = plain(row);
        let line = line.trim();
        diagnostic = line.starts_with("warning:")
            || line.starts_with("error:")
            || line.starts_with("error[")
            || line.starts_with("warning[")
            || line.starts_with("npm ERR!")
            || line.starts_with("npm error")
            || line == "failures:"
            || line.contains("panicked at")
            || line.starts_with("assertion `")
            || diagnostic
                && !line.is_empty()
                && (row.starts_with(char::is_whitespace) || line.contains(" |"));
        let status = line.starts_with("test result:")
            || line.starts_with("running ")
                && (line.ends_with(" tests") || line.ends_with(" test"))
            || line.contains("FAILED")
            || line.contains("panicked at")
            || line == "failures:";
        if status || diagnostic {
            important.push((status, start..folded.len()));
        }
    }
    if folded.len() <= budget {
        return (folded, source);
    }

    // Reserve at most half for literal results and diagnostics; always keep both edges.
    const GAP: &str = "\n[...]\n";
    let mut reserved = 0;
    let mut kept = Vec::new();
    for priority in [true, false] {
        for (_, range) in important.iter().filter(|(status, _)| *status == priority) {
            let cost = range.len() + GAP.len();
            if reserved + cost <= budget / 2 {
                reserved += cost;
                kept.push(range.clone());
            }
        }
    }
    let (_, edges) = crate::performance::preview_with_ranges(&folded, budget - reserved);
    kept.extend([edges.head, edges.tail]);
    kept.sort_unstable_by_key(|r| r.start);
    let mut view = String::new();
    let mut spans = SourceSpans::new();
    let mut end = 0;
    for range in kept {
        let start = range.start.max(end);
        if start >= range.end {
            continue;
        }
        if start > end {
            view.push_str(GAP);
        }
        let first = source.partition_point(|(r, at)| at + r.len() <= start);
        for (r, at) in source[first..].iter().take_while(|(_, at)| *at < range.end) {
            let from = start.max(*at);
            let to = range.end.min(at + r.len());
            spans.push((
                r.start + (from - at)..r.start + (to - at),
                view.len() + (from - start),
            ));
        }
        view.push_str(&folded[start..range.end]);
        end = range.end;
    }
    (view, spans)
}

#[derive(Default)]
pub(super) struct Stream<'a> {
    pub text: &'a str,
    pub bytes: Option<usize>,
    pub window_bytes: Option<usize>,
    pub lines: Option<usize>,
    pub source_ranges: Option<Vec<Range<usize>>>,
    pub first_lines: Vec<usize>,
    pub widths: ReplacementWidths,
    pub visible: Vec<Range<usize>>,
    pub page_continuation: bool,
    pub relative: bool,
    pub excerpts: Option<Lines>,
}

pub(super) fn summarize(
    streams: &[(&str, Stream<'_>); 2],
    duration_ms: Option<u64>,
    preview: &str,
    build: bool,
) -> String {
    let mut summary = String::new();
    let mut notable: Vec<(&str, &str, Line)> = Vec::new();
    for (name, stream) in streams {
        let all = [0..stream.text.len()];
        let source = stream.source_ranges.as_deref().unwrap_or(&all);
        let origins = if stream.first_lines.len() == source.len() {
            stream.first_lines.clone()
        } else {
            source
                .iter()
                .map(|r| {
                    if r.start == 0 {
                        0
                    } else {
                        stream.lines.unwrap_or(0).saturating_sub(
                            ByteLines::measure(&stream.text.as_bytes()[r.start..]).lines(),
                        )
                    }
                })
                .collect()
        };
        let shown = shown_extent(
            stream.text,
            source,
            &origins,
            &stream.visible,
            &stream.widths,
        );
        let total = stream
            .bytes
            .or(stream.window_bytes)
            .unwrap_or_else(|| stream.widths.raw_bytes(source.iter().map(Range::len).sum()));
        let omitted = total.saturating_sub(shown.source_bytes());
        if omitted == 0 {
            continue;
        }
        let _ = write!(summary, "\n{name}: {omitted} bytes");
        if let Some(lines) = stream.lines {
            let n = lines.saturating_sub(shown.lines);
            let _ = write!(summary, ", {n} whole line{}", if n == 1 { "" } else { "s" });
        }

        // Captured markers can survive a tool-level cut. Also scan retained
        // source lines, skipping visible ones before spending the marker cap.
        let mut missing = Lines::default();
        let visible_text = |text: &str| {
            let quoted = serde_json::to_string(text).expect("string");
            preview.contains(text)
                || preview.contains(&quoted[1..quoted.len() - 1])
                || streams
                    .iter()
                    .any(|(_, s)| s.visible.iter().any(|r| s.text[r.clone()].contains(text)))
        };
        if let Some(saved) = &stream.excerpts {
            if build {
                for line in &saved.test_results {
                    if !visible_text(&line.text)
                        && !missing.notable.iter().any(|l| l.text == line.text)
                    {
                        missing.notable.push(line.clone());
                        if missing.notable.len() == MAX_NOTABLE {
                            break;
                        }
                    }
                }
            }
            for line in &saved.notable {
                if !visible_text(&line.text) {
                    missing.observe(line.number, &line.text);
                }
            }
        }
        for (range, origin) in source.iter().zip(origins) {
            let mut offset = range.start;
            for (i, line) in stream.text[range.clone()].split_inclusive('\n').enumerate() {
                if missing.notable.len() == MAX_NOTABLE {
                    break;
                }
                let end = offset + line.len();
                if !stream
                    .visible
                    .iter()
                    .any(|r| r.start <= offset && end <= r.end)
                {
                    missing.observe_if(origin + i + 1, line, |quote| !visible_text(quote));
                }
                offset = end;
            }
        }
        let scope = if stream.page_continuation {
            "page "
        } else if stream.relative {
            "result "
        } else {
            ""
        };
        for line in missing.notable {
            if notable.len() < MAX_NOTABLE
                && !notable.iter().any(|(_, _, other)| other.text == line.text)
            {
                notable.push((*name, scope, line));
            }
        }
    }
    for (name, scope, line) in notable {
        let _ = write!(
            summary,
            "\n{name} {scope}L{} | {}",
            line.number,
            serde_json::to_string(&line.text).expect("string")
        );
    }
    if !summary.is_empty() {
        summary.insert_str(0, "Omitted output:");
    }
    if let Some(ms) = duration_ms.filter(|ms| *ms >= 10_000) {
        if !summary.is_empty() {
            summary.push('\n');
        }
        let _ = write!(summary, "Elapsed: {ms} ms");
    }
    summary
}
