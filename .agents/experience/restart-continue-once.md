---
name: restart-continue-once
description: Restart must pass a one-shot continuation to the replacement interactive process; --resume alone only restores history.
---
## Symptom
After Restart, the conversation is visible but the unfinished task waits for another input.

## Cause
An explicit --resume selects a session and intentionally does not start model work. Startup options can also be forwarded on later process transfers.

## Fix
Keep ordinary resume idle. Forward explicit auto_continue as --restart-continue to the replacement, invoke the existing /continue handler, and exclude the flag when rebuilding the next restart's arguments.

## Verification
With Windows ConPTY and a local mock, alternate `/restart --continue`, `/restart`, `Restart({"auto_continue":true})`, and `Restart({})` in one session. All four replacements resumed the same ID. Each opt-in emitted one continuation without input; each plain restart emitted none during the three-second observation window.
