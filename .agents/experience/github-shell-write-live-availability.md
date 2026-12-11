---
name: GitHub shell routing uses the live tool catalog
description: Check the session's GitHub and ToolLoad switches at both permission checks before redirecting a shell write.
---

## Symptom

A permission refusal can tell the user to switch from Bash to a GitHub tool that their session cannot call or load.

## Cause

The built-in registry includes tools that are off for the current session. Shell approval also has a hard-denial recheck, so consulting the session catalog at only one decision point is insufficient.

## Fix

Supply the same live availability check to the initial decision and the approval recheck. Use the effective customization, agent allowlist, loader and loaded tools; consult them only when a covered shell write would otherwise be refused.

## Verification

`cargo test --locked -p deepseek-code-core --lib github_write_permissions_follow_live_session_tool_switches` tests both decisions as tool and loader availability change, without executing `gh`.
