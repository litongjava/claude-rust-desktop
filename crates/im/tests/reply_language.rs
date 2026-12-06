//! Replies follow the host's language source. A separate test binary, because
//! the source is process-wide and the unit tests expect the Chinese default.
use deepseek_code_im::interactions::{format_approval_prompt, format_question_prompt};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

static CHINESE: AtomicBool = AtomicBool::new(false);

fn has_chinese(text: &str) -> bool {
    text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

#[test]
fn replies_follow_the_host_language_and_its_changes() {
    deepseek_code_im::i18n::set_language_source(|| CHINESE.load(Ordering::Relaxed));
    let approval = format_approval_prompt("Bash", &json!({"command": "ls"}));
    assert!(
        approval.starts_with("⚠️ Permission request: Bash\nCommand: `ls`"),
        "{approval}"
    );
    assert!(!has_chinese(&approval), "{approval}");
    let question = format_question_prompt("Pick", &[], true);
    assert!(question.contains("Reply with numbers"), "{question}");

    CHINESE.store(true, Ordering::Relaxed);
    let approval = format_approval_prompt("Bash", &json!({"command": "ls"}));
    assert!(
        approval.starts_with("⚠️ 权限申请：Bash\n命令：`ls`"),
        "{approval}"
    );
}
