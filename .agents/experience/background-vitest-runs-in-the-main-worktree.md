---
name: background-vitest-runs-in-the-main-worktree
description: A background Bash task starts in the primary workspace, so full frontend runs can silently test the main checkout instead of the active worktree.
---

## Symptom

`npm run test:run` launched as a background task reported 116 files / 742 tests and a
green result, but neither new OCR progress test appeared in the log, and stack traces
named `deepseek-code\src\...` while the session was in `deepseek-code-ocr`.

## Cause

Foreground `Bash` keeps its working directory across calls, but an explicit background
task starts in the primary workspace (`deepseek-code`), not the worktree. The run tested
the main checkout, where the new files do not exist.

## Fix

Run full frontend suites in the foreground from the worktree, or pass an explicit
`cd <worktree> && npm run test:run` inside the background command. Cross-check the
summary count against `npx vitest list | grep <new file>` before trusting a full run.

## Verification

Foreground run in the worktree: 117 files / 758 tests passed, including
`src/components/OcrProgressBanner.test.tsx` and `src/features/streaming/ocrProgress.test.ts`.
