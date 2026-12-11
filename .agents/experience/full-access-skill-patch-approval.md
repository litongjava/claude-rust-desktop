---
name: full-access-skill-patch-approval
description: ApplyPatch prompts on workspace skill files in full access, and the steering host reports an unrelated allowlist failure.
---

## Symptom
`--print --yolo` can patch ordinary files but declines a patch to `.agents/skills`, saying the tool is outside the allowed tools.

## Cause
ApplyPatch checks every resolved path at permission review and again before writing. Its protected-metadata check did not consult the live bypass mode. The engine discarded the path-specific confirmation reason when approval failed; the steering script described every unanswered request as an allowlist miss.

## Fix
Use the trusted mode in the shared per-path check, after explicit rules and filesystem preflight. Preserve the reason a prompt was needed as well as why the host refused. Only the ordinary default prompt for a call missing a launch grant identifies it as outside the run's allowed tools.

## Verification
`cargo test --locked -p deepseek-code-cli --test tools_cli apply_patch_tool::` checks actual skill file bytes with `--print --yolo`, `ask` and `accept-edits`; a separate ordinary patch in `ask --allowed-tools Read` verifies the distinct diagnostic. `--test sessions_misc sdk::apply_patch_permissions` covers host decisions and cancellation.
