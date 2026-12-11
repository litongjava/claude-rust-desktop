---
name: Build progress in long Bash previews
description: Cargo compilation rows filled the head of the model preview and crate names containing error consumed the omitted-line index.
---

## Symptom
The model saw dependency compilation in place of warnings and test results. The hidden-line index even quoted `Compiling thiserror`, although the crate compiled normally.

## Cause
The renderer took byte-limited head and tail slices before identifying progress. Independently, the bounded pipe excerpt collector matched `error` inside package names. Filtering the final text alone could not recover an index slot or a test footer already lost at the tool-level cut.

## Fix
Recognize package-manager records before allocating either budget. Fold runs only in the long Bash model preview, map literal spans back to the original stream, and carry bounded verbatim test footers across capture gaps. CR redraws can share a source line with a real failure; an indented `|` on a regular line can be part of a Rust diagnostic. Keep the saved stream independent of this rendering.

## Verification
The five `bash_build_progress` tests cover three suites with intervening diagnostics and an unchanged saved file, source line numbers across a capture gap, CR redraws and HTTP errors, package-manager syntax, and byte-identical short or ordinary bodies. The long-command regression selection in `docs/cli-regression-tests.md` also exercises preview bounds, spill recovery and the model/SDK boundary.
