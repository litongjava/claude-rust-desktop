---
name: deferred-builtin-tool-registration
description: Adding an on-demand built-in tool needs four registrations, or it either never appears in ToolLoad or cannot execute when called.
metadata:
  type: project
---

## Symptom

A new built-in tool such as `OcrImage` was defined but did not show up in the ToolLoad catalog, or was listed yet failed at call time with "requires the asynchronous tool entry point" or a permission prompt.

## Cause

Built-in tools are spread across several registries: `get_tool_definitions()` decides what the model sees, `CORE_TOOLS` decides default residency, the sync `execute_tool` and async `execute_tool_async` dispatchers decide what runs, and `PermissionManager::is_read_only_tool` decides auto-approval. Missing the definitions entry hides the tool; missing the async branch makes it unexecutable; missing the read-only entry turns every read into a prompt.

## Fix

When adding an on-demand built-in tool:

1. Push its `definition()` in `get_tool_definitions()` and give it a `summary`.
2. Leave it out of `CORE_TOOLS`; `default_loading` then yields `{enabled:false, on_demand:true}`.
3. Add an explicit rejection in the sync `execute_tool` and a branch in `execute_tool_async`.
4. Add the name to `is_read_only_tool` if it only reads.
5. Test both `customization.loading(name)` and `loadable_tool_lists(...)`.

## Verification

`cargo test -p deepseek-code-core --lib tools::ocr` asserts the tool is not core, is on-demand, appears in the loadable catalog and exists in the runnable definitions. `crates/core/tests/ocr_tool.rs` calls it through `execute_tool_async` and gets OCR text for a cropped cached image.
