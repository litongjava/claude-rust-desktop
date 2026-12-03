//! Project aliases: `/name` sends a saved prompt, and `/first && /second` sends
//! several as one message.
//!
//! An alias is `<data dir>/alias/<project name>/<alias>.md` in skill format. It
//! is outside `skills/`, so it never reaches the model's skill list or another
//! project.
use super::discovery::frontmatter;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::io::{ErrorKind, Write};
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
    pub directory: PathBuf,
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

/// Returns the selected directory and whether it has been claimed. A read
/// leaves a missing directory alone. A writer claims it before publishing files.
fn directory(data_dir: &Path, workspace: &Path, create: bool) -> Result<(PathBuf, bool)> {
    let root = project_root(workspace);
    let name = root.file_name().map_or_else(
        || "root".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let base = crate::data_layout::DataLayout::from_root(data_dir).aliases();
    let owner = root.to_string_lossy();
    for number in 1.. {
        let candidate = if number == 1 {
            base.join(&name)
        } else {
            base.join(format!("{name}-{number}"))
        };
        let marker = candidate.join(OWNER_FILE);
        let recorded = match std::fs::read_to_string(&marker) {
            Ok(recorded) => recorded,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if !create && !candidate.try_exists()? {
                    return Ok((candidate, false));
                }
                std::fs::create_dir_all(&candidate)?;
                let mut temp = tempfile::NamedTempFile::new_in(&candidate)?;
                writeln!(temp, "{owner}")?;
                match temp.persist_noclobber(&marker) {
                    Ok(_) => return Ok((candidate, true)),
                    // A concurrent loader published its complete marker first.
                    Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                        std::fs::read_to_string(&marker)?
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            Err(err) => return Err(err).with_context(|| format!("Reading {}", marker.display())),
        };
        if same_owner(&recorded, &owner) {
            return Ok((candidate, true));
        }
    }
    unreachable!()
}

fn same_owner(marker: &str, owner: &str) -> bool {
    let marker = marker.trim_end_matches(['\r', '\n']);
    if cfg!(windows) {
        marker.to_lowercase() == owner.to_lowercase()
    } else {
        marker == owner
    }
}

fn read(path: &Path) -> Result<Alias> {
    let (metadata, content) = frontmatter(&std::fs::read_to_string(path)?)?;
    let stem = path.file_stem().context("Alias file has no name")?;
    let name = metadata["name"]
        .as_str()
        .map_or_else(|| stem.to_string_lossy().into_owned(), str::to_owned);
    validate_name(&name)?;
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
    let (directory, claimed) = directory(data_dir, workspace, false)?;
    let mut aliases = Aliases {
        directory,
        ..Default::default()
    };
    if !claimed {
        return Ok(aliases);
    }
    let listing = std::fs::read_dir(&aliases.directory)
        .with_context(|| format!("Reading {}", aliases.directory.display()))?;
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
    validate_name(name)?;
    ensure!(!prompt.is_empty(), "The prompt is empty");
    let description = match description.trim() {
        "" => prompt.lines().next().unwrap_or_default().trim(),
        description => description,
    };
    let (directory, _) = directory(data_dir, workspace, true)?;
    let path = directory.join(format!("{name}.md"));
    // Some file systems ignore case, so `Pull` would replace `pull`.
    let taken = load(data_dir, workspace)?
        .entries
        .iter()
        .filter(|other| previous.is_none_or(|previous| previous.path != other.path))
        .any(|other| other.name.to_lowercase() == name.to_lowercase());
    ensure!(!taken, "/{name} already exists");
    let metadata = serde_yaml::to_string(&Frontmatter {
        name,
        description,
        disable_model_invocation: true,
    })?;
    let mut temp = tempfile::NamedTempFile::new_in(&directory)?;
    write!(temp, "---\n{metadata}---\n{prompt}\n")?;
    let old = previous.map(|alias| &alias.path);
    // On a case-insensitive volume the requested spelling may already address
    // the original entry. Distinguish that from two existing directory entries.
    let same_entry = match old {
        Some(old) if old == &path => true,
        Some(old) if path.is_file() && old.parent() == path.parent() => {
            old.file_name().zip(path.file_name()).is_some_and(|(a, b)| {
                a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
            }) && !std::fs::read_dir(&directory)?
                .collect::<std::io::Result<Vec<_>>>()?
                .iter()
                .any(|entry| Some(entry.file_name().as_os_str()) == path.file_name())
        }
        _ => false,
    };
    if same_entry {
        temp.persist(&path)
            .with_context(|| format!("Replacing {}", path.display()))?;
    } else {
        temp.persist_noclobber(&path)
            .with_context(|| format!("Creating {}", path.display()))?;
        if let Some(old) = old {
            if let Err(error) = std::fs::remove_file(old) {
                std::fs::remove_file(&path)?;
                return Err(error).with_context(|| format!("Removing {}", old.display()));
            }
        }
    }
    Ok(())
}

pub fn remove(alias: &Alias) -> Result<()> {
    std::fs::remove_file(&alias.path).with_context(|| format!("Removing {}", alias.path.display()))
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !crate::cli_commands::is_reserved(name),
        "/{name} is a built-in command"
    );
    ensure!(
        !name.is_empty()
            && name.chars().count() <= 64
            && name
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_')),
        "An alias name may contain letters, digits, - and _"
    );
    Ok(())
}

/// The message for `/name`, `/name arguments` or `/first && /second`. `None`
/// when the line does not start with an alias, so every other message that
/// contains `&&` stays as it is. A chain that starts with an alias but names
/// something else is an error: sending a part of it would be wrong.
pub fn expand(aliases: &[Alias], line: &str) -> Result<Option<String>> {
    let Some(name) = invoked_name(line) else {
        return Ok(None);
    };
    let Some(first) = aliases.iter().find(|alias| alias.name == name) else {
        return Ok(None);
    };
    let line = line.trim();
    let mut segments = line.split("&&");
    if !segments
        .by_ref()
        .skip(1)
        .any(|s| s.trim_start().starts_with('/'))
    {
        return Ok(Some(with_arguments(first, &line[1 + name.len()..])));
    }
    let mut text = String::from(
        "Do these steps in order. Start a step only after the previous one succeeded. \
         If a step fails, stop there and report why.",
    );
    for (index, segment) in line.split("&&").map(str::trim).enumerate() {
        let name = invoked_name(segment);
        let alias = aliases.iter().find(|alias| Some(alias.name.as_str()) == name)
            .with_context(|| format!("\"{}\" is not an alias in this project, so nothing was sent. Use /alias to see them.", name.unwrap_or(segment)))?;
        let prompt = with_arguments(alias, &segment[1 + alias.name.len()..]);
        text.push_str(&format!("\n\n{}. {}\n{prompt}", index + 1, alias.name));
    }
    Ok(Some(text))
}

/// Resolve only caller-typed slash input. Command discovery is optional during
/// submission; the management panel uses load directly to show read errors.
pub fn resolve(data_dir: &Path, workspace: &Path, line: &str) -> Result<Option<String>> {
    if invoked_name(line).is_none() {
        return Ok(None);
    }
    expand(&load(data_dir, workspace).unwrap_or_default().entries, line)
}

fn with_arguments(alias: &Alias, arguments: &str) -> String {
    match arguments.trim() {
        "" => alias.prompt.clone(),
        arguments => format!("{}\n\n{arguments}", alias.prompt),
    }
}

/// Only the first operand determines whether a submission starts with an alias.
pub fn invoked_name(line: &str) -> Option<&str> {
    line.trim_start()
        .strip_prefix('/')?
        .split("&&")
        .next()?
        .split(char::is_whitespace)
        .next()
        .filter(|name| !name.is_empty())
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
    fn concurrent_first_load_claims_handwritten_files_for_one_project() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let projects = ["one/app", "two/app"].map(|p| project(&temp.path().join(p)));
        let directory = data.join("alias/app");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("a.md"), "A").unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let threads = projects.each_ref().map(|project| {
                scope.spawn(|| {
                    start.wait();
                    load(&data, project).unwrap().entries.len()
                })
            });
            let counts = threads.map(|thread| thread.join().unwrap());
            assert_eq!(counts.iter().sum::<usize>(), 1);
            let owner = project_root(&projects[counts.iter().position(|n| *n == 1).unwrap()]);
            let marker = directory.join(OWNER_FILE);
            assert!(same_owner(
                &std::fs::read_to_string(&marker).unwrap(),
                &owner.to_string_lossy()
            ));
            for project in &projects {
                save(&data, project, None, "saved", "", "Saved").unwrap();
            }
            assert!(same_owner(
                &std::fs::read_to_string(marker).unwrap(),
                &owner.to_string_lossy()
            ));
            assert!(data.join("alias/app-2/saved.md").is_file());
        });
    }

    #[test]
    fn marker_accepts_external_editor_line_endings() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let work = project(&temp.path().join("app"));
        save(&data, &work, None, "a", "", "prompt").unwrap();
        let owner = project_root(&work);
        let marker = data.join("alias/app/.workspace");
        for ending in ["", "\n", "\r\n"] {
            let path = owner.to_string_lossy();
            let spelling = if cfg!(windows) {
                path.to_uppercase()
            } else {
                path.into_owned()
            };
            std::fs::write(&marker, format!("{spelling}{ending}")).unwrap();
            assert_eq!(load(&data, &work).unwrap().entries.len(), 1);
        }
    }

    #[test]
    fn reserved_file_and_form_names_use_the_same_validation() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let work = project(&temp.path().join("app"));
        let directory = data.join("alias/app");
        std::fs::create_dir_all(&directory).unwrap();
        for name in ["doctor", "help", "mcp__fixture__search", "new"] {
            std::fs::write(directory.join(format!("{name}.md")), "Prompt").unwrap();
            assert!(save(&data, &work, None, name, "", "Prompt")
                .unwrap_err()
                .to_string()
                .contains("built-in"));
        }
        let aliases = load(&data, &work).unwrap();
        assert!(aliases.entries.is_empty());
        assert_eq!(
            aliases.invalid,
            ["doctor.md", "help.md", "mcp__fixture__search.md", "new.md"]
                .map(|file| directory.join(file))
        );
    }

    #[test]
    fn failed_rename_preserves_original_and_cleans_temporary_file() {
        let temp = tempfile::tempdir().unwrap();
        let work = project(&temp.path().join("app"));
        save(temp.path(), &work, None, "a", "", "original").unwrap();
        let original = load(temp.path(), &work).unwrap().entries.remove(0);
        let dir = original.path.parent().unwrap();
        let bytes = std::fs::read(&original.path).unwrap();
        for name in ["occupied", "A"] {
            let dest = dir.join(format!("{name}.md"));
            if dest.exists() {
                // On a case-insensitive volume both spellings name the original.
                save(temp.path(), &work, Some(&original), name, "", "edited").unwrap();
                assert_eq!(load(temp.path(), &work).unwrap().entries[0].name, name);
            } else {
                std::fs::create_dir(&dest).unwrap();
                assert!(save(temp.path(), &work, Some(&original), name, "", "edited").is_err());
                assert_eq!(std::fs::read(&original.path).unwrap(), bytes);
                std::fs::remove_dir(dest).unwrap();
                assert_eq!(std::fs::read_dir(dir).unwrap().count(), 2);
            }
        }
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
        assert_eq!(
            expand("/pull &&").unwrap().unwrap(),
            "Pull the repositories\n\n&&"
        );
    }
}
