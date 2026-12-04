---
name: ocr-wide-line-width-clamp
description: OCR dropped characters in wide terminal lines because recognition width was clamped to 1024 pixels instead of preserving each line's aspect ratio.
metadata:
  type: project
---

## Symptom

On the real 2200×1156 terminal screenshot, narrow paragraphs were recognized well but long prompt lines lost characters (for example "Now running" became "Now runing"). A 1900×20 line was affected even though its height was normal.

## Cause

`rec.rs` computed `batch_width` as `min(1024, 48 * max_aspect)`. A 1900×20 crop needs 48 × 95 = 4560 pixels to keep its aspect ratio; clamping to 1024 squashed it to 22%, so the CTC head saw merged glyphs and dropped characters. The reference pipeline pads to the widest proportional line and has no such hard cap.

## Fix

- `line_width(image) = ceil(48 * width / height)`.
- `batch_width = max(line_width)` across the batch, at least 320, with a 20,480 safety cap that a real line cannot reach (max working width 2016, min detected line height 5).
- Never stretch an individual line beyond its own proportional width; only padding grows.

## Verification

Unit tests `a_wide_terminal_line_keeps_its_aspect_ratio` (1900×20 → 4560) and `a_batch_uses_the_widest_line_without_stretching_others` pass. On the real screenshot, the previously mangled line now reads `Now running the release binary from origin/main.`; `cargo test -p deepseek-code-core --test ocr_worker_pipeline` still passes.
