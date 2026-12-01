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
fn todo_foregrounds_in_all_six_themes() {
    let input = json!({"todos": [
        {"content": "item one", "status": "pending"},
        {"content": "item two", "status": "in_progress"},
        {"content": "item three", "status": "completed"}
    ]});
    let (rows, _) = numbered_tool("TodoWrite", &input, "", 35);
    assert_eq!(
        change_view::plain(&rows),
        "● #35 Update Todos\n  ⎿  ☐ item one\n     ☐ item two\n     ☒ item three"
    );
    let current = [
        "39;1",
        "38;2;32;32;32;1",
        "39;1",
        "38;2;32;32;32;1",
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
    assert_palette(&rows[0], &[DEFAULT, MUTED, DEFAULT]);
    for (row, style) in rows[1..].iter().zip([BODY, current, done]) {
        assert_palette(row, &[MUTED, style, style]);
    }
}

#[test]
fn edit_header_foregrounds_in_all_six_themes() {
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
        assert_palette(&short[0], &[success, MUTED, BODY, MUTED]);
    }
}

#[test]
fn collapsed_python_foregrounds_in_all_six_themes() {
    let input = json!({"description": "验证全屏任务详情使用终端默认颜色", "code": "import importlib.util\nprint(2)"});
    let output = (1..=43)
        .map(|n| format!("\x1b[97moutput line {n}\x1b[0m"))
        .collect::<Vec<_>>()
        .join("\n");
    let (rows, _) = numbered_tool("Python", &input, &output, 72);
    assert_eq!(change_view::plain(&rows), "● #72 Python(验证全屏任务详情使用终端默认颜色 | import importlib.util)\n  ⎿  output line 1\n     output line 2\n     output line 3\n     output line 4\n     +39 lines (click to expand)");
    assert_palette(&rows[0], &[DEFAULT, MUTED, DEFAULT]);
    for row in &rows[1..5] {
        assert_palette(row, &[DEFAULT, DEFAULT]);
    }
    assert_palette(&rows[5], &[MUTED]);
}

#[test]
fn expanded_background_foregrounds_in_all_six_themes() {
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
    let mut history = Scrollback::default();
    let (id, rows) = history.tool_block("Bash", false, short, full);
    for row in rows {
        history.push(row, Some(id));
    }
    history.bind_background(root.path().to_owned(), session, task.clone());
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
    assert_palette(&rows[0], &[DEFAULT, MUTED, DEFAULT]);
    assert_palette(&rows[1], &[DEFAULT]);
    assert_palette(&rows[2], &[MUTED]);
    for row in &rows[3..] {
        assert_palette(row, &[BODY]);
    }
}

#[test]
fn shell_header_click_shows_every_command_line_before_output_and_collapses() {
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
        assert_eq!(collapsed.len(), 6);
        assert!(!collapsed.concat().contains("last output"));
        assert!(history.toggle_history(collapsed.len() - 1));
        assert!(history.all().concat().contains("last output"));
        assert!(!history.all().concat().contains("last_line()"));
        assert!(history.toggle_history(history.all().len() - 1));
        assert_eq!(history.all(), collapsed);
        // Exercise the same screen-coordinate hit test as a mouse click.
        let bottom = collapsed.len() as u16;
        let (_, expanded) = history.toggle(bottom, 0).unwrap();
        for row in expanded {
            history.push_logged(row);
        }
        history.reflow(200);
        let actual = tool_view::plain_terminal_text(&history.all().join("\n"));
        assert_eq!(actual, format!("● #72 {label}{prefix}\n\n    second  line\n    last_line())\n  ⎿  first output\n     2\n     3\n     4\n     last output\n{}", tool_view::COLLAPSE_HINT));
        assert!(history.toggle_history(0));
        assert_eq!(history.all(), collapsed);
    }
}
