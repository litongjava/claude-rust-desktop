//! Integration of the embedded skill-creator with both skill listings.
#[cfg(test)]
mod tests {
    const NAME: &str = "skill-creator";
    use crate::skills::{SkillSource, SkillsManager};
    #[test]
    fn bundled_instructions_match_the_skill_markdown_body() {
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/src/skills/bundled/skills");
        let skill = std::fs::read_to_string(format!("{source}/skill-creator/SKILL.md")).unwrap();
        let instructions =
            std::fs::read_to_string(format!("{source}/skill-creator/INSTRUCTIONS.md")).unwrap();
        let body = &skill[skill.find("\n---\n").unwrap() + "\n---\n".len()..];
        assert_eq!(body, instructions);
        assert!(instructions.contains("DeepSeek Code"));
        assert!(instructions.contains("references/frontmatter.md"));
    }

    #[test]
    fn installed_skill_creator_is_discoverable_once_and_invocable() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        SkillsManager::with_path(data.join("skills"))
            .ensure_installed()
            .unwrap();
        let commands = crate::skills::discovery::discover(&data, &workspace).unwrap();
        let matching: Vec<_> = commands
            .values()
            .filter(|command| command.name == NAME)
            .collect();
        assert_eq!(matching.len(), 1);
        let command = matching[0];
        assert_eq!(
            command.path,
            data.join("skills/bundled").join(NAME).join("SKILL.md")
        );
        assert!(command.model_invocable());
        assert!(command.user_invocable);
        assert!(command.content.contains("DeepSeek Code"));
        assert!(!command.content.contains("$CODEX_HOME"));
        assert!(!command.content.contains("$skill-name"));
        assert!(command
            .render("create a PDF skill", "session")
            .unwrap()
            .contains("create a PDF skill"));
    }

    #[tokio::test]
    async fn manager_lists_the_embedded_skill_once_and_serves_its_files() {
        let temp = tempfile::tempdir().unwrap();
        let skills_dir = temp.path().join("skills");
        let manager = SkillsManager::with_path(skills_dir.clone());
        let skills = manager.load_skills().await.unwrap();
        assert!(skills_dir
            .join("bundled")
            .join(NAME)
            .join("SKILL.md")
            .exists());
        let matching: Vec<_> = skills.iter().filter(|skill| skill.name == NAME).collect();
        assert_eq!(matching.len(), 1);
        let skill = matching[0];
        assert_eq!(skill.source, SkillSource::Bundled);
        assert!(skill
            .content
            .as_deref()
            .unwrap()
            .contains("name: skill-creator"));
        let names: Vec<_> = skill.files.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "references",
                "scripts",
                "INSTRUCTIONS.md",
                "license.txt",
                "NOTICE.md",
                "SKILL.md"
            ]
        );
        let script = manager
            .get_skill_content(&skill.id, "scripts/quick_validate.py")
            .unwrap();
        assert!(script.contains("def validate_skill"));
        assert!(manager.get_skill_content(&skill.id, "../SKILL.md").is_err());
        assert!(manager
            .get_skill_content(&skill.id, "agents/openai.yaml")
            .is_err());
    }

    #[tokio::test]
    async fn user_skill_with_the_same_name_is_not_duplicated() {
        let temp = tempfile::tempdir().unwrap();
        let skills_dir = temp.path().join("skills");
        let user = skills_dir.join("my-skill-creator");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(
            user.join("SKILL.md"),
            "---\nname: skill-creator\ndescription: Custom user copy\n---\nbody\n",
        )
        .unwrap();
        let manager = SkillsManager::with_path(skills_dir);
        let skills = manager.load_skills().await.unwrap();
        let matching: Vec<_> = skills.iter().filter(|skill| skill.name == NAME).collect();
        // The user's copy and the installed bundled tree are separate skills.
        assert_eq!(matching.len(), 2);
        let user = matching
            .iter()
            .find(|skill| skill.source == SkillSource::User)
            .unwrap();
        assert_eq!(user.description, "Custom user copy");
    }
}
