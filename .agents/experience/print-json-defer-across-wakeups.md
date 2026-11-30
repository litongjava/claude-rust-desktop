---
name: print-json-defer-across-wakeups
description: One-shot `-p --output-format json` must hold its result until the managed-work wait loop exits; checking only currently-running work still prints two documents when the task finished during the turn.
metadata:
  type: project
---

## Symptom

`dcl -p --output-format json` with a managed background shell printed two concatenated `result` objects, one per turn. `serde_json::from_slice::<Value>(&stdout)` failed with `trailing characters at line 2 column 1`, so consumers could not parse the run as one document.

## Cause

Every finalized turn calls `emit_json` for the result. `stream-json` expects one result frame per turn, but `json` expects exactly one document per run. A wake-up turn is started later by `wait_for_managed_background`, so the first turn must not be final output. Predicating the hold on `managed_work::running` still raced: when the shell finished before the turn's last model response, no work was running at finalization, so the first document was emitted, and the already-queued completion then started a second turn and emitted another.

## Fix

- `Session` gains `defer_json_result` (enabled only for one-shot non-SDK JSON runs) and `pending_json_result`.
- In `run_and_finalize_turn`, a successful JSON turn stores its payload instead of emitting. Do not predicate on currently-running work: a finished task may still queue a notification, and the next turn replaces the held payload.
- `wait_for_managed_background` calls `flush_pending_json_result` on every exit path (occupancy, terminating, `--max-turns`, no managed work, and errors), so stdout ends with exactly one document: the last turn's result.
- A failed turn still emits immediately because the run will not continue.

## Verification

`cargo test --locked -p deepseek-code-cli --test worker_sessions background_wakeup:: -- --test-threads=1`: 5 passed. `print_json_defers_the_document_until_the_wakeup_turn_finishes` uses a fixture that delays the post-tool response so the shell is already finished when the turn ends; there are 4 model requests, the process exits 0, and the single parsed document's `result` is `read NOTIFY_READY`.
