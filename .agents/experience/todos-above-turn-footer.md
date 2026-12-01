---
name: todos-above-turn-footer
description: Keep the ordinary writable dcl turn’s current checklist attached to its live activity line and retain the final list above the completion footer, including on resume.
---

## Symptom
The transcript showed `Update Todos` checkboxes, including completed items, but no numbered list immediately above `✻ … · done …` in a normal writable session. The pinned read-only status is a different UI.

## Cause
The running frame put Todos in scrollable output behind the idle Ctrl+T flag. The finishing frame logged only the status, and the history renderer restored only that status. Updating the observer’s input editor could not change either path.

## Fix
Put the running list into the fixed portion of the frame immediately before the activity line, with a local collapse flag. On completion write the final list and footer as consecutive transcript rows. On resume apply successful, finished TodoWrite calls in order and use the same formatter at each footer; an explicit empty array clears the list, but a missing result does not. Do not project the session’s latest list backwards onto older turns.

## Verification
The isolated writable tmux fixture `temp/turn-footer-todos/probe.py` in the harness workspace failed against the old release. The new release passed two real TodoWrite calls, live and completed placement without Ctrl+T, restart/resume, and clearing in a later turn. Focused Rust tests also cover the fixed frame, completed and empty footers, and missing versus empty mirrored writes. The separate occupied-observer fixture still passed.
