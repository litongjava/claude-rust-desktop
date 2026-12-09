---
name: mcp-install-click-preview
description: A visible click hint on McpInstall must open its input and receipt in both CLI tool layouts.
---

## Symptom

The default layout showed a single McpInstall row with a click hint, but clicking it still hid the arguments and outcome. The compact layout opened the whole call.

## Cause

`disclosure_hint` ignored hints outside the compact layout. Scrollback therefore treated a click on the default header as a request to expand only its title, not its body.

## Fix

Recognize the McpInstall disclosure in both layouts without changing default diff previews. Build the expanded input from the submitted arguments, not the installation receipt; mask environment and header values before formatting.

## Verification

`cargo test --locked -p deepseek-code-cli --bin dcl mcp_install_click_reveals_submitted_inputs_then_result_in_both_layouts` exercises opening and closing successes and failures in each layout. It parses the displayed JSON and checks the result separately.

In an isolated terminal, single-click the title while the turn is running and again after `--resume`. In each case the first click shows the masked input before the receipt, and a second single click hides both. Separate the two clicks by more than 500 ms: a rapid double click on the same text is the terminal's copy gesture.
