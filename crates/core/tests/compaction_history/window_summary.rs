use super::*;

#[path = "../support/session_sql.rs"]
mod session_sql;
use deepseek_code_core::db::message_repo;
use deepseek_code_core::native_engine::token_counter::TokenCounter;
use session_sql::FixtureSql;

const NOTICE: &str = "<task-notification>\n<task-id>deploy</task-id>\n<status>pending</status>\n<summary>Wait for the signed package</summary>\n</task-notification>";

fn append_evidence(f: &Fixture) -> anyhow::Result<()> {
    f.append("user", "Investigate prior breakage");
    let msg = f.store.append(&f.id, "assistant", "")?;
    for (id, name, args, output, failed) in [
        ("local-failure", "Bash", json!({"command":"build --release"}),
            "exit code 17\nerror: missing local crate", true),
        ("json-failure", "Bash", json!({"command":"build next"}),
            "{\"exit_code\":19,\"stderr\":\"line one\\nmissing dependency\"}\nHook finished", false),
        ("failed-read", "Read", json!({"file_path":"broken/文件.txt"}),
            r#"Error: {"content":"permission denied\ntry a different file"}"#, true),
        ("todo", "TodoRead", json!({}), r#"{"todos":[{"content":"Rerun linker Ω","status":"in_progress"},{"content":"Obsolete entry","status":"completed"}]}"#, false),
        ("success", "Read", json!({"file_path":"notes.md"}), "exit code 17\nerror: this is file content", false),
        ("check", "Bash", json!({"command":"cargo check"}), r#"{"exit_code":0}"#, false),
    ].into_iter() {
        f.store.db.shard_sql(&f.id, |c| message_repo::insert_tool_call(
            c, id, &msg, name, Some(&args.to_string()), Some(output), failed, 0))??;
    }
    f.store.append_prompt(&f.id, NOTICE, "task_notification")?;
    Ok(())
}

fn boundary(f: &Fixture) -> anyhow::Result<String> {
    f.store.db.shard_sql(&f.id, |c| -> anyhow::Result<_> {
        Ok(message_repo::get_messages_by_conversation(c, &f.id)?
            .into_iter()
            .rev()
            .find(|row| row.is_compact_boundary)
            .expect("committed boundary")
            .content)
    })?
}

fn fill_window(f: &Fixture) -> anyhow::Result<usize> {
    for i in 0..8 {
        let padding = if i == 0 {
            "word ".repeat(28_000)
        } else {
            String::new()
        };
        f.append("user", &format!("Question {i} {padding}"));
        f.append("assistant", "Observed.");
    }
    f.store.append_prompt(&f.id, "Continue", "typed")?;
    let history = f.store.model_history(&f.id, &f.provider.api_format)?;
    Ok(TokenCounter::estimate(&history))
}

async fn apply_pressure(f: &mut Fixture) -> anyhow::Result<()> {
    f.provider.models[0].context_window = Some((fill_window(f)? + 6000) as u32);
    f.send_normal(None).await;
    Ok(())
}

#[tokio::test]
async fn durable_pressure_summary_retains_failure_and_unfinished_evidence() -> anyhow::Result<()> {
    for api in ["openai", "anthropic"] {
        let mut f = Fixture::new(128_000).await;
        f.provider.api_format = serde_json::from_value(json!(api))?;
        append_evidence(&f)?;
        apply_pressure(&mut f).await?;
        let text = boundary(&f)?;
        let (_, sections) = text.split_once("### Completed\n").unwrap();
        let (completed, sections) = sections.split_once("### Verified\n").unwrap();
        let (verified, sections) = sections.split_once("### Remaining\n").unwrap();
        let (remaining, failed) = sections.split_once("### Not done\n").unwrap();
        assert!(completed.contains("Read notes.md"));
        assert_eq!(verified.trim(), "- Bash cargo check");
        assert!(remaining.contains("Rerun linker Ω") && remaining.contains(NOTICE));
        assert!(!text.contains("Obsolete entry"));
        for evidence in [
            "Bash build --release",
            "exit code 17\nerror: missing local crate",
            "Bash build next (exit code 19)",
            "line one\nmissing dependency",
            "Hook finished",
            "Read broken/文件.txt",
            "permission denied\ntry a different file",
        ] {
            assert!(failed.contains(evidence), "{api}: {evidence}\n{text}");
        }
        assert!(!failed.contains("notes.md"));
        assert_eq!(
            f.requests.lock().unwrap().len(),
            1,
            "only the ordinary request"
        );
        assert!(f.requests.lock().unwrap()[0]
            .to_string()
            .contains("error: missing local crate"));
        // Reopen through the normal entry point with another full prefix.
        // A newer todo snapshot retires only the todo, while the earlier
        // failure and independent notification survive the second commit.
        f.append("user", "Finish the linker work");
        let msg = f.store.append(&f.id, "assistant", "")?;
        f.store.db.shard_sql(&f.id, |c| {
            message_repo::insert_tool_call(
                c,
                "finish-todo",
                &msg,
                "TodoWrite",
                Some(r#"{"todos":[]}"#),
                Some(r#"{"todos":[]}"#),
                false,
                0,
            )
        })??;
        apply_pressure(&mut f).await?;
        let next = boundary(&f)?;
        assert_ne!(next, text);
        assert_eq!(next.matches("### Not done").count(), 1);
        assert!(next.contains("error: missing local crate") && next.contains(NOTICE));
        assert!(!next.contains("Rerun linker Ω"));
        f.finish().await;
    }
    Ok(())
}

#[tokio::test]
async fn provider_summary_keeps_the_provider_answer() -> anyhow::Result<()> {
    let f = Fixture::new(128_000).await;
    append_evidence(&f)?;
    f.append("assistant", "Waiting for the package.");
    f.compact().await?;
    assert_eq!(
        boundary(&f)?.lines().skip(1).collect::<Vec<_>>(),
        ["Pending work is recorded."]
    );
    let body = f.requests.lock().unwrap()[0].to_string();
    for field in [
        "build --release",
        "missing local crate",
        "Rerun linker Ω",
        "Completed / Verified / Remaining / Not done",
    ] {
        assert!(body.contains(field), "{field}");
    }
    f.finish().await;
    Ok(())
}

#[tokio::test]
async fn oversized_required_item_keeps_the_original_window() -> anyhow::Result<()> {
    let mut f = Fixture::new(128_000).await;
    f.append("user", "Track an outstanding item");
    let msg = f.store.append(&f.id, "assistant", "")?;
    let item = format!("{} still pending", "長".repeat(6000));
    let output = json!({"todos":[{"status":"pending","content":item}]}).to_string();
    f.store.db.shard_sql(&f.id, |c| {
        message_repo::insert_tool_call(
            c,
            "large-todo",
            &msg,
            "TodoRead",
            Some("{}"),
            Some(&output),
            false,
            0,
        )
    })??;
    // Measure the ordinary provider projection of this oversized result
    // before introducing pressure. Normal replay has its own per-result cap.
    f.send_normal(None).await;
    let tool_content = |request: &Value| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .unwrap()["content"]
            .clone()
    };
    let before = tool_content(&f.requests.lock().unwrap()[0]);
    assert!(before.as_str().unwrap().contains("still pending"));
    let estimated = fill_window(&f)?;
    for (margin, fits) in [(12_000, false), (23_000, true)] {
        f.provider.models[0].context_window = Some((estimated + margin) as u32);
        let request: ChatRequest = serde_json::from_value(json!({
            "conversation_id":f.id, "messages":f.store.model_history(&f.id,&f.provider.api_format)?,
            "model":"model", "provider_id":"fixture", "workspace_path":f.root.path(),
        }))?;
        let mut events = f.engine().send_message_with_history(request, false).await?;
        let mut diagnostics = Vec::new();
        while let Some(event) = events.recv().await {
            use deepseek_code_core::native_engine::tool_loop::EngineEvent;
            match event {
                EngineEvent::Error(text) => {
                    assert!(!fits, "{text}");
                    diagnostics.push(text);
                }
                EngineEvent::CompactionNotice(text) => diagnostics.push(text),
                _ => {}
            }
        }
        assert!(
            diagnostics
                .iter()
                .any(|s| s.contains("Required summary evidence exceeds")),
            "{diagnostics:?}"
        );
        assert_eq!(f.requests.lock().unwrap().len(), 1 + usize::from(fits));
        let count = f.store.db.shard_sql(&f.id, |c| {
            c.query_row(
                "SELECT count(*) FROM messages WHERE is_compact_boundary",
                [],
                |r| r.get::<_, i64>(0),
            )
        })??;
        assert_eq!(count, 0);
    }
    {
        let requests = f.requests.lock().unwrap();
        let after = requests.last().unwrap();
        assert_eq!(tool_content(after), before);
        assert!(after.to_string().contains("Question 0"));
    }
    let stored: String = f.store.db.shard_sql(&f.id, |c| {
        c.query_row(
            "SELECT output FROM tool_calls WHERE id='large-todo'",
            [],
            |r| r.get(0),
        )
    })??;
    assert_eq!(stored, output);
    f.finish().await;
    Ok(())
}
