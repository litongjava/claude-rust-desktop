---
name: brush-child-worker-environment
description: Nested dcl in embedded brush reports that the background control channel does not own the target session.
---

## Symptom

A plain `dcl --resume` launched by a Bash tool in a worker rejects a different session before starting a turn. Unlike shell `exec` replacing the host, the parent still handles subsequent tools.

## Cause

The embedded shell imports the host environment in-process. It was missing the ordinary subprocess scrub of `background_sessions::INTERNAL_ENV`, so the nested CLI mistook its parent's control directory for its own.

## Fix

Unset the worker-private keys in the embedded shell's environment, not the worker process. Keep the control-channel ownership check. No command-name detection or second shell invocation is needed.

## Verification

On macOS, `session_worker::queued_resume::embedded_bash_resumes_another_session_and_parent_continues` used two projects, a real worker and a local model endpoint. The default Bash tool started the target CLI, returned the child's response to the parent's next model request, and the parent retained its PID.

`cargo test --locked -p deepseek-code-core --lib embedded_shells_do_not_inherit_worker_env` passed on macOS. The fixture injected all six private variables into its own process; neither foreground nor background embedded brush passed them to an external command. Explicit shell assignments still worked and the host values did not change.
