---
name: applypatch-unread-target
description: Explain how to recover from an unread ApplyPatch target in the actual model-facing error.
---

## Symptom
A model attempts to patch an existing file and gets a path followed by “File has not been read yet”, without an instruction for the next tool call.

## Cause
The session database checks its own file-read stamps. Its error is separate from the in-memory edit guard, so changing only the in-memory wording does not change the error returned by a normal CLI session.

## Fix
Put the `Read` prerequisite before the patch grammar and in the Code prompt. Have the database guard tell the caller to use `Read` on the named file in the same session. Keep the guard: creating a new file needs no read, but changing an existing file does.

## Verification
`cargo test --locked -p deepseek-code-cli --test tools_cli unread_patch_tells_the_model_to_read_the_file_before_retrying` checks the actual tool definition and error in requests received by a local mock, then reads the target and successfully retries the same patch.
