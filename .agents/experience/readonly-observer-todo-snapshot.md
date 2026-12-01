---
name: readonly-observer-todo-snapshot
description: An occupied dcl observer reads current Todos on entry and after successful TodoWrite events; its pinned list must not depend on tool history or the ordinary Ctrl+T setting.
---

## Symptom
A read-only observer showed a numbered `Update Todos` history block, but no current checklist above `Read-only`. Pressing Ctrl+T could show an old list even after a new tool block appeared.

## Cause
History renders the input of each individual tool call. The editor read the durable list only when it opened a new prompt and gated it on the ordinary terminal's initially-false `TODOS_VISIBLE` flag. Later observer updates repainted history but not that snapshot.

## Fix
In the occupied observer, show a nonempty list immediately above the pinned status. Compute counts from the entire session list, and fit numbered rows into the space left by the composer. When an observation batch contains a successful `TodoWrite`, re-read the session store once, including while collapsed. Keep the observer's Ctrl+T override separate from the ordinary preference; reset it on entering a new observation, not when the same owner's activity label changes. Do not copy historical tool arguments into current state.

## Verification
Two real dcl processes in an isolated data directory, a local fixture provider and a macOS tmux pane reproduced the original stale view. On the fixed release build, the four-item list appeared on resume without a key and refreshed in the same prompt after the owner wrote it. Collapsing survived another write; reopening showed the new contents. Clearing removed the heading, refilling showed it again, a ten-row window kept the status and prompt visible, and returning to normal input restored ordinary Ctrl+T behavior. See `docs/cli-regression-tests.md` D9 for the scenario and `terminal::input::editor::tests::observed_todos_*` for the focused unit cases.
