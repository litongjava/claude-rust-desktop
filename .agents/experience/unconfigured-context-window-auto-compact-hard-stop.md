---
name: unconfigured-context-window-auto-compact-hard-stop
description: A provider model without context_window makes dcl assume 80k, over-estimate the request, fail automatic summary compaction, and stop the turn with a generic compaction message.
---

## Symptom
A long session on a provider model whose configuration has no `context_window` ends with:
`Automatic summary compaction failed. Resume and run /compact or select a model with a larger context window.`
The provider had just accepted a main request; requests after the tool results are never sent.

## Cause
The model had `context_window: null`, so `TokenCounter::get_model_context_limit` used its 80,000-token fallback. The session `message_trajectory` recorded `contextWindow: 80000` and `estimated_input_tokens: 83145` for the last completed request (instructions 8,101 + tools 19,657 + history 55,387), while the provider reported only 63,225 input tokens. The hard-stop capacity is `80,000 - 8,192 = 71,808`, so after the tool results the next request was judged too large. Automatic summary compaction was attempted against the same 80k assumption and failed; `ensure_request_fits` then reported the generic compaction failure. This engine-level auto-compaction path is not covered by request recording, so the inner HTTP/SSE or invalid-summary error was not persisted.

## Fix
Set the model's real `context_window` in the provider/model configuration instead of leaving it null. If the real limit is unknown, use a conservative value, lower `max_tokens`, and/or lower the autocompact percentage so compaction happens earlier. Recover an already-stuck session with `/compact`.

## Verification
`dcl config show` and `config/config.json` showed `context_window: null` for the model. Its session `message_trajectory` recorded `contextWindow: 80000`, `configured_context_window: null`, `estimated_input_tokens: 83145`, and provider `inputTokens: 63225`; the failed turn ended after the last successful request with no further recorded model request. The inner summary error was unavailable because that request was not recorded.
