---
name: compaction-completion-layout
description: A live automatic compaction can show only a history notice and statistics even though its completion report has already been saved.
---

## Symptom
After submitting a prompt, the terminal printed two plain lines about `/history` and the number of summarized messages, without the compaction divider or body.

## Cause
The live automatic path reduced the completion report to a notice string before the terminal could render it. The notice alone does not identify idle compaction. A native Responses compaction can run inside an active turn before its first ordinary model request. When the provider returns only an encrypted window, the exported Markdown may contain a completion notice rather than a readable summary.

## Fix
Keep the structured report for the local worker and terminal. Use the same row layout for live and saved compactions: statistics, export path (or `/history`), labeled divider, readable body, closing rule. After the threshold-start event, hold background notices until the closing rule is rendered; also release them on failure or interruption. Keep the legacy string notice for external clients.

## Verification
The CLI layout tests check the row order, idle label, missing export and export failures. `attached_worker_defers_background_notices_until_after_compaction` checks the start bullet, closing rule, FIFO notifications and interruption. The `compaction_accounting_matrix` integration test compares committed reports with mock provider requests and CLI/SDK output.
