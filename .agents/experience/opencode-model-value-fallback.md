---
name: opencode-model-value-fallback
description: Storing OpenCode model limits for runtime fallback needs the full /inference/v1/models catalogue, and supports_vision must become Option<bool> so an unset value can inherit instead of defaulting to true.
---

## Symptom
A provider model configured with `context_window: null` fell back to a conservative 80k window, so a session ended with `Automatic summary compaction failed ... select a model with a larger context window` even though the endpoint accepted a much larger request. Model capability fields also could not inherit catalogue values.

## Cause
- The full OpenCode catalogue is `https://opencode.ai/inference/v1/models` (110 models, no auth). `https://zen/v1/models` returns 71 with a key and 110 anonymously, and `https://inference/go/openai/v1/models` returns 36. Those are plan-scoped subsets; the Go list also contains models absent from the keyed Zen list. Treating any subset as complete drops models.
- `ModelConfig.supports_vision` was `bool` with `#[serde(default = "default_true")]`, so "not configured" and "explicitly enabled" were the same value; a catalogue lookup could never tell when it was allowed to supply the answer.
- `crates/core/src/config/mod.rs` and `crates/core/src/native_engine/provider_manager.rs` each define their own `ModelConfig`. Editing one leaves the other serializing the old shape, and the Desktop bridge maps between them.

## Fix
- Store the union of `/inference/v1/models` and the Go endpoint in `src/data/opencodeModels.json`, embedded with `include_str!` in `crates/core/src/native_engine/opencode_catalog.rs`; regeneration lives in `scripts/sync-opencode-models.mjs` (reads `OPENCODE_API_KEY`, never writes it). Re-running the script reproduces the committed file field for field.
- Change `supports_vision` to `Option<bool>` in both config structs with `#[serde(default, skip_serializing_if = "Option::is_none")]`, and resolve it (plus `context_window` and `max_tokens`) in `ModelConfig::with_context_default`, which both the provider manager and the session binding call. Explicit configuration wins; the 32k output cap is preserved.
- `[1m]` selections also pass through `with_context_default` so they keep the catalogue text/vision defaults while overriding the window.
- `validate_model_input` now classifies non-text content parts (`input_audio`/`audio`, `video`, `document`/`input_file`/`file`, and Gemini `inlineData`/`file_data` by media type) and rejects a part only when `opencode_catalog::accepts(id, kind) == Some(false)`. A model absent from the catalogue returns `None`, so the endpoint still decides; images keep the old behaviour and are never rejected from stale metadata.

## Verification
`cargo test -p deepseek-code-core --lib provider_manager` (6 passed, including fallback and explicit-override cases), `--lib opencode_catalog` (4 passed), `--lib token_counter` (1 passed), `--lib provider_input_tests` (2 passed: text and non-text kind enforcement), `cargo test -p deepseek-code-cli --bin dcl config::tests` (37 passed), `cargo check -p deepseek-code-cli --all-targets`, `cargo check -p deepseek-code-desktop --all-targets`, `npx tsc --noEmit`, and `npm run test:run` (742 passed). The regenerated JSON matched the committed file exactly and contains no credentials.
