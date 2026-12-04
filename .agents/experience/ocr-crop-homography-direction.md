---
name: ocr-crop-homography-direction
description: OCR crops were uniform background because the perspective crop inverted a homography that already mapped crop pixels to source pixels.
metadata:
  type: project
---

## Symptom

Detection found the right boxes, but every recognition crop was a flat patch of the page background (mean pixel ≈35 on a dark screenshot), and recognition returned empty text for all lines.

## Cause

`homography_from_rect(quad, w, h)` solves for the transform that maps crop coordinates `(0,0)…(w,h)` onto the source quadrilateral. `crop_quad` then inverted it and sampled the source at the inverted position, effectively applying the mapping twice: crop pixel `(0,0)` sampled source `(0,0)` instead of the quad origin.

## Fix

Sample with the forward homography directly: for each crop pixel, compute `(source_x, source_y) = H · (x, y, 1)`, then bicubic-sample with replicated borders. Add a unit test asserting that a crop of `(10,5)…(29,24)` starts with the source pixel at `(10,5)`.

## Verification

`cargo test -p deepseek-code-ocr-worker geometry::tests` passes, including `crop_samples_the_requested_offset_region` and `homography_maps_the_unit_rectangle_to_the_quad`. End to end, the four lines of the generated screenshot are recognized exactly.
