---
name: taskget-claims-shell-completion
description: A managed shell read to completion by TaskGet must claim its durable completion notice, or a one-shot -p/SDK run wakes a redundant turn after answering.
metadata:
  type: project
---

## Symptom

A `-p`/`--print` or SDK `stream-json` run whose model started a managed background shell, waited with `TaskGet(block: true)`, and answered produced two `result` frames and an extra model request. The second turn only repeated the fix's `<task-notification>`.

## Cause

The shell completion notice is claimed only when `collect_finished` runs. The new one-shot wake loop calls `collect_completed` after every turn, so a task that finished during the turn was still unclaimed; the harness treated it as new work and woke the model again. Tests such as `taskget_background` asserted one result and failed intermittently depending on when the shell finished relative to the last turn.

## Fix

`background_shell::control` now calls `notifications::claim` whenever a `TaskGet`/`TaskOutput` snapshot returns a terminal managed-shell status (both the paged and full-snapshot paths). The claim uses the same `shell_notification_claims` table as `collect_finished`, so an explicit final read suppresses exactly that completion; a still-running task stays unclaimed.

## Verification

- `cargo test --locked -p deepseek-code-core --lib -- tools::background_shell::notifications` (5 passed, including `a_final_task_get_claim_suppresses_the_same_completion`).
- `cargo test --locked -p deepseek-code-cli --test taskget_background -- --test-threads=4` now passes every test except the pre-existing baseline failure `cli_base64_model_boundary_resumes_100_kib_shell_results`.
- `cargo test --locked -p deepseek-code-cli --test background_wakeup` (3 passed) still proves that an unread completion wakes a second turn.
