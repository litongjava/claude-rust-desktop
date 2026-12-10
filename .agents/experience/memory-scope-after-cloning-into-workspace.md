---
name: Memory scope changes after cloning into the current workspace
description: Diagnose a worker's “Memory scope changed” error when the same directory becomes a Git repository mid-session.
---

## Symptom
A worker fails with `Memory scope changed; explicitly rebind the session before using memory` after a clone into the session's working folder. The outer session-write error has no SQLite extended code.

## Cause
The original session saved a memory key for an ordinary directory. Once `.git` exists, `memory/files/scope.rs` derives the key from the Git common directory instead. `FileMemory::from_session` rejects the new key under the same project ID to avoid silently switching project memory.

## Fix
Keep the existing session's directory scope when the saved project ID matches, its saved key is exactly the plain-directory key for the single canonical root, and Git resolves to that root's own `.git`. Do not rewrite the binding or move files. A new session still uses the Git key. External Git directories, changed roots, and unrecognized keys do not qualify. On builds without this fix, explicitly selecting the single working folder with `/cd` can switch to the Git scope but does not carry the old project notes across.

## Verification
The core regression `file_memory_in_place_clone_keeps_only_the_existing_session_binding` runs a local clone, refreshes the admitted prompt, updates a note using its pre-clone version, reopens the session, and checks that a fresh session cannot see that note. `file_memory_does_not_accept_a_git_directory_outside_the_bound_root` checks refusal without rebinding. The CLI test `memory_files::git_init_keeps_original_memory_on_resume_but_new_session_uses_git` verifies the post-tool request, resume, and new session against a local mock. On macOS the fixed CLI also opened the originally failing session with `memory files --session <id> list` and returned its saved key without retrying the user's task.
