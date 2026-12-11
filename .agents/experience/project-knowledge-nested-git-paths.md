---
name: project-knowledge-nested-git-paths
description: A knowledge card in a workspace below the Git root misses dirty paths or counts a committed-and-dirty file twice
---

## Symptom
Stale counts can be correct at the Git root but wrong when `dcl -C` selects a subdirectory of that repository.

## Cause
`git status --porcelain=v1 -z` returns repository-relative paths even when invoked in a subdirectory. `git diff --relative --name-only -z` returns paths relative to the selected directory. Comparing those strings directly uses two different names for one file.

## Fix
Strip `git rev-parse --show-prefix` from status paths, keep diff paths workspace-relative, and take the set union before matching card globs. Use `-uall` to count individual untracked files instead of parent directories.

## Verification
The `committed_dirty_and_untracked_changes_watch_and_map_reasons` core test starts in a nested workspace, commits a change, edits that file again and adds a second, untracked file. The card reports two files, not one or three.
