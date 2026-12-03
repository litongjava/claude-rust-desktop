#[path = "../support/executable.rs"]
mod executable;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn parallel_fixture_writers_and_copies_are_immediately_executable() {
    let root = tempfile::tempdir().unwrap();
    let barrier = std::sync::Barrier::new(32);
    std::thread::scope(|scope| {
        for worker in 0..32 {
            let root = root.path();
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                for iteration in 0..16 {
                    let script = root.join(format!("writer '{worker}' {iteration} 中文"));
                    let copy = script.with_extension("copy");
                    let content =
                        format!("#!/bin/sh\nprintf '%s' 'fixture-{worker}-{iteration}'\n");
                    executable::write(&script, &content).unwrap();
                    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o751))
                        .unwrap();
                    assert_eq!(std::fs::read(&script).unwrap(), content.as_bytes());
                    assert_eq!(
                        executable::copy(&script, &copy).unwrap(),
                        content.len() as u64
                    );
                    assert_eq!(
                        std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
                        0o751
                    );
                    for path in [&script, &copy] {
                        let output = Command::new(path).output().unwrap();
                        assert!(output.status.success(), "{output:?}");
                        assert_eq!(
                            output.stdout,
                            format!("fixture-{worker}-{iteration}").as_bytes()
                        );
                        assert!(output.stderr.is_empty());
                    }
                }
            });
        }
    });
}

#[test]
fn fixture_writer_preserves_large_contents_without_shell_expansion() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("literal '$()' fixture");
    let content = format!(
        "#!/bin/sh\n# {}\nprintf '%s' 'literal $HOME `uname`'\n",
        "x".repeat(262_144)
    );
    executable::write(&script, &content).unwrap();
    assert_eq!(std::fs::read(&script).unwrap(), content.as_bytes());
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(script).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"literal $HOME `uname`");
    assert!(output.stderr.is_empty());
}

#[test]
fn fixture_writers_report_destination_and_source_errors() {
    let root = tempfile::tempdir().unwrap();
    assert!(executable::write(root.path(), "not a file").is_err());
    assert!(executable::write(root.path().join("missing/child"), "missing parent").is_err());
    let script = root.path().join("source");
    executable::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    assert!(executable::copy(&script, root.path()).is_err());
    assert!(executable::copy(root.path().join("absent"), root.path().join("copy")).is_err());
}
