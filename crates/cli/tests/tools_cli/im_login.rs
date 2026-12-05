use deepseek_code_core::config::ConfigManager;
use std::{path::Path, process::Command};

fn im(data: &Path, args: &[&str], expected_error: Option<&str>) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .env("DEEPSEEK_CODE_DATA_DIR", data.join("unused-default"))
        .env("LC_ALL", "C")
        .arg("--data-dir")
        .arg(data)
        .arg("im")
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.success(),
        expected_error.is_none(),
        "{stderr}"
    );
    if let Some(error) = expected_error {
        assert!(stderr.contains(error), "{stderr}");
        assert_eq!(stderr.matches("dcl im run").count(), 1, "{stderr}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("dcl im run"));
        return stderr.into_owned();
    }
    assert!(!stderr.contains("dcl im run"), "{stderr}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn successful_login_prints_one_hint_in_the_saved_ui_language() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ConfigManager::new(dir.path().to_owned());
    for (language, hint) in [
        (
            "en",
            "Run `dcl im run` to start listening for messages in this terminal.",
        ),
        ("zh", "运行 `dcl im run` 即可在当前终端开始监听消息。"),
    ] {
        config
            .update_config(|c| c.language = Some(language.into()))
            .unwrap();
        let stdout = im(
            dir.path(),
            &["login", "telegram", "--token", "123:fixture"],
            None,
        );
        assert!(stdout.contains("account_id=123"), "{stdout}");
        assert_eq!(stdout.matches("dcl im run").count(), 1, "{stdout}");
        assert_eq!(stdout.lines().last(), Some(hint));
    }
    let status = im(dir.path(), &["status"], None);
    assert!(status.contains("account_id=123"), "{status}");
    assert!(!status.contains("dcl im run"), "{status}");
}

#[test]
fn failed_login_keeps_the_error_and_explains_which_accounts_can_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ConfigManager::new(dir.path().to_owned());
    for (language, hint) in [("en", "retry login"), ("zh", "请修正错误后重新登录")] {
        config
            .update_config(|c| c.language = Some(language.into()))
            .unwrap();
        let stderr = im(
            dir.path(),
            &["login", "lark", "--app-id", "cli_fixture"],
            Some("--app-secret"),
        );
        assert!(stderr.contains(hint), "{stderr}");
        assert!(!dir.path().join("state/im/state.json").exists());
    }
}
