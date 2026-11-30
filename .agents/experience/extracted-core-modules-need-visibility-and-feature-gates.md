---
name: extracted-core-modules-need-visibility-and-feature-gates
description: Moving a module from crates/core into a workspace crate breaks pub(crate) items and Desktop-only feature selection; widen visibility, move target deps, and gate the CLI with default-features = false.
metadata:
  type: project
---

## Symptom

After moving `fs`, `request_usage`, `toolscript` and `computer_use` out of
`crates/core`, `cargo check -p deepseek-code-core` reports `E0603` for helpers
such as `merge_report`, `deserialize_provider_usage`, `windows_file_id`,
`DirectoryId` and `RequestTokens::from_report`. Extracted crates also fail on
missing third-party crates (`dirs`, `glob`, `jsonschema`, `async-trait`,
`tracing`, `base64`, `rustix`, `windows`).

## Cause

`pub(crate)` is relative to the crate that compiles the module. Once the module
lives in `deepseek-code-foundation` or `deepseek-code-toolscript`, the old core
crate can no longer see those items. Dependencies that were declared by core —
including target-specific ones for Android, Windows and Unix — do not follow the
moved source. Feature selection is independent: a CLI dependency with default
features keeps Desktop-only modules in the build even when nothing references
them.

## Fix

- Widen every item core still uses from `pub(crate)` to `pub`; leave
  `pub(super)`/private helpers inside the extracted crate.
- Declare each crate's own dependencies, preserving the original target cfg
  blocks (`enigo`/`rquickjs` on non-Android, `rustix` on Android, `windows` on
  Windows), then remove them from core when nothing else uses them.
- Give core `[features] default = ["desktop"]`, mark Desktop-only modules with
  `#[cfg(feature = "desktop")]`, and set `default-features = false` on the CLI
  dependency. Keep `src-tauri` on default features so its API is unchanged.
- Gate the `db/session_store/im.rs` module and `feishu_conversation` together:
  they are the only non-Desktop files that referenced `im_integration`.

## Verification

- `cargo check --locked -p deepseek-code-cli --all-targets` (no `desktop`
  feature) and `cargo check --locked -p deepseek-code-core --tests` both pass.
- The 105 moved lib tests run as foundation 70 + toolscript 33 + computer-use 2;
  core's lib test count drops 2226 → 2121 with no lost tests.
- `cargo metadata --locked --no-deps` still reports 8 core and 8 CLI integration
  test targets.
- `cargo check --locked --target aarch64-linux-android` passes for the three
  extracted crates, proving `enigo`/`rquickjs` did not leak into Android.
