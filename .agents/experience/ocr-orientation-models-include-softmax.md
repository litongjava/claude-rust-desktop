---
name: ocr-orientation-models-include-softmax
description: Official PP-LCNet orientation ONNX exports already end in Softmax; applying softmax twice silently pins both optional stages below their 0.90 threshold.
---

## Symptom

`PP-LCNet_x1_0_doc_ori` and the two text-line classifiers never rotated anything in
real use, although their raw outputs looked confident. A synthetic logits test passed.

## Cause

`classify::top_class` always applied Softmax. The exported graphs already contain a
final Softmax, so `0.997` became roughly `0.474` for four classes (and `0.727` for two),
below the `0.90` acceptance threshold. Unit tests used raw logits such as `[0, 8, 0, 0]`,
which is not the real output shape.

## Fix

Detect an existing probability distribution first (`len >= 2`, every value finite in
`[0, 1.001]`, `|sum - 1| <= 1e-3`) and return the raw argmax probability; otherwise run
Softmax over logits. Tests must cover both `[0.001, 0.997, 0.001, 0.001]` and a raw-logit
input. The two text-line exports also need separate preprocessing: `160x80` + ImageNet
mean/std versus `192x48` aspect-preserving right-zero-padded + `0.5` mean/std.

## Verification

`cargo test --locked -p deepseek-code-ocr-worker` covers
`top_class_keeps_a_softmaxed_output_unchanged`, `a_softmaxed_output_still_triggers_the_rotation`,
both `ClsModelKind` preprocessors, and `resize_short_center_crop`. The optional ONNX files
were not installed, so the real model files remain unverified end to end.
