//! Project aliases: `/name` sends a saved prompt, and `/first && /second` sends
//! several as one message.
//!
//! An alias is `<data dir>/alias/<project name>/<alias>.md` in skill format. It
//! is outside `skills/`, so it never reaches the model's skill list or another
//! project.
use super::discovery::frontmatter;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Names the project an alias directory belongs to, since two projects can
/// share a directory name.
const OWNER_FILE: &str = ".workspace";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alias {
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub path: PathBuf,
}

/// The aliases of one project, plus the files that could not be read.
#[derive(Debug, Default)]
pub struct Aliases {
    pub entries: Vec<Alias>,
    pub invalid: Vec<PathBuf>,
}

#[derive(Serialize)]
struct Frontmatter<'a> {
    name: &'a str,
    description: &'a str,
    #[serde(rename = "disable-model-invocation")]
    disable_model_invocation: bool,
}

/// The nearest directory holding `.git`, or the workspace itself. A repository
/// in the home directory (dotfiles) does not join everything below it.
pub fn project_root(workspace: &Path) -> PathBuf {
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let home = dirs::home_dir().and_then(|home| home.canonicalize().ok());
    workspace
        .ancestors()
        .take_while(|directory| Some(*directory) != home.as_deref())
        .find(|directory| directory.join(".git").exists())
        .unwrap_or(&workspace)
        .to_path_buf()
}

/// The project's alias directory, which may not exist yet. A directory without
/// an owner file was made by hand and belongs to whoever uses its name.
pub fn directory(data_dir: &Path, workspace: &Path) -> PathBuf {
    let root = project_root(workspace);
    let name = root.file_name().map_or_else(
        || "root".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let base = crate::data_layout::DataLayout::from_root(data_dir).aliases();
    let owner = root.to_string_lossy();
    let mut candidate = base.join(&name);
    let mut number = 2;
    while std::fs::read_to_string(candidate.join(OWNER_FILE))
        .is_ok_and(|other| other.trim_end_matches('\n') != owner)
    {
        candidate = base.join(format!("{name}-{number}"));
        number += 1;
    }
    candidate
}

fn read(path: &Path) -> Result<Alias> {
    let (metadata, content) = frontmatter(&std::fs::read_to_string(path)?)?;
    let stem = path.file_stem().context("Alias file has no name")?;
    let name = metadata["name"]
        .as_str()
        .map_or_else(|| stem.to_string_lossy().into_owned(), str::to_owned);
    ensure!(valid_name(&name), "Invalid alias name");
    let prompt = content.trim().to_owned();
    ensure!(!prompt.is_empty(), "The alias prompt is empty");
    Ok(Alias {
        name,
        description: metadata["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        prompt,
        path: path.to_path_buf(),
    })
}

/// Every alias of the project that contains `workspace`, sorted by name.
pub fn load(data_dir: &Path, workspace: &Path) -> Result<Aliases> {
    let directory = directory(data_dir, workspace);
    let listing = match std::fs::read_dir(&directory) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Aliases::default()),
        Err(error) => {
            return Err(error).with_context(|| format!("Reading {}", directory.display()))
        }
    };
    let mut aliases = Aliases::default();
    for entry in listing {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "md") || !path.is_file() {
            continue;
        }
        match read(&path) {
            Ok(alias) => aliases.entries.push(alias),
            Err(_) => aliases.invalid.push(path),
        }
    }
    aliases
        .entries
        .sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
    aliases.entries.dedup_by(|b, a| a.name == b.name);
    aliases.invalid.sort();
    Ok(aliases)
}

/// Writes an alias. `previous` is the alias being edited, whose file is replaced
/// even when the name changes. An empty description becomes the prompt's first
/// line.
pub fn save(
    data_dir: &Path,
    workspace: &Path,
    previous: Option<&Alias>,
    name: &str,
    description: &str,
    prompt: &str,
) -> Result<()> {
    let (name, prompt) = (name.trim(), prompt.trim());
    ensure!(
        valid_name(name),
        "An alias name may contain letters, digits, - and _"
    );
    ensure!(!prompt.is_empty(), "The prompt is empty");
    let description = match description.trim() {
        "" => prompt.lines().next().unwrap_or_default().trim(),
        description => description,
    };
    let directory = directory(data_dir, workspace);
    let path = directory.join(format!("{name}.md"));
    // Some file systems ignore case, so `Pull` would replace `pull`.
    let taken = load(data_dir, workspace)?
        .entries
        .iter()
        .filter(|other| previous.is_none_or(|previous| previous.path != other.path))
        .any(|other| other.name.to_lowercase() == name.to_lowercase());
    let replaces = previous.is_some_and(|previous| {
        previous.path.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase()
    });
    ensure!(
        !taken && (replaces || !path.exists()),
        "/{name} already exists"
    );

    std::fs::create_dir_all(&directory)
        .with_context(|| format!("Creating {}", directory.display()))?;
    std::fs::write(
        directory.join(OWNER_FILE),
        format!("{}\n", project_root(workspace).to_string_lossy()),
    )?;
    let metadata = serde_yaml::to_string(&Frontmatter {
        name,
        description,
        disable_model_invocation: true,
    })?;
    let temp = directory.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&temp, format!("---\n{metadata}---\n{prompt}\n"))
        .with_context(|| format!("Writing {}", temp.display()))?;
    if let Some(previous) = previous.filter(|previous| previous.path != path) {
        std::fs::remove_file(&previous.path)
            .with_context(|| format!("Removing {}", previous.path.display()))?;
    }
    std::fs::rename(&temp, &path).with_context(|| format!("Replacing {}", path.display()))
}

pub fn remove(alias: &Alias) -> Result<()> {
    std::fs::remove_file(&alias.path).with_context(|| format!("Removing {}", alias.path.display()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 64
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
}

/// The message for `/name`, `/name arguments` or `/first && /second`. `None`
/// when the line does not start with an alias, so every other message that
/// contains `&&` stays as it is. A chain that starts with an alias but names
/// something else is an error: sending a part of it would be wrong.
pub fn expand(aliases: &[Alias], line: &str) -> Result<Option<String>> {
    let line = line.trim();
    if !line.starts_with('/') {
        return Ok(None);
    }
    let segments: Vec<_> =
        line.split("&&")
            .map(|text| {
                let text = text.trim();
                let text = text.strip_prefix('/').unwrap_or(text);
                let (name, arguments) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
                let prompt = aliases
                    .iter()
                    .find(|alias| alias.name == name)
                    .map(|alias| match arguments.trim() {
                        "" => alias.prompt.clone(),
                        arguments => format!("{}\n\n{arguments}", alias.prompt),
                    });
                (name, prompt)
            })
            .collect();
    let Some(first) = &segments[0].1 else {
        return Ok(None);
    };
    if segments.len() == 1 {
        return Ok(Some(first.clone()));
    }
    let mut text = String::from(
        "Do these steps in order. Start a step only after the previous one succeeded. \
         If a step fails, stop there and report why.",
    );
    for (index, (name, prompt)) in segments.iter().enumerate() {
        let prompt = prompt.as_ref().with_context(|| {
            format!("\"{name}\" is not an alias in this project, so nothing was sent. Use /alias to see them.")
        })?;
        text.push_str(&format!("\n\n{}. {name}\n{prompt}", index + 1));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(root: &Path) -> PathBuf {
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        root.to_path_buf()
    }

    #[test]
    fn an_alias_is_a_skill_format_file_in_its_projects_directory() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let work = project(&temp.path().join("deepseek-code"));
        save(
            &data,
            &work.join("src"),
            None,
            "pull",
            "",
            "Pull these repositories:\n- D:\\code\\docs",
        )
        .unwrap();

        let file = data.join("alias/deepseek-code/pull.md");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "---\nname: pull\ndescription: Pull these repositories:\ndisable-model-invocation: true\n---\nPull these repositories:\n- D:\\code\\docs\n"
                .replace("description: Pull these repositories:", "description: 'Pull these repositories:'")
        );
        let loaded = load(&data, &work).unwrap().entries;
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].prompt,
            "Pull these repositories:\n- D:\\code\\docs"
        );
        // Not an ordinary skill, in this project or elsewhere.
        let (skills, invalid) = crate::skills::discovery::discover_runtime_from(&data, &work);
        assert!(!skills.contains_key("pull") && invalid.is_empty());
    }

    #[test]
    fn projects_with_the_same_directory_name_keep_separate_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let one = project(&temp.path().join("a/app"));
        let two = project(&temp.path().join("b/app"));
        save(&data, &one, None, "pull", "", "one").unwrap();
        assert!(load(&data, &two).unwrap().entries.is_empty());
        save(&data, &two, None, "pull", "", "two").unwrap();
        assert_eq!(load(&data, &one).unwrap().entries[0].prompt, "one");
        assert_eq!(load(&data, &two).unwrap().entries[0].prompt, "two");
        assert!(data.join("alias/app-2/pull.md").is_file());
    }

    #[test]
    fn editing_renames_the_file_and_refuses_a_taken_name() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let work = project(&temp.path().join("app"));
        save(&data, &work, None, "pull", "Pull", "x").unwrap();
        save(&data, &work, None, "install", "Install", "y").unwrap();
        assert!(save(&data, &work, None, "Pull", "", "z").is_err());
        let pull = load(&data, &work).unwrap().entries.remove(1);
        assert!(save(&data, &work, Some(&pull), "install", "", "z").is_err());
        save(&data, &work, Some(&pull), "sync", "Sync", "z").unwrap();
        let names = |entries: Vec<Alias>| entries.into_iter().map(|a| a.name).collect::<Vec<_>>();
        assert_eq!(
            names(load(&data, &work).unwrap().entries),
            ["install", "sync"]
        );
        remove(&load(&data, &work).unwrap().entries[0]).unwrap();
        assert_eq!(names(load(&data, &work).unwrap().entries), ["sync"]);
    }

    #[test]
    fn hand_written_files_load_and_broken_ones_are_listed() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let work = project(&temp.path().join("app"));
        let directory = data.join("alias/app");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("build.md"), "Build it").unwrap();
        std::fs::write(directory.join("bad.md"), "---\nname: bad\n").unwrap();
        let aliases = load(&data, &work).unwrap();
        assert_eq!(aliases.entries[0].name, "build");
        assert_eq!(aliases.entries[0].prompt, "Build it");
        assert_eq!(aliases.invalid, [directory.join("bad.md")]);
        for name in ["", "a b", "a/b", "../x"] {
            assert!(save(&data, &work, None, name, "", "x").is_err(), "{name}");
        }
        assert!(save(&data, &work, None, "empty", "", " \n").is_err());
        save(&data, &work, None, "拉取", "", "x").unwrap();
    }

    #[test]
    fn a_chain_expands_only_when_every_segment_is_an_alias() {
        let alias = |name: &str, prompt: &str| Alias {
            name: name.into(),
            description: String::new(),
            prompt: prompt.into(),
            path: PathBuf::new(),
        };
        let aliases = [
            alias("pull", "Pull the repositories"),
            alias("install", "Install the CLI"),
        ];
        let expand = |line: &str| expand(&aliases, line);
        assert_eq!(expand("/pull").unwrap().unwrap(), "Pull the repositories");
        assert_eq!(
            expand("/pull only docs").unwrap().unwrap(),
            "Pull the repositories\n\nonly docs"
        );
        assert_eq!(
            expand("/pull && /install").unwrap().unwrap(),
            "Do these steps in order. Start a step only after the previous one succeeded. If a step fails, stop there and report why.\n\n1. pull\nPull the repositories\n\n2. install\nInstall the CLI"
        );
        for line in [
            "pull",
            "pull && install",
            "/review && /pull",
            "run a && b",
            "/pulls",
        ] {
            assert!(expand(line).unwrap().is_none(), "{line}");
        }
        assert!(expand("/pull && /missing")
            .unwrap_err()
            .to_string()
            .contains("\"missing\""));
        assert!(expand("/pull &&").is_err());
    }
}
