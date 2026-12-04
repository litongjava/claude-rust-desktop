---
name: ocr-rec-input-halved-normalization
description: PP-OCRv6 recognition returned only blanks and the worker reported no_text because the rec tensor was normalized at half strength.
metadata:
  type: project
---

## Symptom

The Rust OCR worker detected four correct text boxes, but every recognition result was empty. `rec-debug` showed the top-1 class at the first five time steps as blank with probability ≈0.99, and the pipeline returned `no_text`.

## Cause

The rec input was scaled as `value / 255.0 - 0.5`. The reference pipeline normalizes with mean and std both 0.5, which is `(value / 255.0 - 0.5) / 0.5`, i.e. `value / 127.5 - 1.0`. At half strength every pixel sits near the distribution center, and the CTC head collapses to blank.

## Fix

Normalize rec crops with `f32::from(pixel) / 127.5 - 1.0`, then pad on the right with `0.0` in the normalized domain. The detection path already used `/127.5 - 1.0`, which is why det boxes looked correct while recognition was empty.

## Verification

`crates/ocr-worker` on the generated 1000×320 screenshot returns four lines with confidence 0.974–0.995, including `Error E0425: 编译失败` and `C:\src\lib.rs:42`. `cargo test -p deepseek-code-core --test ocr_worker_pipeline` asserts the same strings through the subprocess service.
