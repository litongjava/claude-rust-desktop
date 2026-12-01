//! A real managed Bash task in the interactive CLI, observed during and after its turn.
use super::linux_terminal::{write_provider, Terminal, READY_TIMEOUT};
use axum::{extract::State, response::IntoResponse, routing::post, Json, Router};
use portable_pty::CommandBuilder;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const SCRIPT: &str = "label='检查后台任务'; printf '%s' \"$label\" > /dev/null; sleep 90; printf '%s\\n' 'the complete final clause is visible in the background task details'";
const COUNT: &str = "1 shell · ↓ to manage";
const PROMPT: &str = "start the panel fixture";

async fn model(
    State(mut release): State<watch::Receiver<bool>>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let messages = body["messages"].as_array().unwrap();
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .map(|m| m["content"].to_string())
        .unwrap_or_default();
    let main_request = last_user.contains(PROMPT)
        && body["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty());
    let (delta, finish) = if main_request && !messages.iter().any(|m| m["role"] == "tool") {
        (
            json!({"tool_calls":[{"index":0,"id":"panel-bash","type":"function","function":{
                "name":"Bash","arguments":json!({"command":SCRIPT,"description":"Panel shell","run_in_background":true}).to_string()
            }}]}),
            "tool_calls",
        )
    } else {
        if main_request && messages.last().is_some_and(|m| m["role"] == "tool") {
            release.wait_for(|released| *released).await.unwrap();
        }
        let reply = if last_user.contains("<task-notification>") {
            "PANEL_STOP_HANDLED"
        } else {
            "PANEL_FIXTURE_READY"
        };
        (json!({"content":reply}), "stop")
    };
    let first = json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
    let last = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
    (
        [("content-type", "text/event-stream")],
        format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n"),
    )
}

async fn screen(
    tty: &mut Terminal,
    description: &str,
    matches: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    let mut parser = vt100::Parser::new(40, 120, 0);
    let mut consumed = 0;
    loop {
        tty.pump(true);
        parser.process(&tty.transcript[consumed..]);
        consumed = tty.transcript.len();
        let rows: Vec<_> = parser.screen().rows(0, 120).collect();
        if matches(&rows) {
            return rows;
        }
        assert!(
            Instant::now() < deadline,
            "waiting for {description}\n{}",
            rows.join("\n")
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn has_footer(rows: &[String]) -> bool {
    rows.windows(2)
        .any(|pair| pair[0].contains("bypass") && pair[1].trim() == COUNT)
}

async fn list(tty: &mut Terminal) {
    let rows = screen(tty, "selected running shell", |rows| {
        rows.iter()
            .any(|row| row.trim() == "↑/↓ to select · Esc to close")
            && rows
                .iter()
                .any(|row| row.contains("❯ ●") && row.contains('…') && row.ends_with("running"))
    })
    .await;
    let start = rows
        .iter()
        .position(|row| row.trim() == "Background")
        .unwrap();
    let end = rows
        .iter()
        .position(|row| row.trim() == "↑/↓ to select · Esc to close")
        .unwrap();
    assert_eq!(rows[start + 1].trim(), "1 active shell");
    assert!(rows[start..end]
        .iter()
        .any(|row| row.trim() == "Earlier in this session (0)"));
    eprintln!("LIST\n{}", rows[start.saturating_sub(1)..=end].join("\n"));
}

async fn detail(tty: &mut Terminal) {
    tty.send(b"\r");
    let rows = screen(tty, "complete shell detail", |rows| {
        rows.iter()
            .any(|row| row.contains("Esc/Enter/Space to close · x to stop"))
            && rows.iter().any(|row| row.trim() == "No output available")
    })
    .await;
    let start = rows
        .iter()
        .position(|row| row.trim() == "Shell details")
        .unwrap();
    let script = rows
        .iter()
        .position(|row| row.starts_with("  Script:   "))
        .unwrap();
    let mut full = rows[script]["  Script:   ".len()..].to_owned();
    let mut parts = 1;
    for row in &rows[script + 1..] {
        if row.trim().is_empty() {
            break;
        }
        full.push_str(row.strip_prefix("            ").expect("hanging indent"));
        parts += 1;
    }
    assert!(parts > 1);
    assert_eq!(full, SCRIPT);
    let end = rows
        .iter()
        .position(|row| row.contains("Esc/Enter/Space to close"))
        .unwrap();
    // The PTY runs in color. Read the terminal's foreground attribute on the actual value.
    let mut parser = vt100::Parser::new(40, 120, 0);
    parser.process(&tty.transcript);
    assert_eq!(
        parser.screen().cell(script as u16, 12).unwrap().fgcolor(),
        vt100::Color::Default
    );
    eprintln!("DETAIL\n{}", rows[start..=end].join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn down_and_tasks_share_the_full_script_and_navigation() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    std::fs::create_dir(&work).unwrap();
    let (release, gate) = watch::channel(false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new()
        .route("/v1/chat/completions", post(model))
        .with_state(gate);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/startup-prompts.json"),
        json!({"trusted_folders":[&work],"bypass_accepted":true}).to_string(),
    )
    .unwrap();
    let mut command = Terminal::command_with_permission(
        CommandBuilder::new(env!("CARGO_BIN_EXE_dcl")),
        &work,
        &data,
        &temp.path().join("coord"),
        true,
        false,
        "bypass",
    );
    command.env_remove("NO_COLOR");
    let mut tty = Terminal::spawn(command);
    screen(&mut tty, "first prompt", |rows| {
        rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    tty.submit(PROMPT, false).await;
    let rows = screen(
        &mut tty,
        "background footer during the gated turn",
        has_footer,
    )
    .await;
    let count = rows.iter().position(|r| r.trim() == COUNT).unwrap();
    eprintln!("FOOTER\n{}\n{}", rows[count - 1], rows[count]);

    tty.send(b"\x1b[B");
    list(&mut tty).await;
    detail(&mut tty).await;
    tty.send(b"\x1b[D");
    list(&mut tty).await;
    tty.send(b"\x1b");
    screen(&mut tty, "return to working prompt", has_footer).await;
    release.send(true).unwrap();
    screen(&mut tty, "idle after the gated turn", |rows| {
        has_footer(rows)
            && rows.iter().any(|r| r.contains("PANEL_FIXTURE_READY"))
            && rows.iter().any(|r| r.contains("done"))
    })
    .await;

    tty.send(b"\x1b[A");
    screen(&mut tty, "previous prompt", |rows| {
        rows.iter().rev().take(5).any(|r| r.ends_with(PROMPT))
    })
    .await;
    tty.send(b"\x1b[B");
    screen(&mut tty, "newest empty draft", |rows| {
        rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;

    tty.send(b"first column");
    screen(&mut tty, "first draft line", |rows| {
        rows.iter().any(|r| r.ends_with("first column"))
    })
    .await;
    tty.send(b"\x0asecond line");
    screen(&mut tty, "two-line draft", |rows| {
        rows.iter().any(|r| r.trim() == "second line")
    })
    .await;
    tty.send(b"\x1b[A\x1b[B\x1b[B!");
    screen(
        &mut tty,
        "Down stays in a nonempty draft on its last row",
        |rows| has_footer(rows) && rows.iter().any(|r| r.trim() == "second line!"),
    )
    .await;
    tty.send(b"\x15");
    screen(&mut tty, "cleared multiline draft", |rows| {
        rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;

    for (open, close) in [
        (b"\x1b[B".as_slice(), b" ".as_slice()),
        (b"/tasks", b"\r"),
        (b"\x1b[B", b"\x1b"),
    ] {
        if open == b"/tasks" {
            tty.submit("/tasks", false).await;
        } else {
            tty.send(open);
        }
        list(&mut tty).await;
        detail(&mut tty).await;
        tty.send(close);
        screen(&mut tty, "closed details", has_footer).await;
    }

    tty.send(b"\x1b[B");
    list(&mut tty).await;
    detail(&mut tty).await;
    tty.send(b"x");
    screen(&mut tty, "last shell stopped", |rows| {
        !has_footer(rows)
            && !rows
                .iter()
                .any(|r| r.contains("Esc/Enter/Space to close") || r.trim() == "Background")
            && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
    // Stopping a managed shell wakes a notification turn. Its empty live input
    // also has no shell count; wait for the idle editor before issuing quit.
    screen(&mut tty, "completion notification handled", |rows| {
        rows.iter()
            .position(|r| r.contains("PANEL_STOP_HANDLED"))
            .is_some_and(|i| rows[i + 1..].iter().any(|r| r.contains(" · done ")))
            && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
    tty.send(b"exit");
    screen(&mut tty, "idle exit draft", |rows| {
        rows.iter().rev().take(5).any(|r| r.trim() == "❯ exit")
    })
    .await;
    tty.send(b"\r");
    tty.wait_success().await;
    server.abort();
}
