---
name: ocr-worker-crop-scale-response-contract
description: A cropped or upscaled OCR request must be budgeted before allocation and answer in source-image coordinates
metadata:
  type: project
---

## Symptom

`OcrImage(path, region, scale: 2)` on a 1200×1000 region failed with
`limit_exceeded` after the worker had already allocated the upscaled image and
the detection tensor. Cropped results also returned line quads relative to the
crop, so a quad could not be reused as the next `region`.

## Cause

`Pipeline::recognize` validated only `MAX_PROCESSED_PIXELS` before the upscale
and checked `MAX_DET_PIXELS` after `det_input` had allocated and normalized the
tensor. The two budgets disagreed: 1200×1000 aligned to 2400×2016 is 4.8 MP,
which always exceeds the 4 MP detection budget. Separately, the worker mapped
quads back to the crop and reported the crop size as `width`/`height`, while
the protocol declares `Line.quad` and `region` in source-image pixels.

## Fix

- `geometry::det_input_size` computes the aligned detection size without
  allocating; `model::fit_scale` binary-searches the largest factor ≤ requested
  whose aligned input fits `MAX_DET_PIXELS`, and the response returns that
  effective `scale`. Only an image that cannot fit even at 1× is rejected, and
  that check happens before any allocation.
- `MAX_PROCESSED_PIXELS` was removed; the detection budget is the single limit.
- The worker offsets crop-relative quads by the effective region and reports
  the source image size, with `region` naming the crop. `OcrImage` notes when
  the effective scale is below the requested one.
- Region starts outside the image or zero width/height are rejected instead of
  being clamped to a one-pixel strip.

## Verification

- `cargo test --locked -p deepseek-code-ocr-worker` — 22 passed.
- `cargo test --locked -p deepseek-code-core --test ocr_worker_pipeline` — 10
  passed with the real worker; `--test ocr_tool` — 1 passed.
- `docs/cli-regression-tests.md` §I48 and `docs/ocr-ppocrv6-small-rust.md` §8.5
  describe the effective-scale and source-coordinate contract.
