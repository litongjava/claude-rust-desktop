---
name: embedded-brush-exec-worker-exit
description: Diagnose unexpected macOS worker exits when a managed Bash task uses exec in the embedded brush shell.
---

## Symptom

A foreground turn reports an unexpected worker exit just after a successful model response requesting background Bash. The turn transcript can end at `usage` even though Bash already started. The managed shell task remains recorded as running after its owner has exited.

## Cause

On the in-process path, `start_brush` creates a thread, not a child process. Ordinary external commands spawned children, but `JobProcessLauncher::exec` forwarded top-level shell `exec` to the default launcher. On Unix this replaced the entire process image, including the session worker and its event and output writers. The supervisor observed the resulting PID's exit status, not a normal completion from the original worker.

## Fix

The embedded `exec` builtin starts only its target via the job's process launcher, waits for it, and ends the current shell with its status. It never replays the script. Redirection-only `exec` keeps the shell running. The embedded launcher also rejects raw process replacement; only standalone `dcl brush` may forward it. On older builds, omit the `exec` prefix when the intent is simply to run a program.

## Verification

Matched two macOS incidents in different worker PIDs. In each, the session task database stored the exact background command returned by the model, `owner.pid` matched the worker, and the supervisor reported exit status 1 within 0.2 s of task creation. Only the second transcript persisted a tool-start event. An ordinary background invocation of the installed `dcl --version` returned `dcl 3.1.0` with exit code 0 and the worker continued. This control did not replay the original nested session command or establish why that command returned 1.

On macOS, `cargo test --locked -p deepseek-code-cli --test worker_sessions session_worker::brush_exec` runs a real worker against a local mock model in an isolated data directory. The pre-fix binary lost the worker on the foreground case (SIGPIPE); the repaired worker returned foreground status 7 and background status 9 with their stderr, then handled another command with its original PID. File markers confirmed no replay and no execution of statements after `exec`.
