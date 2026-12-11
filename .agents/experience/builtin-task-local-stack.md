---
name: builtin-task-local-stack
description: When a core debug test overflows the default stack while the tool loop runs a built-in tool.
---

## Symptom

`bash_coaching_is_a_separate_reminder_on_both_protocols` aborted the entire core library test process at the repository's 16 MiB stack setting.

## Cause

`run_builtin_inner_with_id` passed `execute_builtin_tool` by value through five nested task-local scopes. In the Linux debug build, `rustc -Zprint-type-sizes` showed a 43,400-byte tool future and a 1,392,904-byte outer scope. Boxing only the outer scope did not avoid the stack temporaries used to construct it.

## Fix

Heap-pin the tool body before handing it to `approved_auto_call`. Keep the same scope order and pin the smaller outer future locally so the sandbox question loop can poll it repeatedly.

## Verification

With `RUST_MIN_STACK` and `DEEPSEEK_CODE_SANDBOX_MODE` unset in the invoking environment, `cargo test --locked -p deepseek-code-core --lib -- coaching` passed all 19 matches, including the two-protocol regression. On x86-64, the debug poll function's local stack reservation fell from `0x2a2d10` to `0x12ce0` bytes (`objdump -d` on `run_builtin_inner_with_id`'s async closure).
