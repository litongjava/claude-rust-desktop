---
name: uppercase-opaque-key-env-misclassification
description: A provider panel rejects a literal all-uppercase API token as an unset environment variable.
metadata:
  type: project
---

## Symptom

In `/provider` → add a connection, entering a valid provider token and pressing Enter
shows `Could not fetch models: API key is not set in this terminal; enter a model ID
manually or set the environment variable` even though the key was typed into the key
field.

## Cause

`interactive_config::parse_credential` classified any all-uppercase alphanumeric value
as an environment-variable name. Some providers issue opaque tokens that are 32 or more
uppercase letters and digits, so the token was treated as an unset variable and
`effective_api_key` returned `None` before any HTTP request.

## Fix

`looks_like_secret` now treats a 32+ character all-alphanumeric value containing a digit
as a literal key, including all-uppercase tokens. Explicit `env:NAME` still forces an
environment reference.

## Verification

`provider_panel::tests::uppercase_literal_key_fetches_models_from_local_endpoint`
serves `/v1/models` from a loopback axum server and asserts the request carries
`Authorization: Bearer <literal>`. The ConPTY provider-panel driver also entered a
40-character uppercase/digit token through the real form and reached the fetched-models
screen. `interactive_config::tests::provider_answers_accept_keys_or_variable_names_and_fix_deepseek_urls`
covers the credential parser directly.
