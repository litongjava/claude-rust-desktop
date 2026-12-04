//! Reference strings and SGR rows captured from 0df5fabd at 100 columns.
use super::super::{change_view, presentation, tool_view};
use super::Scrollback;
use deepseek_code_core::services::session_messages::PeerNotice;
use serde_json::{json, Value};

fn cases() -> Vec<(&'static str, usize, Value, Value)> {
    vec![
        (
            "TodoWrite",
            35,
            json!({"todos":[{"content":"item one","status":"pending"},{"content":"item two","status":"in_progress"}]}),
            json!({"message":"Saved todos"}),
        ),
        (
            "Edit",
            50,
            json!({"file_path":"src/lib.rs"}),
            json!({"success":true,"file_change":{"verified":true,"version":1,"path":"src/lib.rs","added":1,"removed":0,"rows":[{"kind":"added","new_line":1,"text":"new line"}]}}),
        ),
        (
            "Python",
            72,
            json!({"description":"验证","code":"print(1)\nprint(2)"}),
            json!({"stdout":"one\ntwo\nthree\nfour\nfive\nsix"}),
        ),
        (
            "Bash",
            80,
            json!({"command":"set -eu\ndcl --version","run_in_background":true}),
            json!({"status":"running","task_id":"26000000-0000-4000-8000-000000000001"}),
        ),
        (
            "SendMessage",
            88,
            json!({"operation":"send","to":"分层系统提示词","content":"first line\nlast line"}),
            json!({"recipient_name":"Agent: 分层系统提示词","state":"queued","message":{"content":"first line\nlast line"}}),
        ),
        (
            "Read",
            102,
            json!({"file_path":"src/memory.rs"}),
            json!({"content":"one\ntwo\nthree\nfour\nfive\nsix"}),
        ),
    ]
}

#[test]
fn presentation_matrix_matches_main_and_the_opt_in_transcript() {
    let main: Value = serde_json::from_str(include_str!("presentation-main.json")).unwrap();
    for compact in [false, true] {
        for e_ink in [false, true] {
            let _settings = presentation::scoped(e_ink, compact);
            for (name, number, input, receipt) in cases() {
                let output = receipt.to_string();
                let short = tool_view::numbered(
                    tool_view::finished(name, &input, &output, false, None, None),
                    Some(number),
                );
                let full = tool_view::numbered(
                    tool_view::expanded_block(name, &input, &output, false, None, None),
                    Some(number),
                );
                // Live verified edits are dispatched through the change renderer.
                let (short, full) = if !compact && name == "Edit" {
                    let mut diff = tool_view::numbered(
                        change_view::change(&output, false).unwrap(),
                        Some(number),
                    );
                    let short = change_view::collapsed_change(&diff);
                    diff.push(change_view::muted(tool_view::COLLAPSE_HINT));
                    (short, diff)
                } else {
                    (short, full)
                };
                let closed = change_view::plain(&short);
                let opened = change_view::plain(&full);
                if !compact {
                    assert_eq!(closed, main[name]["short"].as_str().unwrap(), "{name}");
                    assert_eq!(opened, main[name]["full"].as_str().unwrap(), "{name}");
                } else if name == "SendMessage" {
                    assert_eq!(
                        closed,
                        "● #88 SendMessage(分层系统提示词,queued)\n  ⎿  first line\n     last line"
                    );
                    assert_eq!(opened, closed);
                } else {
                    assert_eq!(short.len(), 1, "{closed}");
                    let (header, hint) = if name == "Read" {
                        ("● #102 Read(src/memory.rs)", "preview")
                    } else {
                        (
                            main[name]["short"]
                                .as_str()
                                .unwrap()
                                .lines()
                                .next()
                                .unwrap()
                                .trim_end_matches(" (click to expand)"),
                            "expand",
                        )
                    };
                    assert_eq!(closed, format!("{header} (click to {hint})"));
                    match name {
                        "Python" => {
                            assert!(opened.starts_with(
                                "● #72 Python(验证 | print(1)\nprint(2))\n  ────────────────────────────────────────\n  ⎿  one"
                            ))
                        }
                        "Read" => {
                            assert!(opened.starts_with(
                                "● #102 Read(src/memory.rs)\n  ────────────────────────────────────────\n  ⎿  one"
                            ))
                        }
                        "Bash" => {
                            assert!(opened.starts_with("● #80 Bash(set -eu\ndcl --version)\n"))
                        }
                        "TodoWrite" => assert!(opened.contains("  ⎿  ☐ item one\n     ☐ item two")),
                        _ => assert_eq!(opened, main[name]["full"].as_str().unwrap()),
                    }
                }
                if matches!(name, "Edit" | "TodoWrite") {
                    // The default preview and compact disclosure use the same content spans.
                    for (variant, theme) in [
                        "dark",
                        "light",
                        "dark-daltonized",
                        "light-daltonized",
                        "dark-ansi",
                        "light-ansi",
                    ]
                    .iter()
                    .enumerate()
                    {
                        let reference = main[name][*theme].as_str().unwrap();
                        let mut expected = reference.to_owned();
                        if e_ink && matches!(variant, 0 | 2) {
                            expected = expected
                                .replace("\x1b[38;2;248;248;242m", "\x1b[39m")
                                .replace("\x1b[38;2;248;248;242;1m", "\x1b[39;1m")
                                .replace("\x1b[38;2;96;165;250m", "\x1b[34m");
                        }
                        let (sample, expected) = if compact && name == "TodoWrite" {
                            (&full[..full.len() - 1], expected)
                        } else if compact {
                            (&short[..], expected.lines().next().unwrap().to_owned())
                        } else {
                            (&short[..], expected)
                        };
                        let rendered = sample
                            .iter()
                            .map(|row| {
                                change_view::render_with_theme(row, 100, true, variant as u8)
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        assert_eq!(rendered, expected, "{name} / {theme} / {e_ink} / {compact}");
                    }
                }
            }
            for (title, default_sender, sender) in [
                ("CLI session", "Agent", "sender-id"),
                (
                    "Agent: 分层系统提示词",
                    "Agent: 分层系统提示词",
                    "分层系统提示词",
                ),
            ] {
                let notice = PeerNotice {
                    id: "msg".into(),
                    created_at: String::new(),
                    sender_title: default_sender.into(),
                    sender: sender.into(),
                    state: "queued".into(),
                    content: "first line\nlast line".into(),
                };
                let expected = if compact {
                    format!(
                        "● Message from Agent ({sender}) · queued\n  ⎿  first line\n     last line"
                    )
                } else {
                    main["incoming"][title].as_str().unwrap().to_owned()
                };
                assert_eq!(tool_view::incoming_message(&notice), expected);
            }
        }
    }
}

#[test]
fn presentation_matrix_keeps_current_shell_output_and_independent_colors() {
    let root = tempfile::tempdir().unwrap();
    let (session, task, logs) = super::tests::completed_shell_task(root.path());
    std::fs::write(logs.join("stdout.log"), "dcl 3.1.0\nlast output\n").unwrap();
    let input = json!({"command":"set -eu\ndcl --version"});
    let receipt = json!({"task_id":task,"status":"running"}).to_string();
    for compact in [false, true] {
        for e_ink in [false, true] {
            let _settings = presentation::scoped(e_ink, compact);
            let mut history = Scrollback::default();
            let (id, rows) = history.tool_block(
                "Bash",
                false,
                tool_view::finished("Bash", &input, &receipt, false, None, None),
                tool_view::expanded_block("Bash", &input, &receipt, false, None, None),
            );
            for row in rows {
                history.push(row, Some(id));
            }
            history.bind_background(
                id,
                root.path().to_owned(),
                session.clone(),
                tool_view::shell_receipt("Bash", &receipt, false).unwrap(),
            );
            assert!(history.toggle_history(0));
            let all = &history.blocks[id].full;
            let text = change_view::plain(all);
            assert!(text.starts_with(if compact {
                "● Bash(set -eu\ndcl --version)"
            } else {
                "● Bash(set -eu dcl --version)"
            }));
            assert!(text.contains(&format!("Background task {task} · completed")));
            assert!(text.contains("  dcl 3.1.0\n  last output"));
            for theme in 0..6 {
                let rendered =
                    change_view::render_with_theme(all.last().unwrap(), 100, true, theme);
                assert_eq!(
                    rendered.contains("\x1b[38;2;248;248;242m"),
                    !e_ink && matches!(theme, 0 | 2)
                );
            }
            assert!(history.toggle_history(0));
            assert_eq!(
                history
                    .all()
                    .join("\n")
                    .contains("Background task completed"),
                !compact
            );
        }
    }
}

#[test]
fn presentation_preserves_native_notice_bytes_and_compact_message_indentation() {
    let _settings = presentation::scoped(false, false);
    let notice = PeerNotice {
        id: "id".into(),
        created_at: String::new(),
        sender_title: "Agent".into(),
        sender: "sender".into(),
        state: "queued".into(),
        content: "中文\tword".into(),
    };
    assert_eq!(
        tool_view::incoming_message(&notice),
        "Agent message from Agent · queued\n中文\tword"
    );
    let _compact = presentation::scoped(false, true);
    assert_eq!(
        tool_view::incoming_message(&notice),
        "● Message from Agent (sender) · queued\n  ⎿  中文    word"
    );
}
