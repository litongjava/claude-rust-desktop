---
name: codex-node-repl-windows-temp
description: The installed Windows Codex stdio server can list its tools even when its JS kernel cannot start under a relocated TEMP/TMP.
---

## Symptom

An isolated dcl probe discovers `mcp__node_repl__js`, but the first calculation returns “trusted Node process exited unexpectedly; kernel reset”. This is different from Sky import succeeding and window enumeration failing with a missing pipe or `spawn EPERM`.

## Cause

The MCP server answers discovery before its Node kernel is used. In the tested Windows Store build, moving the child’s temporary directories into the fixture workspace broke kernel startup; discovery alone did not exercise that path.

## Fix

Keep the real Windows profile and `TEMP`/`TMP` for the bundled, sandboxed child. Isolate the test through dcl’s `--data-dir`, `--coordination-dir`, a separate workspace and a loopback model endpoint. Keep the bundled `CODEX_CLI_PATH`; do not disable the sandbox or copy another session’s native pipe settings.

## Verification

With the real temporary directories and no Codex desktop process, the generated launcher passed ToolLoad, returned `fixture sum: 42`, and sent a known 69-byte PNG unchanged as the next OpenAI Chat `user` image block. The repeatable driver is `../dev-support/deepseek-code/codex-node-repl-20261202/acceptance.py`. This checks JS and image transport, not desktop capture.
