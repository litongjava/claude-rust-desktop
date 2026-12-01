---
name: provider-protocol-selection-must-persist
description: A host-based protocol coercion silently rewrote an explicit OpenAI Responses choice for moark.com.
metadata:
  type: project
---

## Symptom

The user selected `OpenAI Responses` for a MoArk provider, but the saved provider
reloaded as `OpenAI`; the outer list showed `OpenAI` and the model's `api` was `null`.

## Cause

The provider panel briefly normalized every `moark.com` draft to `Protocol::OpenAI`
before fetch and save. That assumption was wrong: `POST https://moark.com/v1/responses`
with an empty body returns a validation error for `model`, so the endpoint exists. The
coercion discarded the user's explicit protocol choice and removed the stored
`builtinId: openai` / `api: openai-responses` markers.

## Fix

Do not infer a protocol from a provider host when the user selected one. Keep the
MoArk preset's default at `OpenAI` (Chat Completions), but let an explicit selection of
`OpenAI Responses` flow through `apply_protocol_to_provider`. The overview label already
comes from `Protocol::from_provider`, which reads the model's `api` first.

## Verification

`provider_panel::tests::moark_responses_draft_keeps_selected_protocol` saves a MoArk
draft with Responses and asserts `models[0].api == "openai-responses"`,
`settings.builtinId == "openai"`, and that reloading the draft returns Responses.
The ConPTY driver changed the real form to Responses, saved with Ctrl+S, and asserted
the overview row and the config file both showed Responses.
