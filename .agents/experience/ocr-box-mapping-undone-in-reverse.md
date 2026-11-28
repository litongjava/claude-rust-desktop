---
name: ocr-box-mapping-undone-in-reverse
description: OCR boxes were shifted vertically whenever letterbox padding and a resize ratio combined, because padding must be undone before rescaling.
metadata:
  type: project
---

## Symptom

On a very wide screenshot (2400×180, aspect ratio above 8) the reported box coordinates sat too low by `pad_top * ratio`, while the recognized text itself was correct. Images with ratio 1.0 and no padding hid the defect.

## Cause

RapidOCR records preprocessing operations (`preprocess` resize, then `padding_1`) and undoes them in reverse: subtract the pad offset first, then multiply by the resize ratio. The Rust port multiplied first and subtracted afterwards, which is only equivalent when `ratio_h == 1.0` or `pad_top == 0`.

## Fix

In `map_boxes_to_original`, apply `y -= pad_top` before `x *= ratio_w` / `y *= ratio_h`. The crop itself already uses padded-image coordinates, so only the reported quads were affected.

## Verification

`cargo test -p deepseek-code-ocr-worker geometry::tests::box_mapping_removes_padding_before_rescaling` encodes the numeric difference (60 vs 70). End to end, the 2400×180 image is recognized exactly and the 420×1400 tall image keeps all four lines; a 24 px-tall strip lost one character, which is a resolution limit rather than a mapping error.
