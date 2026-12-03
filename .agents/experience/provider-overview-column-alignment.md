---
name: provider-overview-column-alignment
description: Provider overview rows drift left when protocol labels differ because each row concatenated its own summary.
metadata:
  type: project
---

## Symptom

Connected providers with `OpenAI Responses` and `OpenAI` showed the host, model count,
and key status at different horizontal positions. The shorter protocol pulled every
following column left.

## Cause

`provider_summary` returned one string with ` · ` separators, and the overview only
padded the provider name. Protocol labels have different widths (`OpenAI` vs
`OpenAI Responses`), so the remaining fields could not align.

## Fix

Render the overview as fixed-width columns: pad the name, protocol, host, and model
count cells with `UnicodeWidthStr` widths computed across the visible connected
providers and presets, then append key status. Presets use the same protocol and host
columns. Do not pad the final key column.

## Verification

`provider_panel::tests::overview_columns_align_across_protocols` renders one provider
with `OpenAI Responses` plus `4 models` and another with `OpenAI` plus `1 models`, and
compares display columns for protocol, host, count, and key. The ConPTY driver also
asserts those columns against the real overview screen. When asserting columns in Rust
tests, convert the byte offset from `str::find` with `UnicodeWidthStr::width(&line[..i])`;
the selected-row bullet is multibyte and shifts raw byte offsets.
