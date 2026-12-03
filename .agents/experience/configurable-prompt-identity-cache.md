---
name: configurable-prompt-identity-cache
description: A configurable identity must still match the built-in prompt structure; on Anthropic agent requests the first block need not carry its own cache marker.
---

## Symptom
A renamed assistant can show the right name in the prompt while losing the usual system cache boundaries. Conversely, a wire test that requires `cache_control` on the identity block fails even for a correctly composed prompt.

## Cause
`prompt::cache_blocks` recognizes a built-in prompt by its sections, starting with the identity. Matching a literal product name no longer works once the name is configurable. After that match, `performance::apply_conversation_cache` reserves one of the four Anthropic breakpoints for the last user block by removing the identity block's marker. The next system breakpoint still covers the identity prefix.

## Fix
Match the identity sentence around a normalized single-line name and verify the remaining built-in sections before treating a prompt as cacheable. In wire tests, compare the full breakpoint layout for default and custom names, not just the first block.

## Verification
`assistant_name_applies_only_to_builtin_identity_and_keeps_cache_boundaries` covers both names and rejects a bare identity sentence. Two requests from a built `dcl` to a local Anthropic fixture, each with appended text, had the configured first line, system markers `[false, true, true, true, false]`, and an ephemeral marker on the last user block. This verifies the request shape, not a provider-side cache hit.
