use super::super::{change_view, tool_view};
use super::Scrollback;
use change_view::Line;
use serde_json::{json, Value};

type Palette = [&'static str; 6];
const DEFAULT: Palette = ["0;39;49"; 6];
const MUTED: Palette = [
    "38;2;153;153;153",
    "38;2;102;102;102",
    "38;2;153;153;153",
    "38;2;102;102;102",
    "90",
    "90",
];
const BODY: Palette = ["39", "38;2;32;32;32", "39", "38;2;32;32;32", "39", "39"];
const SUCCESS: Palette = [
    "38;2;78;186;101",
    "38;2;32;128;64",
    "38;2;78;186;101",
    "38;2;32;128;64",
    "32",
    "32",
];
const TOOL_NAME_EINK: Palette = [
    "34",
    "38;2;24;90;188",
    "34",
    "38;2;24;90;188",
    "34",
    "34",
];

// Check every emitted style, including compound and indexed foregrounds, without
// changing the global theme while other tests render.
fn assert_palette(line: &Line, expected: &[Palette]) {
    for theme in 0..6 {
        let rendered = change_view::render_with_theme(line, 200, true, theme as u8);
        let codes: Vec<_> = rendered
            .split("\x1b[")
            .skip(1)
            .map(|sgr| sgr.split_once('m').unwrap().0)
            .filter(|code| *code != "0")
            .collect();
        let expected: Vec<_> = expected.iter().map(|palette| palette[theme]).collect();
        assert_eq!(codes, expected, "theme {theme}: {rendered:?}");
    }
}

fn numbered_tool(name: &str, input: &Value, output: &str, number: usize) -> (Vec<Line>, Vec<Line>) {
    (
        tool_view::numbered(
            tool_view::finished(name, input, output, false, None, None),
            Some(number),
        ),
        tool_view::numbered(
            tool_view::expanded_block(name, input, output, false, None, None),
            Some(number),
        ),
    )
}

#[test]
fn mcp_install_click_reveals_submitted_inputs_then_result_in_both_layouts() {
    for compact in [false, true] {
        let _presentation = crate::terminal::presentation::scoped(false, compact);
        for (input, label, failed, result) in [
            (json!({"id":"mobile-mcp","name":"Mobile MCP","transport":"stdio","command":"npx",
                "args":["-y","fixture"],"env":{"TEST_VAR":"fixture-value"},"cwd":"test"}),
                "McpInstall(mobile-mcp, Mobile MCP, stdio)", false, r#"{"running":true}"#),
            (json!({"id":"remote","transport":"http","url":"https://example.invalid",
                "headers":{"Authorization":"fixture-value"}}),
                "McpInstall(remote, remote, http)", true, "connection failed"),
            (json!({"id":"probe","command":"test"}),
                "McpInstall(probe, probe, stdio)", false, r#"{"running":true}"#),
        ] {
            let name = "McpInstall";
            let short = tool_view::finished(name, &input, result, failed, None, None);
            let full = tool_view::expanded_block(name, &input, result, failed, None, None);
            let mut history = history_for(name, short, full);
            let closed = history.all();
            let title = tool_view::plain_terminal_text(&closed.join("\n"));
            assert_eq!(closed.len(), 1);
            assert!(title.contains(label) && title.ends_with("(click to expand)"), "{title}");
            assert!(history.toggle_history(0));
            let opened = tool_view::plain_terminal_text(&history.all().join("\n"));
            let (_, body) = opened.split_once("Input:\n").unwrap();
            let (params, output) = body.split_once(tool_view::OUTPUT_DIVIDER).unwrap();
            let mut expected = input.clone();
            for (group, key) in [("env", "TEST_VAR"), ("headers", "Authorization")] {
                if expected.get(group).is_some() {
                    expected[group][key] = json!("[redacted]");
                }
            }
            assert_eq!(serde_json::from_str::<Value>(params).unwrap(), expected);
            assert!(output.contains(if failed { result } else { "\"running\"" }), "{output}");
            assert!(history.toggle_history(0));
            assert_eq!(history.all(), closed);
        }
    }
}

#[test]
fn todo_read_renders_recorded_items_in_preview_and_history() {
    let result = json!({"todos":[{"content":"first","status":"completed"},
        {"content":"second","status":"in_progress"},{"content":"last","status":"pending"}]}).to_string();
    for compact in [false, true] {
        let _presentation = crate::terminal::presentation::scoped(false, compact);
        let (short, full) = numbered_tool("TodoRead", &json!({}), &result, 1);
        let mut history = history_for("TodoRead", short, full);
        let preview = tool_view::plain_terminal_text(&history.all().join("\n"));
        assert!(!preview.contains("\"todos\""));
        if !compact {
            assert!(preview.contains("[x] first"));
        }
        assert!(history.toggle_history(0));
        let opened = tool_view::plain_terminal_text(&history.all().join("\n"));
        let detail = tool_view::detail_body("TodoRead", &json!({}), &result);
        for row in ["[x] first", "[~] second", "[ ] last"] {
            assert!(opened.contains(row), "{opened}");
            assert!(detail.contains(row), "{detail}");
        }
    }
    assert_eq!(tool_view::named_result_text("TodoRead", r#"{"todos":[]}"#), "No todos.");
    assert_eq!(tool_view::named_result_text("TodoRead", "Error: unavailable"), "Error: unavailable");
}

#[test]
fn todo_foregrounds_in_all_six_themes() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let input = json!({"todos": [
        {"content": "item one", "status": "pending"},
        {"content": "item two", "status": "in_progress"},
        {"content": "item three", "status": "completed"}
    ]});
    let (short, rows) = numbered_tool("TodoWrite", &input, "", 35);
    assert_eq!(
        change_view::plain(&short),
        "● #35 Update Todos (click to expand)"
    );
    assert_palette(&short[0], &[SUCCESS, MUTED, TOOL_NAME_EINK, MUTED]);
    assert_eq!(
        change_view::plain(&rows[..4]),
        "● #35 Update Todos\n  ⎿  ☐ item one\n     ☐ item two\n     ☒ item three"
    );
    let current = [
        "39;1",
        "39;1",
        "39;1",
        "39;1",
        "1",
        "1",
    ];
    let done = [
        "38;2;153;153;153;9",
        "38;2;102;102;102;9",
        "38;2;153;153;153;9",
        "38;2;102;102;102;9",
        "90;9",
        "90;9",
    ];
    assert_palette(&rows[0], &[SUCCESS, MUTED, TOOL_NAME_EINK]);
    for (row, style) in rows[1..].iter().zip([DEFAULT, current, done]) {
        assert_palette(row, &[MUTED, style, style]);
    }
}

#[test]
fn edit_header_foregrounds_in_all_six_themes() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let path = "crates/cli/src/background_commands.rs";
    let change = json!({"verified": true, "version": 1, "path": path, "added": 12, "removed": 1,
        "rows": [{"kind": "added", "new_line": 1, "text": "new text"}]});
    let success = [
        "38;2;78;186;101",
        "38;2;32;128;64",
        "38;2;78;186;101",
        "38;2;32;128;64",
        "32",
        "32",
    ];
    for result in [
        json!({"success": true, "file_change": change}),
        json!({"success": true, "changes": [{"path": path, "file_change": change}]}),
    ] {
        let full = change_view::change(&result.to_string(), false).unwrap();
        let short = tool_view::numbered(change_view::collapsed_change(&full), Some(50));
        assert_eq!(
            change_view::plain(&short[..1]),
            format!("● #50 Updated {path} (+12 -1) (click to expand)")
        );
        assert_palette(&short[0], &[success, MUTED, DEFAULT, DEFAULT, MUTED]);
    }
}

#[test]
fn collapsed_python_foregrounds_in_all_six_themes() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let input = json!({"description": "验证全屏任务详情使用终端默认颜色", "code": "import importlib.util\nprint(2)"});
    let output = (1..=43)
        .map(|n| format!("\x1b[97moutput line {n}\x1b[0m"))
        .collect::<Vec<_>>()
        .join("\n");
    let (short, full) = numbered_tool("Python", &input, &output, 72);
    assert_eq!(
        change_view::plain(&short),
        "● #72 Python(验证全屏任务详情使用终端默认颜色 | import importlib.util print(2)) (click to expand)"
    );
    assert_palette(&short[0], &[SUCCESS, MUTED, TOOL_NAME_EINK, DEFAULT, MUTED]);
    assert_palette(&full[0], &[SUCCESS, MUTED, TOOL_NAME_EINK, DEFAULT]);
    assert_palette(&full[1], &[DEFAULT]);
    assert_palette(&full[2], &[MUTED]);
    for row in &full[3..full.len() - 1] {
        assert_palette(row, &[DEFAULT, DEFAULT]);
    }
    assert_palette(full.last().unwrap(), &[MUTED]);
}

#[test]
fn expanded_background_foregrounds_in_all_six_themes() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let root = tempfile::tempdir().unwrap();
    let (session, task, logs) = super::tests::completed_shell_task(root.path());
    std::fs::write(
        logs.join("stdout.log"),
        "\x1b[38;2;250;250;250mdcl 3.1.0\x1b[0m\nlast output\n",
    )
    .unwrap();
    let input = json!({"command": "set -euo pipefail\ndcl --version"});
    let receipt = json!({"task_id": task, "status": "running"}).to_string();
    let (short, full) = numbered_tool("Bash", &input, &receipt, 80);
    let original_header = change_view::plain(&short);
    let mut history = Scrollback::default();
    let (id, rows) = history.tool_block("Bash", false, short, full);
    for row in rows {
        history.push(row, Some(id));
    }
    history.bind_background(
        id,
        root.path().to_owned(),
        session,
        tool_view::shell_receipt("Bash", &receipt, false).unwrap(),
    );
    assert!(history.toggle_history(0));
    let rows = &history.blocks[id].full;
    assert_eq!(
        change_view::plain(&rows[..2]),
        "● #80 Bash(set -euo pipefail\ndcl --version)"
    );
    let status = change_view::plain(&rows[2..3]);
    assert!(
        status.starts_with(&format!("  Background task {task} · completed")),
        "{status}"
    );
    assert!(status.ends_with("(click to collapse)"));
    let output = change_view::plain(&rows[3..]);
    assert!(output.contains("  dcl 3.1.0\n  last output"), "{output}");
    assert_palette(&rows[0], &[SUCCESS, MUTED, TOOL_NAME_EINK, DEFAULT]);
    assert_palette(&rows[1], &[DEFAULT]);
    assert_palette(&rows[2], &[MUTED]);
    for row in &rows[3..] {
        assert_palette(row, &[BODY]);
    }
    assert!(history.toggle_history(2));
    assert_eq!(
        tool_view::plain_terminal_text(&history.all().join("\n")),
        original_header
    );
}

#[test]
fn shell_header_click_shows_every_command_line_before_output_and_collapses() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let prefix = "x".repeat(130);
    let script = format!("{prefix}\r\n\r\n    second  line\n\tlast_line()");
    let output = "first output\n2\n3\n4\nlast output";
    for (name, input, label) in [
        (
            "Python",
            json!({"description": "验证", "save_name": "tmp/test.py", "code": script}),
            "Python(验证 | tmp/test.py | ",
        ),
        ("Bash", json!({"command": script}), "Bash("),
        ("PowerShell", json!({"command": script}), "PowerShell("),
    ] {
        let (short, full) = numbered_tool(name, &input, output, 72);
        let mut history = Scrollback::default();
        let (id, rows) = history.tool_block(name, false, short, full);
        for row in rows {
            history.push(row, Some(id));
        }
        let collapsed = history.all();
        assert_eq!(collapsed.len(), 1);
        assert!(!collapsed.concat().contains("last output"));
        // Exercise the same screen-coordinate hit test as a mouse click.
        let bottom = collapsed.len() as u16;
        let (_, expanded) = history.toggle(bottom, 0).unwrap();
        for row in expanded {
            history.push_logged(row);
        }
        history.reflow(200);
        let actual = tool_view::plain_terminal_text(&history.all().join("\n"));
        assert_eq!(actual, format!("● #72 {label}{prefix}\n\n    second  line\n    last_line())\n  ────────────────────────────────────────\n  ⎿  first output\n     2\n     3\n     4\n     last output\n{}", tool_view::COLLAPSE_HINT));
        assert!(history.toggle_history(0));
        assert_eq!(history.all(), collapsed);
    }
}

fn history_for(name: &str, short: Vec<Line>, full: Vec<Line>) -> Scrollback {
    let mut history = Scrollback::default();
    let (id, rows) = history.tool_block(name, false, short, full);
    for row in rows {
        history.push(row, Some(id));
    }
    history
}

#[test]
fn send_message_keeps_full_content_visible_in_normal_and_compact_history() {
    for compact in [false, true] {
        let _presentation = crate::terminal::presentation::scoped(true, compact);
        let long = "Defaults global-memory.md ".repeat(18);
        let body =
            format!("Use exact filenames global-memory.md, local-memory.md.\n\n{long}\n最后一行");
        let input = json!({"operation":"send","to":"session-id","content":"before hook edit"});
        let receipt = json!({"recipient_name":"Agent: 分层系统提示词","state":"queued",
            "message":{"recipient":"session-id","content":body},"note":"routing metadata"});
        let (short, full) = numbered_tool("SendMessage", &input, &receipt.to_string(), 88);
        let expected = format!("● #88 SendMessage(分层系统提示词,queued)\n  ⎿  Use exact filenames global-memory.md, local-memory.md.\n     \n     {long}\n     最后一行");
        assert_eq!(change_view::plain(&short), expected);
        assert_eq!(change_view::plain(&full), expected);
        assert_palette(&short[0], &[SUCCESS, MUTED, TOOL_NAME_EINK, DEFAULT]);
        assert_palette(&short[1], &[DEFAULT, DEFAULT]);
        let mut history = history_for("SendMessage", short, full);
        history.reflow(37);
        let all = history.all();
        assert!(all.len() > 6);
        assert!(all.last().unwrap().contains("最后一行"));
        let text = tool_view::plain_terminal_text(&all.join("\n"));
        assert_eq!(text.matches("Defaults").count(), 18);
        assert!(!history.toggle_history(0));
        assert_eq!(history.compact_layout(36, 0).len(), all.len());
    }
}

#[test]
fn team_broadcast_project_local_and_failed_sends_use_their_actual_receipts() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    for (receipt, name) in [
        (
            json!({"delivered":[{"name":"reviewer"}],"message":{"content":"whole body","state":"delivered"}}),
            "reviewer,delivered",
        ),
        (
            json!({"broadcast":true,"delivered":[{"name":"甲"},{"name":"乙"}],"messages":[{"content":"whole body"}]}),
            "甲, 乙,queued",
        ),
        (
            json!({"id":"project-local","to":"peer-id","content":"whole body"}),
            "peer-id,queued",
        ),
    ] {
        let (rows, _) = numbered_tool(
            "SendMessage",
            &json!({"operation":"send","content":"whole body"}),
            &receipt.to_string(),
            88,
        );
        assert_eq!(
            change_view::plain(&rows),
            format!("● #88 SendMessage({name})\n  ⎿  whole body")
        );
    }
    let unsupported = tool_view::finished(
        "SendMessage",
        &json!({"operation":"send","content":"whole body"}),
        r#"{"to":"target-id","state":"queued"}"#,
        false,
        None,
        None,
    );
    assert_eq!(unsupported.len(), 1);
    assert!(!change_view::plain(&unsupported).contains("target-id,queued"));
    let failed = tool_view::finished(
        "SendMessage",
        &json!({"operation":"send","to":"peer","content":"never delivered"}),
        "unknown recipient",
        true,
        None,
        None,
    );
    assert_eq!(failed.len(), 1);
    assert!(!change_view::plain(&failed).contains("queued"));
}

#[test]
fn incoming_message_formats_sender_status_and_literal_multiline_content() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    use deepseek_code_core::services::session_messages::PeerNotice;
    for sender in ["分层系统提示词", "session-42"] {
        let notice = PeerNotice {
            id: "peer-id".into(),
            created_at: String::new(),
            sender: sender.into(),
            sender_title: "Agent".into(),
            state: "queued".into(),
            content: "Confirmed I'll pass lifecycle op.id\n\n  保留缩进\n\x1b[97mlast line\x1b[0m"
                .into(),
        };
        assert_eq!(tool_view::incoming_message(&notice), format!("● Message from Agent ({sender}) · queued\n  ⎿  Confirmed I'll pass lifecycle op.id\n     \n       保留缩进\n     last line"));
    }
}

#[test]
fn read_preview_fits_ascii_and_cjk_paths_and_opens_all_returned_rows() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    use unicode_width::UnicodeWidthStr;
    let content = (1..=430)
        .map(|n| format!("file line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let output = json!({"content":content,"lines":430,"message":"430 lines read"}).to_string();
    for (path, prefix) in [
        (
            "crates/core/src/services/memory_files.rs",
            "crates/core/src/services/memory_files",
        ),
        ("项目/服务/记忆管理文件.rs", "项目/服务/记忆"),
    ] {
        let (short, full) = numbered_tool("Read", &json!({"file_path":path}), &output, 102);
        let expected = format!("● #102 Read({path}) (click to preview)");
        assert_eq!(change_view::plain(&short), expected);
        let mut history = history_for("Read", short, full);
        let narrow = format!("● #102 Read({prefix}...) (click to preview)");
        // Force shortening even when the ASCII extension has only three cells.
        let path = if expected.width() <= narrow.width() {
            let longer = format!("{path}.backup");
            let (short, full) = numbered_tool("Read", &json!({"file_path":longer}), &output, 102);
            history = history_for("Read", short, full);
            longer
        } else {
            path.to_owned()
        };
        history.reflow(narrow.width() + 1);
        assert_eq!(
            tool_view::plain_terminal_text(&history.all().join("\n")),
            narrow
        );
        history.reflow(180);
        let collapsed = history.all();
        assert_eq!(
            tool_view::plain_terminal_text(&collapsed.join("\n")),
            format!("● #102 Read({path}) (click to preview)")
        );
        assert!(history.click_presentation(0, 180));
        let open = tool_view::plain_terminal_text(&history.all().join("\n"));
        assert!(open.contains("  ⎿  file line 1\n     file line 2"));
        assert!(open.ends_with(&format!("     file line 430\n{}", tool_view::COLLAPSE_HINT)));
        assert!(history.toggle_history(0));
        assert_eq!(history.all(), collapsed);
    }
}

#[test]
fn disclosure_follows_the_call_after_palette_and_layout_changes() {
    let build = |order: [&str; 2], saved: bool| {
        let mut history = Scrollback::default();
        for call in order {
            let output = (1..=10)
                .map(|n| format!("{call} line {n}"))
                .collect::<Vec<_>>()
                .join("\n");
            let (short, full) = numbered_tool(
                "Read",
                &json!({"file_path":"same.rs"}),
                &json!({"content":output}).to_string(),
                1,
            );
            let (id, rows) = history.tool_block("Read", false, short, full);
            if saved {
                history.bind_stored_call(id, "segment", &format!("segment:{call}"));
            } else {
                history.bind_call(id, call);
            }
            for row in rows {
                history.push(row, Some(id));
            }
        }
        history
    };
    let _compact = crate::terminal::presentation::scoped(false, true);
    let mut open = build(["first", "second"], false);
    assert!(open.toggle_history(1));
    {
        let _palette = crate::terminal::presentation::scoped(true, true);
        open.reflow(100);
        assert!(tool_view::plain_terminal_text(&open.all().join("\n")).contains("second line 10"));
    }
    for compact in [false, true] {
        let _layout = crate::terminal::presentation::scoped(true, compact);
        let mut next = build(["second", "first"], true);
        next.restore_disclosures(&open);
        let text = tool_view::plain_terminal_text(&next.all().join("\n"));
        assert!(
            text.contains("second line 10") && !text.contains("first line 10"),
            "{text}"
        );
        open = next;
    }
}

#[test]
fn other_tools_start_with_one_header_and_click_discloses_their_result() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    for (name, input, label, body) in [
        (
            "Bash",
            json!({"command":"printf x"}),
            "Bash(printf x)",
            "result",
        ),
        ("Grep", json!({"pattern":"TODO"}), "Grep(TODO)", "result"),
        ("Glob", json!({"pattern":"*.rs"}), "Glob(*.rs)", "result"),
        (
            "WebFetch",
            json!({"url":"https://example.com"}),
            "Fetch(https://example.com)",
            "result",
        ),
        (
            "Agent",
            json!({"description":"review"}),
            "Agent(review)",
            "result",
        ),
        (
            "TodoWrite",
            json!({"todos":[{"content":"item one","status":"pending"}]}),
            "Update Todos",
            "☐ item one",
        ),
    ] {
        let (short, full) = numbered_tool(name, &input, "result", 7);
        let mut history = history_for(name, short, full);
        let collapsed = history.all();
        assert_eq!(
            tool_view::plain_terminal_text(&collapsed.join("\n")),
            format!("● #7 {label} (click to expand)")
        );
        assert!(history.toggle_history(0));
        assert!(tool_view::plain_terminal_text(&history.all().join("\n"))
            .contains(&format!("  ⎿  {body}")));
        assert!(history.toggle_history(history.all().len() - 1));
        assert_eq!(history.all(), collapsed);
    }

    let receipt = json!({"approved":true,"planFilePath":"plan.md","message":"Plan approved.","plan":"line one\nlast plan line"});
    let (short, full) = numbered_tool("ExitPlanMode", &json!({}), &receipt.to_string(), 8);
    let mut plan = history_for("ExitPlanMode", short, full);
    assert_eq!(plan.all().len(), 1);
    assert!(!plan.all()[0].contains("last plan line"));
    assert!(plan.toggle_history(0));
    assert!(plan
        .all()
        .last()
        .is_some_and(|row| row.contains("(click to collapse)")));
    assert!(plan.all().join("\n").contains("last plan line"));

    let output = json!({"success":true,"file_change":{"verified":true,"version":1,"path":"a.rs","added":1,"removed":0,"rows":[{"kind":"added","new_line":1,"text":"changed content"}]}});
    let (short, full) = numbered_tool(
        "Edit",
        &json!({"file_path":"a.rs"}),
        &output.to_string(),
        50,
    );
    let mut history = history_for("Edit", short, full);
    assert_eq!(
        tool_view::plain_terminal_text(&history.all().join("\n")),
        "● #50 Updated a.rs (+1 -0) (click to expand)"
    );
    assert!(history.toggle_history(0));
    assert!(tool_view::plain_terminal_text(&history.all().join("\n")).contains("changed content"));
}

#[test]
fn failed_and_denied_todos_show_the_recorded_outcome_in_both_views() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let input = json!({"todos":[{"content":"unsaved proposal","status":"made_up"}]});
    let denial = format!(
        "Permission denied: {} To tell you how to proceed, the user said:\nkeep the list",
        tool_view::REJECTED
    );
    for (output, expected) in [
        (
            "Task failed: Invalid todo content or status",
            "Invalid todo content or status",
        ),
        (denial.as_str(), "Rejected: keep the list"),
    ] {
        let short = tool_view::finished("TodoWrite", &input, output, true, None, None);
        let header = change_view::plain(&short);
        assert_eq!(short.len(), 1);
        assert!(
            header.contains(expected) && !header.contains("unsaved proposal"),
            "{header}"
        );
        for full in [
            tool_view::expanded("TodoWrite", &input, output, true, None),
            tool_view::expanded_block("TodoWrite", &input, output, true, None, None),
        ] {
            let text = change_view::plain(&full);
            assert!(
                text.contains(expected)
                    && !text.contains("☐")
                    && !text.contains("unsaved proposal"),
                "{text}"
            );
        }
    }
}

#[test]
fn successful_read_keeps_rejection_prose_and_an_error_only_matches_at_its_boundary() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let output = format!("FIRST\n{}\nLAST", tool_view::REJECTED);
    for failed in [false, true] {
        let lines = tool_view::expanded_block(
            "Read",
            &json!({"file_path":"notes"}),
            &output,
            failed,
            None,
            None,
        );
        let text = change_view::plain(&lines);
        assert!(
            text.contains(tool_view::REJECTED) && text.contains("FIRST") && text.contains("LAST")
        );
    }
}

#[test]
fn approved_plan_keeps_its_last_line_in_both_views() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let plan = (1..=405)
        .map(|n| format!("plan step {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let output =
        json!({"approved":true,"planFilePath":"plan.md","message":"Plan approved.","plan":plan})
            .to_string();
    for lines in [
        tool_view::expanded("ExitPlanMode", &json!({}), &output, false, None),
        tool_view::expanded_block("ExitPlanMode", &json!({}), &output, false, None, None),
    ] {
        let text = change_view::plain(&lines);
        assert_eq!(text.matches("plan step ").count(), 405);
        assert!(text.contains("plan step 405") && !text.contains("/history"));
    }
}

#[test]
fn shell_inspection_keeps_the_handoff_and_leaves_the_notification_available() {
    let _presentation = crate::terminal::presentation::scoped(true, true);
    let root = tempfile::tempdir().unwrap();
    let (session, task, logs) = super::tests::completed_shell_task(root.path());
    std::fs::write(logs.join("stdout.log"), "later output\n").unwrap();
    let receipt = json!({"task_id":task,"timed_out_to_background":true,"stdout":"handoff output\n","stderr":"first warning"});
    let shell = tool_view::shell_receipt("Bash", &receipt.to_string(), false).unwrap();
    let header = change_view::tool_call("Bash(script)", "", false);
    for clickable in [true, false] {
        let lines = shell.details(
            std::slice::from_ref(&header),
            root.path(),
            &session,
            clickable,
        );
        let text = change_view::plain(&lines);
        assert!(
            text.contains("completed")
                && text.contains("handoff output")
                && text.contains("later output")
                && text.contains("first warning"),
            "{text}"
        );
        assert_eq!(text.contains("(click to collapse)"), clickable);
    }
    let missing = shell.details(
        &[header],
        root.path(),
        &uuid::Uuid::new_v4().to_string(),
        false,
    );
    let text = change_view::plain(&missing);
    assert!(
        text.contains("Output unavailable")
            && text.contains("handoff output")
            && text.contains("first warning")
            && !text.contains("later output"),
        "{text}"
    );
    let notices =
        deepseek_code_core::tools::background_shell::collect_finished(root.path(), &session)
            .unwrap();
    assert_eq!(
        notices.len(),
        1,
        "inspection must leave the task notification available"
    );
}

fn turns(count: usize, answer_rows: usize) -> Scrollback {
    let mut history = Scrollback::default();
    for turn in 0..count {
        history.record_prompt_at_width(&format!("prompt {turn}"), 80);
        for row in 0..answer_rows {
            history.push(format!("answer {turn}.{row}"), None);
        }
    }
    history
}

#[test]
fn replay_tail_keeps_a_short_history_whole() {
    let history = turns(2, 3);
    assert_eq!(history.replay_tail(100), (0, history.all()));
}

#[test]
fn replay_tail_starts_at_a_turn_and_fits_the_budget() {
    let history = turns(10, 5);
    let all = history.all();
    let (hidden, rows) = history.replay_tail(20);
    assert!(hidden > 0 && rows.len() <= 20);
    assert_eq!(&all[hidden..], &rows[..]);
    // The kept rows open with the separator above a prompt, so whole turns show.
    assert_eq!(rows[0], "");
    assert!(history.starts_turn(hidden));
    assert!(rows
        .iter()
        .take(4)
        .any(|row| row.contains("prompt 7") || row.contains("prompt 8")));
    assert!(rows.last().unwrap().contains("answer 9.4"));
    // The turn before the cut would not have fitted.
    let previous = (0..hidden)
        .rev()
        .find(|&index| history.starts_turn(index))
        .unwrap();
    assert!(all.len() - previous > 20);
}

#[test]
fn replay_tail_cuts_inside_a_turn_taller_than_the_budget() {
    let history = turns(2, 50);
    let all = history.all();
    let (hidden, rows) = history.replay_tail(10);
    assert_eq!(rows.len(), 10);
    assert_eq!(hidden, all.len() - 10);
    assert_eq!(rows.last().unwrap(), "answer 1.49");
}

#[test]
fn message_count_merges_answer_paragraphs_between_blocks() {
    let mut history = Scrollback::default();
    history.record_prompt_at_width("first", 80);
    history.push("answer paragraph one".into(), None);
    history.push(String::new(), None);
    history.push("answer paragraph two".into(), None);
    let (block, rows) = history.block(
        vec![change_view::body("tool")],
        vec![change_view::body("tool")],
    );
    for row in rows {
        history.push(row, Some(block));
    }
    history.push("after the tool".into(), None);
    assert_eq!(history.message_count(), 4);
}
