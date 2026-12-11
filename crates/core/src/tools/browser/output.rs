use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{fmt::Write as _, io::Write as _, path::Path};

const PREVIEW: usize = 4000;

fn fields(text: &mut String, method: &str, data: &Value) {
    if let Some(obj) = data.as_object() {
        for (key, value) in obj {
            if value.is_null() || matches!(key.as_str(), "environmentIdentity" | "awaited") {
                continue;
            }
            if method == "commands" && key == "results" {
                if let Some(steps) = value.as_array() {
                    for step in steps {
                        let _ = writeln!(
                            text,
                            "[{}] {} {}",
                            step["index"],
                            step["command"].as_str().unwrap_or("?"),
                            if step["ok"] == true { "OK" } else { "FAILED" }
                        );
                        if let Some(msg) = step["msg"].as_str() {
                            let _ = writeln!(text, "{msg}");
                        }
                        fields(text, step["command"].as_str().unwrap_or(""), &step["data"]);
                        if !step["error"].is_null() {
                            let _ = writeln!(text, "error: {}", step["error"]);
                        }
                    }
                    continue;
                }
            }
            if let Some(s) = value.as_str() {
                let _ = writeln!(text, "{key}: {s}");
            } else {
                let _ = writeln!(text, "{key}: {value}");
            }
        }
    } else if !data.is_null() {
        let _ = writeln!(text, "{data}");
    }
}

pub(super) fn render(root: &Path, id: i64, method: &str, v: &Value) -> Result<String> {
    let ok = v["ok"]
        .as_bool()
        .context("Invalid dsb response: missing ok; do not replay")?
        && !(method == "commands" && v["data"]["notExecuted"].as_u64().is_some_and(|n| n > 0));
    let mut text = format!(
        "{method} {} task_id={id}\n",
        if ok { "OK" } else { "FAILED" }
    );
    if let Some(msg) = v["msg"].as_str().filter(|s| !s.is_empty()) {
        let _ = writeln!(text, "{msg}");
    }
    fields(&mut text, method, &v["data"]);
    if !v["error"].is_null() {
        let _ = writeln!(text, "error: {}", v["error"]);
    }
    if let Some((cut, _)) = text.char_indices().nth(PREVIEW) {
        let dir = crate::data_layout::DataLayout::from_root(root).cache_dir("tool-outputs");
        let saved = (|| -> std::io::Result<_> {
            std::fs::create_dir_all(&dir)?;
            let mut file = tempfile::Builder::new()
                .prefix("browser-")
                .suffix(".txt")
                .tempfile_in(dir)?;
            file.write_all(text.as_bytes())?;
            Ok(file.keep()?.1)
        })();
        text.truncate(cut);
        match saved {
            Ok(path) => write!(text, "\n[truncated; full output: {}]", path.display())?,
            Err(e) => write!(
                text,
                "\n[truncated; could not save full output: {e}; do not repeat the action]"
            )?,
        }
    }
    if !ok {
        bail!("{text}");
    }
    Ok(text.trim_end().to_owned())
}
