use super::*;
use crate::services::background_sessions::INTERNAL_ENV;

#[tokio::test]
async fn embedded_shells_do_not_inherit_worker_env() {
    // Seed only the fixture process, not the parallel Rust test runner.
    const FIXTURE: &str = "DC_BRUSH_ENV_TEST_FIXTURE";
    if std::env::var_os(FIXTURE).is_none() {
        let test = concat!(
            module_path!(),
            "::embedded_shells_do_not_inherit_worker_env"
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test.split_once("::").unwrap().1, "--nocapture"])
            .env(FIXTURE, "yes")
            .envs(INTERNAL_ENV.map(|key| (key, "host-only")))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut script = String::new();
    let probe = if cfg!(windows) {
        "cmd.exe /d /c set"
    } else {
        "/usr/bin/printenv"
    };
    for key in INTERNAL_ENV {
        script.push_str(&format!("test -z \"${{{key}+set}}\" || exit 11\n"));
        script.push_str(&format!("{probe} {key} >/dev/null 2>&1 && exit 12\n"));
    }
    let key = INTERNAL_ENV[0];
    script.push_str(&format!(
        "{probe} {FIXTURE} && {key}=explicit {probe} {key}"
    ));
    let timeout = Duration::from_secs(10);
    let foreground = execute(&script, dir.path(), timeout, None).await.unwrap();
    let background = spawn_background_thread(
        script,
        dir.path().to_owned(),
        Some(timeout),
        None,
        (dir.path().join("out"), dir.path().join("err")),
        None,
    )
    .unwrap()
    .rx
    .await
    .unwrap()
    .unwrap();
    for out in [foreground, background] {
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains("yes"));
        assert!(out.stdout.contains("explicit"));
        for key in INTERNAL_ENV {
            assert_eq!(std::env::var(key).unwrap(), "host-only");
        }
    }
}
