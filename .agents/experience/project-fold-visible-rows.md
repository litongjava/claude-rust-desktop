---
name: project-fold-visible-rows
description: Agent center project headers and tasks must share a visible row index so folding cannot select or resume a hidden session.
---

## Symptom

The agent center originally drew project headings between tasks, but navigation only counted tasks. Treating a heading's screen position as a task index would let Enter resume a session when the user meant to expand the project.

## Cause

The renderer inserted headings after the selection had already been resolved against a task-only list. Hiding tasks in the renderer alone would leave keyboard selection, mouse hits, and refresh using different positions.

## Fix

Build one ordered list of visible project and task rows. Use it for selection, drawing, mouse hits, and resume. Key folded projects by project identity, not the displayed basename. Keep counts based on matching tasks before folding.

## Verification

`folded_projects_hide_only_their_tasks_and_never_resume_a_hidden_session` covers two distinct projects with the same basename. In a macOS PTY, collapse both groups with the keyboard and mouse, switch filters and flat view, expand one group, then preview and resume its child. Confirm the scoped `/subagents` view folds too and redirected `dcl agents` still lists every task.
