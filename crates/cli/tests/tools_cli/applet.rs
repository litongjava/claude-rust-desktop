//! `dcl applet` runs one bundled coreutil/findutils utility without a session.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run_with_stdin(args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn applet_runs_a_bundled_utility_with_real_stdio() {
    let output = run_with_stdin(&["applet", "head", "-n", "1"], b"first line\nsecond line\n");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "first line\n");
}

#[test]
fn applet_is_listed_in_help() {
    let help = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("applet"),
        "{}",
        String::from_utf8_lossy(&help.stdout)
    );
}

#[test]
fn applet_also_runs_after_global_options() {
    let data = tempfile::tempdir().unwrap();
    let output = run_with_stdin(
        &[
            "--data-dir",
            data.path().to_str().unwrap(),
            "applet",
            "head",
            "-n",
            "1",
        ],
        b"first line\nsecond line\n",
    );
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "first line\n");
}

#[test]
fn applet_rejects_an_unknown_utility() {
    let output = run_with_stdin(&["applet", "not-a-real-utility"], b"");
    assert_eq!(output.status.code(), Some(127));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown bundled utility"));
}
