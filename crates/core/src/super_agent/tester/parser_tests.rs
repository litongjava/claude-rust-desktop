use super::formats::{junit, normalize, Counts, OutputMatch, Parser};
use anyhow::Result;

#[test]
fn runner_parser_table() -> Result<()> {
    // Rows from captured libtest, Vitest, Jest, pytest, go test and Node TAP
    // output. Replay summaries twice to cover workspaces with several suites.
    let vitest = include_str!("../../native_engine/test_summary_fixtures/vitest-pass.stdout");
    let samples = [
        ("Cargo", include_str!("fixtures/cargo.stdout"), (2, 2, 1)),
        ("Cargo", "test result: ok. 0 passed; 0 failed; 4 ignored; 0 measured; 0 filtered out; finished in 0.00s", (0, 0, 4)),
        ("Vitest", vitest, (1, 0, 1)),
        ("Vitest", include_str!("fixtures/vitest.stdout"), (2, 2, 1)),
        ("Vitest", "Tests  2 skipped (2)", (0, 0, 2)),
        ("Vitest", "Tests  0 passed (0)", (0, 0, 0)),
        ("Jest", include_str!("fixtures/jest.stdout"), (1, 1, 0)),
        ("Jest", "Tests: 1 failed, 4 skipped, 2 passed, 7 total", (2, 1, 4)),
        ("Jest", "Tests: 2 skipped, 2 total", (0, 0, 2)),
        ("Jest", "Tests: 0 total", (0, 0, 0)),
        ("Pytest", include_str!("fixtures/pytest.stdout"), (1, 1, 1)),
        ("Pytest", "=== 1 passed in 0.04s ===", (1, 0, 0)),
        ("Pytest", "3 skipped in 0.01s", (0, 0, 3)),
        ("Pytest", "no tests ran in 0.01s", (0, 0, 0)),
        ("GoVerbose", include_str!("fixtures/go-v.stdout"), (1, 1, 1)),
        ("GoVerbose", "--- SKIP: TestSkip (0.00s)", (0, 0, 1)),
        ("GoVerbose", "?  fixture  [no test files]", (0, 0, 0)),
        ("GoJson", include_str!("fixtures/go-json.stdout"), (1, 1, 1)),
        ("GoJson", "{\"Action\":\"pass\",\"Package\":\"fixture\"}", (0, 0, 0)),
        ("GoJson", "{\"Action\":\"skip\",\"Test\":\"TestA\"}", (0, 0, 1)),
        ("Tap13", include_str!("fixtures/tap.stdout"), (1, 1, 1)),
        ("Tap13", "TAP version 13\n# Subtest: suite\n    ok 1 - child # SKIP\n    1..1\nok 1 - suite\n1..1", (0, 0, 1)),
        ("Tap13", "TAP version 13\nok 1 # SKIP\n1..1", (0, 0, 1)),
        ("Tap13", "TAP version 13\n1..0", (0, 0, 0)),
    ];
    for (kind, text, expected) in samples {
        let mut parser = Parser::new(&None)?;
        for _ in 0..2 {
            for line in normalize(&format!(
                "C:\\work tree\\suite.rs\n\x1b[32m{}\x1b[0m",
                text.replace('\n', "\r\n")
            ))
            .lines()
            {
                parser.line(line, false)?;
            }
        }
        let c = parser.finish()?.expect(kind);
        assert_eq!(
            (c.passed, c.failed, c.skipped),
            (2 * expected.0, 2 * expected.1, 2 * expected.2),
            "{kind:?}: {text}"
        );
    }
    for output in [
        "No test files found, exiting with code 0",
        "No tests found, exiting with code 0",
        "testing: warning: no tests to run",
    ] {
        let mut parser = Parser::new(&Some(OutputMatch::Line("checked".into())))?;
        parser.line(output, false)?;
        assert_eq!(parser.finish()?, Some(Counts::default()));
    }
    let mut custom = Parser::new(&Some(OutputMatch::Line("checked".into())))?;
    for text in [
        "--- validate project ---",
        "Tests: dependency check",
        "Tests found (local)",
        "test result: checksum",
        r#"{"Action":"sync"}"#,
        "checked",
    ] {
        custom.line(text, false)?;
    }
    assert_eq!(custom.witness.as_deref(), Some("checked"));
    assert_eq!(custom.finish()?, None);
    for text in ["TAP version 13", "ok 1 - executed", "1..1"] {
        custom.line(text, false)?;
    }
    custom.finish()?;
    assert_eq!(custom.finish()?.unwrap().executed(), 1);
    let xml_samples = [
        (include_str!("fixtures/junit.xml"), (1, 1, 1)),
        ("<testsuites><testsuite tests='3'><testcase name='test_good'/><testcase name='test_bad'><failure message='failed'>C:\\tests\\file.rs</failure></testcase><testcase name='test_skip'><skipped/></testcase></testsuite></testsuites>", (1, 1, 1)),
        ("<testsuite><testcase><skipped/></testcase></testsuite>", (0, 0, 1)),
        ("<testsuite tests='0'/>", (0, 0, 0)),
    ];
    for (xml, expected) in xml_samples {
        let mut counts = Counts::default();
        for _ in 0..2 {
            junit(xml.as_bytes(), &mut counts)?;
        }
        assert_eq!(
            (counts.passed, counts.failed, counts.skipped),
            (expected.0 * 2, expected.1 * 2, expected.2 * 2)
        );
    }
    assert!(junit(b"<testsuite><testcase/>", &mut Counts::default()).is_err());
    Ok(())
}

#[test]
fn final_runner_results_cover_package_failures_and_trailing_plans() -> Result<()> {
    fn parse(output: &str) -> Result<Counts> {
        let mut parser = Parser::new(&None)?;
        for line in normalize(output).lines() {
            parser.line(line, false)?;
        }
        Ok(parser.finish()?.expect("recognised runner"))
    }
    let captures: std::collections::BTreeMap<String, String> = serde_json::from_str(include_str!(
        "../../native_engine/test_summary_fixtures/review-02-libtest.json"
    ))?;
    for (name, output) in captures {
        let counts = parse(&output)?;
        assert_eq!(
            (counts.passed, counts.failed, counts.suite_failed),
            (1, 0, false),
            "{name}"
        );
    }
    let counts = parse("{\"Action\":\"pass\",\"Package\":\"fixture\",\"Test\":\"TestGood\"}\n{\"Action\":\"fail\",\"Package\":\"fixture\"}")?;
    assert_eq!(
        (counts.passed, counts.failed, counts.suite_failed),
        (1, 0, true)
    );
    assert!(parse("--- PASS: TestGood (0.00s)\nFAIL\tfixture\t0.01s")?.suite_failed);
    assert_eq!(
        parse("--- SKIP: TestA (0.00s)\nok  fixture  1.0s\nTAP version 13\n1..0")?.passed,
        0
    );
    assert_eq!(parse("ok 1 - Perl done_testing\n1..1")?.passed, 1);
    Ok(())
}
