---
name: deferred-cli-prompt-echo
description: A prompt queued with Tab can reach the next turn without appearing between the previous footer and the next answer in the live CLI transcript.
---

## Symptom
The user sees two consecutive turn results in the main terminal with no user prompt between them. The second input is present in saved history.

## Cause
The active turn's Tab queue bypasses the idle editor that normally renders a submitted prompt. Dispatching the queued event starts the next turn, but does not itself draw the prompt. This in-memory queue is distinct from the persisted delivery queue; a `typed` origin does not record which key the user pressed.

## Fix
Remember whether a queued input still needs to be shown. Draw it through the regular terminal prompt renderer when handing it to the next turn. Do not echo automated events or redraw inputs already shown by the editor.

## Verification
Use an isolated tmux pane and a loopback model. Hold the first reply, type the second prompt and press Tab, confirm the queued preview, then release the reply. Both binaries delivered both requests; the old transcript skipped the second prompt, while the fixed transcript showed it exactly once after the first completion footer and before the second answer. The targeted Rust test is `terminal::input::recall_tests::deferred_prompt_is_shown_once_between_turns`.
