---
name: tool-loop
description: 修改双协议的工具调用、并发调度、耗时事件或结果提醒时读。
paths: crates/core/src/native_engine/tool_loop.rs, crates/core/src/native_engine/tool_loop/**
symbols: continue_openai, continue_anthropic, tool_batches, execute_tool_batch, dispatch_tool_call, execute_builtin_tool, CardHints::for_result
verified_at: fbb0109d679c287416f467138640f9bd9016f99a
---
## Responsibility

执行器把模型的一轮工具请求转成有序结果，再让模型继续作答。协议不同，但调度、权限和内置工具执行不能有两套语义。以下文件均在 `crates/core/src/native_engine/tool_loop/` 下。

## Entry points and flow

1. `openai.rs::continue_openai` 和 `anthropic.rs::continue_anthropic` 解析各自协议的调用。`calls.rs::tool_batches` 只合并相邻且标为并发安全的调用；不安全的调用独占一批，不跨越它重排。
2. `execute_tool_batch` 委派给 `run_tool_batch`。单调用或含 `CrpRunTest` 的批次走串行路径。多调用的并行路径依次准备每次调用，只有获准执行的内置工具本体并发运行；并发数受 `max_tool_concurrency` 限制，结果按原顺序完成和记账。
3. 准备期间，`dispatch.rs::dispatch_tool_call` 处理硬拒绝、工具许可和各类专用分支。已处理的调用返回 `CallStep::Finished`；待执行的内置调用返回 `CallStep::Builtin`，执行阶段由 `builtins.rs::execute_builtin_tool` 及具体工具实现处理。
4. `execute_tool_batch` 收到结果后，只为成功结果调用 `project_knowledge/hints.rs` 的 `CardHints::for_result`。提示加在输出末尾；MCP 还要追加到模型可见的内容。协议循环按各自格式送回结果。

## Invariants and pitfalls

`ToolBodyDuration` 只在并行路径为实际运行的内置本体发出；它不是每次调用必有的事件，也不含等待审批的时间。原始协议调用 ID 与本地事件、落库使用的调用标识用途不同。`coaching.rs` 的 `BashCoachingState::build_turn_reminder` 用来提醒重复或低效的调用，作为独立提醒发送；不要把它和追加在单个结果末尾的知识卡提示混在一起。

## Change together

改调用或结果格式要同时核对两个协议的循环。改并行分类要同时看批次边界、串行准备和完成顺序；改提示要检查普通输出和 MCP 输出，以及恢复后是否重复。

## Tests

core 库过滤器 `parallel_tool_tests` 检查批次调度，`bash_coaching_is_a_separate_reminder_on_both_protocols` 检查独立提醒。`project_knowledge::tests::session` 检查提示上限和去重；CLI 的 `--test hooks_security experience::knowledge::` 检查双协议的工具结果和恢复。
