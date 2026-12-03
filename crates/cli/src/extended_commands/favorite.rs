use anyhow::{Context, Result};
use deepseek_code_core::db::message_repo::MessageRow;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) async fn save(session: &crate::session::Session, directory: &Path) -> Result<PathBuf> {
    let rows = session.selected_session()?.read(|r| r.messages())?;
    let body = latest_body(&rows)?;
    let title = crate::terminal::title::generate(session, body)
        .await
        .context("Generating favorite title")?;
    write_favorite(directory, &title, body)
}

fn latest_body(rows: &[MessageRow]) -> Result<&str> {
    rows.iter()
        .rev()
        .find(|row| {
            row.role == "assistant" && !row.is_compact_boundary && !row.content.trim().is_empty()
        })
        .map(|row| row.content.as_str())
        .context("No assistant response to favorite in this conversation")
}

fn filename_stem(title: &str) -> String {
    let safe: String = title
        .chars()
        .take(50)
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let stem = safe.trim_matches([' ', '_']);
    if stem.is_empty() {
        return "favorite".into();
    }
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|s| {
                matches!(
                    s,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
    {
        return format!("_{stem}");
    }
    stem.to_owned()
}

fn write_favorite(directory: &Path, title: &str, body: &str) -> Result<PathBuf> {
    fs::create_dir_all(directory).with_context(|| format!("Creating {}", directory.display()))?;
    let stem = filename_stem(title);
    for n in 1u64.. {
        let name = if n == 1 {
            format!("{stem}.md")
        } else {
            format!("{stem}-{n}.md")
        };
        let path = directory.join(name);
        match fs::File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(body.as_bytes())
                    .with_context(|| format!("Writing {}", path.display()))?;
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err).with_context(|| format!("Creating {}", path.display())),
        }
    }
    anyhow::bail!("No unused filename for favorite")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_visible_body_preserves_markdown_and_ignores_metadata() {
        let row = |role: &str, text: &str, boundary: bool| MessageRow {
            id: String::new(),
            conversation_id: String::new(),
            role: role.into(),
            content: text.into(),
            thinking: Some("private reasoning".into()),
            created_at: String::new(),
            is_compact_boundary: boundary,
            sort_order: 0,
        };
        let markdown = "  # Heading\n\n```rust\nfn main() {}\n```\n";
        let mut rows = vec![
            row("assistant", "earlier answer", false),
            row("assistant", markdown, false),
        ];
        let rest = vec![
            row("assistant", "summary", true),
            row("assistant", " \n", false),
            row("user", "question", false),
            row("tool", "payload", false),
        ];
        assert!(latest_body(&rest).is_err());
        rows.extend(rest);
        assert_eq!(latest_body(&rows).unwrap(), markdown);
    }

    #[test]
    fn safe_names_and_collisions_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("knowledge/favorites");
        let title = "../修复:登录/流程\\";
        let first = write_favorite(&directory, title, "first\n").unwrap();
        let second = write_favorite(&directory, title, "**second**").unwrap();
        assert_eq!(first, directory.join("修复_登录_流程.md"));
        assert_eq!(second, directory.join("修复_登录_流程-2.md"));
        assert_eq!(fs::read_to_string(first).unwrap(), "first\n");
        assert_eq!(fs::read_to_string(second).unwrap(), "**second**");
        assert_eq!(filename_stem(".../"), "favorite");
        assert_eq!(filename_stem("cOn"), "_cOn");
        assert_eq!(filename_stem("LPT²"), "_LPT²");
    }
}
