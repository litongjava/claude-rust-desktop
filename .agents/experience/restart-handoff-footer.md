---
name: restart-handoff-footer
description: Automatic Restart should preserve the last answer and its Todos without printing the old turn footer or an idle resume notice before continuing.
---
## Symptom
After a successful automatic Restart, the restored answer was followed by a Todo list, elapsed time and a message saying the session was waiting for input, even though the next turn had already been requested.

## Cause
The outgoing live renderer finished the turn normally. The replacement process then replayed the same saved footer and announced an ordinary idle resume before starting the continuation. Hiding the live footer alone cannot change history replay.

## Fix
When a successful Restart has a queued continuation, keep the measured completion but skip printing the live footer. In both history layouts, distinguish automatic restart from ordinary resume: keep the answer and earlier turns, omit only the final completed footer, and let the continuation print one handoff line. Do not clear the Todos or consume the restart request in the renderer.

## Verification
With a local model and a macOS PTY, leave a Todo in progress and request Restart with a reason and `auto_continue: true`. The replayed answer is followed by `● Restart complete; continuing this session.` and the next answer; the continuation request still contains the Todo. In a separate fixture, an argument-free Restart and an explicit `--resume` both show the idle notice and issue no further model request during a three-second observation. The `restart_continue_replays_answers_but_not_the_final_todo_footer` unit test covers both history layouts.

Check the untrimmed terminal capture as well: between the last character of the replayed answer and the notice bullet there must be exactly `\n\n`. Filtering out empty rows hid a missing separator; the notice now supplies its own leading newline. Verified with the macOS release binary.
