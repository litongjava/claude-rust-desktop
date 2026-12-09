---
name: todo-read-transcript-rendering
description: Render TodoRead from the recorded tool result, including on expansion and history replay.
---

## Symptom
The CLI shows a JSON object for TodoRead rather than the checklist visible elsewhere in the TUI.

## Cause
TodoWrite can render submitted items, but TodoRead has no input items. The generic tool renderer falls back to the JSON result. The live Ctrl+O detail body is built separately from the ordinary preview.

## Fix
Format the recorded TodoRead output in `terminal/tool_view.rs` and use the same formatter for its live detail body. Do not use the current pinned checklist; later writes can replace it, and it hides completed lists. Leave the stored and model-facing result unchanged.

## Verification
`cargo test --locked -p deepseek-code-cli --bin dcl todo_read_renders_recorded_items_in_preview_and_history` exercises both layouts, three task states, an empty result, and an error.
