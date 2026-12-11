use super::tests::executor;
use crate::runtime::{with_account_scope, AccountScope};
use serde_json::{json, Value};
use std::{fs, path::Path};

async fn command(root: &Path, shell: &str, command: &str, cap: Option<usize>) -> (Value, String) {
    let engine = executor(root);
    let input = json!({"shell":shell,"command":command});
    let id = "spill-test";
    let cwd = root.to_str().unwrap();
    let scope = AccountScope {
        data_dir: root.to_owned(),
        confined: false,
    };
    let result = with_account_scope(
        scope,
        crate::tools::background_shell::scope(
            Some((root.to_owned(), uuid::Uuid::new_v4().to_string())),
            async {
                match cap {
                    Some(cap) => {
                        engine
                            .retain_command_metadata(
                                "Bash",
                                id,
                                Some(cap),
                                crate::tools::tool_bash_async(input.clone(), cwd),
                            )
                            .await
                    }
                    None => engine.run_builtin("Bash", &input, id, cwd, false).await,
                }
            },
        ),
    )
    .await;
    let raw = match result {
        Ok(value) => value.to_string(),
        Err(error) => format!("Error: {error}"),
    };
    let view = engine.retained_tool_output_for_id("Bash", &raw, Some(id));
    (
        serde_json::from_str(raw.strip_prefix("Error: ").unwrap_or(&raw)).unwrap(),
        view,
    )
}

fn saved(root: &Path, view: &str, label: &str, state: &str, expected: &[u8]) -> std::path::PathBuf {
    let note = format!(
        "Saved tool result ({label}, {} bytes, {state}): ",
        expected.len()
    );
    let file = Path::new(
        view.lines()
            .find_map(|line| line.strip_prefix(&note))
            .expect(&note),
    );
    assert_eq!(file.parent().unwrap(), root.join("cache/tool-outputs"));
    assert_eq!(fs::metadata(file).unwrap().len(), expected.len() as u64);
    assert!(
        fs::read(file).unwrap() == expected,
        "saved {label} differs from the pipe"
    );
    assert!(!view.contains("may already be truncated"));
    file.to_owned()
}

#[tokio::test]
async fn complete_output_includes_every_line_even_on_failure() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let output: String = (0..60_000)
        .map(|i| format!("line {i} marker-{}\n", i % 97))
        .collect();
    assert!(output.len() > 1024 * 1024);
    fs::write(root.join("fixture"), &output).unwrap();
    let (value, view) = command(
        root,
        "bash",
        "cat fixture; printf '\\377' >&2; exit 7",
        None,
    )
    .await;
    assert_eq!(value["exit_code"], 7);
    assert_eq!(value["stdout_truncated"], true);
    assert!(!view.contains("line 30000 marker-"));
    let file = saved(root, &view, "stdout", "complete", output.as_bytes());
    let read = crate::tools::execute_tool(
        "Read",
        json!({"file_path":file,"offset":59990,"limit":11}),
        root.to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(read["lines"], 60_000);
    assert!(read["content"]
        .as_str()
        .unwrap()
        .contains("line 59999 marker-"));
    saved(root, &view, "stderr", "complete", &[255]);
    assert_eq!(
        fs::read_dir(root.join("cache/tool-outputs"))
            .unwrap()
            .count(),
        2
    );
}

#[tokio::test]
async fn model_only_cut_reports_each_streams_actual_disk_cap() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let out = "a!".repeat(15_000);
    let cap = 20_003;
    fs::write(root.join("out"), &out).unwrap();
    fs::write(root.join("err"), &out[..cap]).unwrap();
    fs::write(
        root.join("settings.json"),
        r#"{"summarize_long_command_output":false}"#,
    )
    .unwrap();
    let (value, view) = command(root, "brush", "cat out; cat err >&2", Some(cap)).await;
    assert_eq!(value["stdout_truncated"], false);
    saved(
        root,
        &view,
        "stdout",
        "file stops at the disk cap",
        &out.as_bytes()[..cap],
    );
    saved(root, &view, "stderr", "complete", &out.as_bytes()[..cap]);
}

#[tokio::test]
async fn uncut_output_creates_no_spill() {
    let temp = tempfile::tempdir().unwrap();
    let (_, view) = command(temp.path(), "bash", "printf 'short output'", None).await;
    assert!(view.contains("short output"));
    assert!(!view.contains("Saved tool result"));
    assert!(!temp.path().join("cache/tool-outputs").exists());
}
