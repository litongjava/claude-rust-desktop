---
name: webfetch-auxiliary-effort
description: A fresh process gets HTTP 400 on its first WebFetch summary for a model that cannot disable reasoning.
---

## Symptom
The first long page on GPT-6.2 Astra sends Responses `reasoning.effort: none`. It succeeds only after a second request at `low`.

## Cause
The summary tried `off` before looking at the model's capabilities. The process-local refusal cache could only help subsequent pages.

## Fix
Use the provider catalog's effort map, including the GPT-6 family floor for versioned proxy model IDs. Omit the parameter when a known model declares no floor. Probe and remember refusals only for unknown models.

## Verification
`cargo test --locked -p deepseek-code-core --lib web_fetch` captures the first Responses body for Astra, GPT-5.4, GPT-5.4 Pro and GPT-4.1; separate mock tests cover unknown-model rejection and reuse.
