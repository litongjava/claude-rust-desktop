//! Detects a foreground shell command that waits with `sleep` instead of
//! ending the turn for a managed task notification.
//!
//! The check is deliberately narrow: only a wait that opens the command (after
//! environment assignments) or sits in a leading shell loop counts. A `sleep`
//! used as a test name, argument, quoted text or later pipeline stage is not a
//! wait poll and never matches.

/// The leading wait a foreground command would spend inside `Bash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    Sleep,
    StartSleep,
    Timeout,
    Ping,
}

impl Wait {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Sleep => "sleep",
            Self::StartSleep => "Start-Sleep",
            Self::Timeout => "timeout /t",
            Self::Ping => "ping loopback",
        }
    }
}

/// A command word that starts a shell command, with the text after it.
struct CommandWord<'a> {
    word: &'a str,
    rest: &'a str,
}

/// The wait that opens `command`, if any.
pub(crate) fn foreground_wait(command: &str) -> Option<Wait> {
    let words = command_words(command);
    let first = words
        .iter()
        .find(|word| !is_assignment(word.word) && !is_prefix_keyword(word.word))?;
    if matches!(
        first.word.to_ascii_lowercase().as_str(),
        "while" | "until" | "for" | "foreach" | "do"
    ) {
        return words.iter().find_map(wait_at);
    }
    wait_at(first)
}

fn wait_at(word: &CommandWord<'_>) -> Option<Wait> {
    match word.word.to_ascii_lowercase().as_str() {
        "sleep" if duration_at_start(word.rest) => Some(Wait::Sleep),
        "start-sleep" if start_sleep_duration(word.rest) => Some(Wait::StartSleep),
        "timeout" if timeout_seconds(word.rest) => Some(Wait::Timeout),
        "ping" if ping_loopback(word.rest) => Some(Wait::Ping),
        _ => None,
    }
}

/// The first argument is a duration literal, as in `sleep 60` or `sleep 0.5`.
fn duration_at_start(rest: &str) -> bool {
    rest.split_whitespace()
        .next()
        .is_some_and(|token| starts_with_digit(token))
}

/// `Start-Sleep -Seconds 30`, `Start-Sleep -Milliseconds 500` or `Start-Sleep 30`.
fn start_sleep_duration(rest: &str) -> bool {
    let mut tokens = rest.split_whitespace();
    while let Some(token) = tokens.next() {
        let lowered = token.to_ascii_lowercase();
        if matches!(
            lowered.as_str(),
            "-seconds" | "-s" | "-milliseconds" | "-ms"
        ) {
            return tokens.next().is_some_and(starts_with_digit);
        }
        if starts_with_digit(token) {
            return true;
        }
        // A value-less flag belongs to Start-Sleep and cannot start a duration.
        if !lowered.starts_with('-') {
            return false;
        }
    }
    false
}

/// `timeout /t 30` (cmd.exe), where `/t` is followed by a delay.
fn timeout_seconds(rest: &str) -> bool {
    let mut tokens = rest.split_whitespace();
    while let Some(token) = tokens.next() {
        if token.eq_ignore_ascii_case("/t") {
            return tokens.next().is_some_and(starts_with_digit);
        }
    }
    false
}

/// `ping -n 5 127.0.0.1`, `ping -c 3 localhost`: a counted wait on loopback.
fn ping_loopback(rest: &str) -> bool {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    let counted = tokens.windows(2).any(|pair| {
        matches!(pair[0].to_ascii_lowercase().as_str(), "-n" | "-c")
            && starts_with_digit(pair[1])
    });
    counted
        && tokens.iter().any(|token| {
            let host = token.trim_matches(|ch| matches!(ch, '[' | ']'));
            host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "::1"
                || host.starts_with("127.")
        })
}

fn starts_with_digit(token: &str) -> bool {
    token.starts_with(|ch: char| ch.is_ascii_digit())
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

/// A wrapper that keeps the next word at command position.
fn is_prefix_keyword(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "env" | "exec" | "command" | "time" | "sudo" | "export" | "do" | "then" | "else"
    )
}

/// Every word that starts a shell command. Quoted text and arguments are
/// skipped, so `grep sleep`, `echo "sleep 60"` and `cargo test sleep` yield no
/// command-position `sleep`.
fn command_words(command: &str) -> Vec<CommandWord<'_>> {
    let bytes = command.as_bytes();
    let mut words = Vec::new();
    let mut i = 0;
    let mut at_command = true;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' => i += 1,
            b'\n' => {
                at_command = true;
                i += 1;
            }
            b';' | b'&' | b'|' => {
                at_command = true;
                if bytes[i] != b';' && bytes.get(i + 1) == Some(&bytes[i]) {
                    i += 1;
                }
                i += 1;
            }
            b'(' | b'{' => {
                at_command = true;
                i += 1;
            }
            b')' | b'}' => i += 1,
            b'<' | b'>' => {
                // Redirection is not a new command.
                at_command = false;
                i += 1;
            }
            _ if at_command => {
                let end = scan_word(bytes, i);
                let word = &command[i..end];
                words.push(CommandWord {
                    word,
                    rest: &command[end..],
                });
                i = end;
                at_command = is_assignment(word) || is_prefix_keyword(word);
            }
            _ => i = scan_word(bytes, i).max(i + 1),
        }
    }
    words
}

/// The byte after one shell word, honoring quotes and backslash escapes.
fn scan_word(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    let mut quote = 0u8;
    while i < bytes.len() {
        let byte = bytes[i];
        if quote == 0 {
            match byte {
                b'\'' | b'"' => {
                    quote = byte;
                    i += 1;
                }
                b'\\' => i = (i + 2).min(bytes.len()),
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'{' | b'}'
                | b'<' | b'>' => break,
                _ => i += 1,
            }
        } else if byte == quote {
            quote = 0;
            i += 1;
        } else if byte == b'\\' && quote == b'"' {
            i = (i + 2).min(bytes.len());
        } else {
            i += 1;
        }
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_waits_are_detected() {
        for (command, wait) in [
            ("sleep 60", Wait::Sleep),
            ("  sleep 90; tail stdout.log", Wait::Sleep),
            ("sleep 30 && grep -m1 done stdout.log", Wait::Sleep),
            ("FOO=1 sleep 2", Wait::Sleep),
            ("env FOO=1 sleep 2", Wait::Sleep),
            ("sleep 0.5", Wait::Sleep),
            ("(sleep 60; tail log)", Wait::Sleep),
            ("Start-Sleep -Seconds 30", Wait::StartSleep),
            ("start-sleep 5", Wait::StartSleep),
            ("Start-Sleep -Milliseconds 500", Wait::StartSleep),
            ("timeout /t 30", Wait::Timeout),
            ("timeout /T 30 /nobreak >nul", Wait::Timeout),
            ("ping -n 5 127.0.0.1", Wait::Ping),
            ("ping -c 3 localhost", Wait::Ping),
            ("ping -n 2 ::1", Wait::Ping),
        ] {
            assert_eq!(foreground_wait(command), Some(wait), "{command}");
        }
    }

    #[test]
    fn leading_loops_with_a_sleep_are_detected() {
        for command in [
            "while true; do tail stdout.log; sleep 5; done",
            "until test -f done; do sleep 1; done",
            "for i in 1 2 3; do curl -s localhost; sleep 1; done",
            "while ($true) { Start-Sleep -Seconds 5; Get-Content log }",
            "while [ ! -f done ]; do sleep 2 && grep -q OK log; done",
        ] {
            assert!(
                matches!(foreground_wait(command), Some(Wait::Sleep | Wait::StartSleep)),
                "{command}"
            );
        }
    }

    #[test]
    fn sleep_as_an_argument_or_text_is_not_a_wait() {
        for command in [
            "cargo test sleep",
            "grep sleep mod.rs",
            "rg \"sleep 5\" src",
            "echo \"sleep 60\"",
            "echo sleep",
            "git commit -m \"wait sleep 60 before retry\"",
            "printf 'sleep 5\\n'",
            "tail -n 30 stdout.log | grep FAIL",
            "sleeping 5",
            "timeout 5 cargo test",
            "ping -c 3 example.com",
            "sleep() { :; }; sleep 60",
            "echo hi; sleep 60",
            "python -c \"import time; time.sleep(5)\"",
            "while read line; do echo \"$line\"; done < log",
        ] {
            assert_eq!(foreground_wait(command), None, "{command}");
        }
    }
}
