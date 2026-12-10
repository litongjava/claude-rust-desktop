---
name: headless-resume-queued-input
description: A headless dcl --resume with input already queued by sessions send rejects the launch as missing a prompt.
---

## Symptom

Outside a TTY, an explicit `--resume ID` used to require a new prompt even when `dcl sessions send` had already queued one. Changing shells alone did not start a turn.

## Cause

One-shot startup accepted only a launch prompt, piped input or a SessionStart initial message. It rejected a bare resume before looking at the target's durable input queue. The separate peer inbox is not a source of executable user prompts.

## Fix

For a bare, non-interactive explicit resume, check that the session is idle and select existing input by queue identity. Dispatch it through the normal execution lease and revision check instead of submitting its text again. Keep occupied REPL observers read-only.

## Verification

On macOS, `cargo test --locked -p deepseek-code-cli --test worker_sessions session_worker::queued_resume` passed both tests with a local mock. With the target lease held, queue ID, revision and state were unchanged and there were no requests. After release, one request and one user message were recorded; repeating the command made no request.
