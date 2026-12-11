---
name: bash-saved-output-missing-middle
description: A foreground Bash saved-result path contained only the head/tail preview, so Read could not recover omitted lines.
---

## Symptom
Read at offset 59,990 reported past the end for a command that printed 60,000 lines, even though the model had a saved-result path.

## Cause
Both ordinary and base64-projected command notes saved rendered tool output. By then the pipe reader had dropped the middle and the tool had applied a second preview limit. Managed task logs use a separate limit and do not supply a complete foreground capture.

## Fix
Tee foreground process and embedded brush pipe bytes before decoding. Keep a bounded prefix in memory, spool to a private cache file up to 64 MiB per stream, and retain files only if the result needs recovery. Render both note paths from the saved stream metadata, independently of the summary setting. Do not extend the task log limits.

## Verification
`cargo test --locked -p deepseek-code-core --lib bash_spill_tests` exercises byte equality, a late Read offset, nonzero exit, non-UTF-8 stderr, capped and exact-cap streams, and absence of a file for uncut output. The CLI `terminal_pty` selections `taskget_background::` and `taskget_backends::` also passed.
