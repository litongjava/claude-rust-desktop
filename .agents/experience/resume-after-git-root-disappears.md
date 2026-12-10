---
name: Resume after a Git root disappears
description: A session still owns its conversation, but its saved Git project memory no longer matches the authorized workspace.
---

## Symptom
After a repository is split into child repositories or its `.git` is removed, `/resume` used to retain the wrong conversation and `--init-only --resume` failed with a session-write error and no SQLite extended code. This is the reverse of cloning into a previously ordinary directory.

## Cause
The host correctly refused to switch a session from the Git common-directory key to a plain-directory key without permission. Startup and prompt admission treated that refusal as a failure to open or write the conversation. Skipping just the startup check was insufficient: history replay could still inject a frozen index from the former project.

## Fix
Resolve conversation access independently of project memory. A valid binding that no longer matches pauses project memory without changing the saved key. Omit those project indexes from host-generated reminders, including frozen history, and reject managed project reads and writes. Do not infer the user's preferred child repository. To choose one, preview `dcl memory files --session ID rebind --project-path PATH`; only a matching `--confirm TOKEN` applies the selection.

## Verification
On macOS, `--init-only --resume` failed on the affected session before the fix and succeeded with a warning afterward. A preview for a child Git directory returned `applied: false`, and the saved memory settings were identical before and after both commands. Both `prompt_submit_stability::memory_scope_resume::` tests passed with `/usr/local/bin/dcl` as the actual child executable: terminal `/resume` and noninteractive `--print --resume` received and saved the next reply in the target session against a local HTTP endpoint. The requests kept the original conversation but contained no old or candidate project index; an unrelated HTTP 401 still failed.
