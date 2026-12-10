---
name: Glob result paths relative to cwd
description: Glob listed the absolute workspace prefix on every line sent to the model.
---

## Symptom
Glob repeated the working directory on every local match, even in later model requests that replayed the result.

## Cause
Glob formatted walk paths directly, unlike Grep. Model projection already emitted only `content`; changing projection would not remove prefixes embedded in that text.

## Fix
Format search results relative to the session cwd, not the walk root. Keep external paths absolute, including when a `..` search root reaches a sibling, and retain brush's slash convention. Glob's `files` array uses the same paths: `dc-glob` prints them for the current shell and does not reopen them from another directory.

## Verification
The core `tools::search model_tool_output model_projection` filters passed, including scoped local paths, absolute and relative external roots, Windows separator formatting, and model output without a duplicate file list. Both `diagnostics` CLI cases matching `cli_session_and_compaction_headers_match_database` passed using Glob.
