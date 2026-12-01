---
name: compact-context-queue-error-hides-validation
description: CompactContext can report queue compaction failed with sqlite extended code none when its 30% context validation rejects the request, because only the outer write-boundary error is shown.
---

## Symptom
`CompactContext` returns `queue compaction failed ... sqlite extended code none` after about 1 ms. No summary model request or queued compaction follows, which can look like a SQLite failure.

## Cause
`compaction_requests::validate` runs inside the session write and rejects context below 30% with an `anyhow` validation error. `write_boundary_context` then adds the queue-compaction context and prints `none` because the chain contains no `rusqlite::Error`. The tool handler uses `error.to_string()`, so the useful inner validation message is omitted. A recent-compaction boundary is a separate validation branch.

## Fix
`CompactContext` now formats failures with `{error:#}` instead of `error.to_string()`, preserving the write-boundary context and the inner validation reason. The regression test `compact_context_reports_the_validation_cause` covers a real session-backed call at 20% of the window and requires both the queue-compaction context and the 30% validation message.

## Verification
For session `59471110-22fe-40ed-a628-a5a903428d13`, the persisted messages and tool calls reconstruct to 277,544 active-history bytes at the failed turn. `active_history` divides by three and rounds up, giving 92,515 tokens against a 1,048,576-token window: the validator's integer percentage is 8. There was no earlier compact boundary, and the keep text was nonempty and below 2,000 characters. The failed-turn trajectory separately recorded a 1,048,576 window and completed model requests, confirming that summary generation was never reached.

The new regression failed before the fix with only the outer queue-compaction message and passed afterward. The `compaction_requests` and `tool_loading` core regressions, the Worker tool-loading integration test, and the CLI queued/manual compaction integration tests also passed. One unrelated hot-switch HTTP test timed out in the broad parallel run and passed when rerun alone.
