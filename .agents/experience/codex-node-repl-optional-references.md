---
name: codex-node-repl-optional-references
description: Optional Sky docs and plugin cache access must not gate paths preflight for a complete JS runtime.
---

## Symptom

`launch.py paths` raises `PermissionError` instead of returning the valid `node_repl` path when optional Sky docs or the Codex plugin cache cannot be inspected. The documented installation then stops before registering JS.

## Cause

`paths` builds one JSON object with required runtime information and optional references. Directory enumeration and file status checks can raise a permission error, not just return an empty list or false.

## Fix

Represent inaccessible optional references as `null`. Preserve errors for missing or inaccessible **required** runtime components; no permission change is necessary.

## Verification

`test_paths_reports_runtime_even_when_optional_references_are_inaccessible` failed with `PermissionError` before the fix. After the fix the Windows and WSL launcher suites returned the validated runtime with all three optional references set to `null` in this fixture.
