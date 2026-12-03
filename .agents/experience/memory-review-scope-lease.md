---
name: memory-review-scope-lease
description: A parent execution lease does not deduplicate automatic archive reviews for global or project memories shared by multiple sessions.
---

## Symptom

Different writable sessions can encounter the same over-limit directory. A failed recommendation leaves its input intact and eligible on the next turn.

## Cause

The execution lease is per session incarnation, not per directory. It does not coordinate different sessions or remember which candidates a previous turn already reviewed.

## Fix

Before starting a typed review child, hold a nonblocking OS lock keyed by the canonical directory. Record a digest of the ordered, versioned candidates under the lock. Release on drop; the unchanged digest has a five-minute cooldown, while changed contents can receive a new review immediately.

## Verification

`cargo test -p deepseek-code-core --lib memory_maintenance` covers lock contention, unchanged-snapshot cooldown, changed-snapshot admission, exact indices, and a tool-free child that cannot run when Agent is denied.
