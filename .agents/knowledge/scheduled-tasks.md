---
name: scheduled-tasks
description: Read when changing the Tasks settings list, execution history or editor across Desktop and Web.
paths: src/components/SettingsPage.tsx, src/components/TaskRow.tsx, src/components/TaskRunHistory.tsx, src/components/NewTaskModal.tsx, src/utils/tauriAPI.ts, src/platform/native.ts, crates/server/src/bridge/routes/scheduled_tasks.rs, src-tauri/src/commands/mod.rs, crates/core/src/scheduler
symbols: TaskRow, TaskRunHistory, NewTaskModal, taskAPI, get_task_runs, ScheduledTaskScheduler
verified_at: b46bc079
---

## What it does
Settings manages scheduled tasks in the current account or Desktop store. Closing the browser does not stop the server scheduler.

## Entry points and flow
`SettingsPage` sends `taskAPI` commands via `invokeDesktop`. `src/platform/native.ts` maps Web calls to authenticated `/scheduled-tasks` routes; Tauri invokes the registered commands. Both execute the core scheduler and read stored runs. The execution response is a diagnostic string, not a structured run. Read `getTaskRuns` after execution for timestamps, status, duration, output and errors.

## Invariants and pitfalls
Cron is evaluated in the scheduler's local zone. The UI displays stored instants in the viewer's zone, not the server's. Disabled rows must not display a stale next time. Keep rejection handling with the editor draft; don't treat submitting as a successful save. A late history response must not replace a newer selection or reopen a closed panel.

## What changes together
Match row previews to `system_command`, `generation_config` and the webhook URL in the scheduler. Treat the history command, HTTP `/runs` route and `TaskRunInfo` as one data contract. Server ownership restrictions belong in the scheduler/management path, not in the editor.

## Tests
`TaskRow.test.tsx` covers local time and config previews. `SettingsPage.test.tsx` covers history over mocked Web and Tauri transports, failed saves and retries. `src/utils/taskAPI.test.ts` and `src/platform/native.test.ts` check transport arguments. For a real run follow section C of `docs/desktop-regression-tests.md` with an isolated data directory.
