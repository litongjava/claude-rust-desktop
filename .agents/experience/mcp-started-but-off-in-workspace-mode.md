---
name: MCP started but disabled in the workspace mode
description: A successful stdio probe and an enabled server definition do not prove the current dcl mode exposes the server to the model.
---

## Symptom

After `dcl mcp add`, the server can answer a standalone probe and the worker can report starting it, yet `/mcp` shows `disabled · off`. An apparent model-driven use of the server may actually be a Python subprocess.

## Cause

`mcp-servers.json` registers the server globally. A workspace mode with a selected MCP list in `config/modes.json` excludes newly registered IDs until they are selected. Hot reconciliation can start a globally enabled server; the panel and the model tool catalog apply the mode filter separately. A direct stdio probe does not exercise either filter.

## Fix

Check `/mcp state <server>` in the affected workspace. If use in that mode is intended, `/mcp enable <server>` selects it for the mode and restores its exposure setting. Reloading or reconnecting is not a substitute for selecting it. Do not use a subprocess as a fallback for a mode-disabled server.

## Verification

For the reported case, compared the registered `enabled` flag, worker startup notice, panel state, session tool calls, and both sides of the proxy's Responses exchange. The device-list request had no qualified Mobile MCP tool; the upstream response and the client both used `Python`. The mode file was modified after the request, so its current workspace mapping is not proof of the historical mode name. To verify an enable operation, check the next model request (or deferred tool listing for on-demand exposure) and a native `mcp__<server>__<tool>` call; a successful standalone probe is insufficient.
