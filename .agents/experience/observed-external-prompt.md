---
name: observed-external-prompt
description: An idle resumed terminal can display the next external turn's tools and answer without its question.
---

## Symptom

After `Session restored; waiting for input`, another process starts a turn in the same session. The observer displays the assistant's output but omits the user's question.

## Cause

The observer treated every stored prompt as already displayed when it noticed the execution lease. If the question had already been admitted, this suppressed it; if admission happened after the first check, the observer could miss it without checking again.

## Fix

Seed the observer with the message IDs actually shown by the history renderer. When the first assistant segment appears for a turn, look up the user message immediately preceding that segment in the selected conversation. Emit an unseen prompt before the segment's tools or text, using the message ID rather than its content for deduplication.

## Verification

The observer and resumed-history tests passed (14 tests), including consecutive questions with identical text. A two-process tmux test reproduced the omission with the previously installed CLI; in the fixed CLI the question appeared once in the resumed transcript before the first streamed text, and still appeared only once after the turn finished.
