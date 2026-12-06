use super::*;

fn executor(root: &std::path::Path, workspace: &std::path::Path) -> ToolLoopExecutor {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let (tx, _rx) = mpsc::channel(32);
    let provider = ResolvedProvider {
        provider: serde_json::from_value(json!({"id":"sandbox-test","name":"sandbox-test","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","models":[],"enabled":true})).unwrap(),
        model: serde_json::from_value(json!({"id":"test","name":"test","enabled":true,"supports_vision":false,"supports_web_search":false})).unwrap(),
    };
    let manager = crate::runtime::default_permissions();
    manager.set_mode(crate::permissions::PermissionMode::AcceptEdits);
    ToolLoopExecutor::new(
        provider,
        vec![],
        None,
        128,
        tx,
        workspace.to_string_lossy().into_owned(),
        ReasoningMode::Standard,
    )
    .with_conv_id("session".into())
    .with_search_config_path(
        crate::data_layout::DataLayout::from_root(root).config_file("config.json"),
    )
    .with_permission_manager(manager)
}

fn set_mode(root: &std::path::Path, mode: &str) {
    crate::data_layout::write_config_file(
        crate::data_layout::DataLayout::from_root(root).config_file("settings.json"),
        json!({"sandbox": {"mode": mode}}).to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn read_only_sandbox_refuses_file_tools_and_reads_on() {
    let root = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("kept.txt"), "kept").unwrap();
    set_mode(root.path(), "read-only");
    let mut executor = executor(root.path(), workspace.path());
    let path = workspace.path().join("blocked.txt");
    let (_, output, failed) = executor
        .execute_tool_call(
            "Write",
            &json!({"file_path": path, "content": "must not exist"}),
            "write",
        )
        .await;
    assert!(failed, "{output}");
    assert!(output.contains("sandbox.mode = read-only"), "{output}");
    assert!(!path.exists());
    let (_, output, failed) = executor
        .execute_tool_call(
            "Edit",
            &json!({"file_path": workspace.path().join("kept.txt"), "old_string": "kept", "new_string": "changed"}),
            "edit",
        )
        .await;
    assert!(failed && output.contains("read-only"), "{output}");
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("kept.txt")).unwrap(),
        "kept"
    );
    let (_, output, failed) = executor
        .execute_tool_call(
            "Read",
            &json!({"file_path": workspace.path().join("kept.txt")}),
            "read",
        )
        .await;
    assert!(!failed && output.contains("kept"), "{output}");

    // The next call after a switch uses the new mode.
    set_mode(root.path(), "workspace-write");
    let (_, output, failed) = executor
        .execute_tool_call(
            "Write",
            &json!({"file_path": path, "content": "written"}),
            "write-again",
        )
        .await;
    assert!(!failed, "{output}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "written");
}
