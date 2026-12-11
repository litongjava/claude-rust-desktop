---
name: bash-output-preview
description: 修改 Bash 长输出、构建进度折叠、遗漏行摘要或原始输出找回方式时读。
paths: crates/core/src/tools/bash_*.rs, crates/core/src/native_engine/command_output_summary.rs, crates/core/src/native_engine/model_tool_output.rs, crates/core/src/performance/command_lines/**
symbols: model_tool_output, command_preview, bash_needs_spill, build_body, summarize, saved_bash_note
verified_at: fbb0109d679c287416f467138640f9bd9016f99a
---
## Responsibility

区分三份数据：进程实际写到 stdout/stderr 的字节、工具捕获的有限窗口、模型最终看到的预览。最后两份都可能缺内容，不能从预览的字符数反推原始命令的输出大小。

## Entry points and flow

1. `tools/bash_spill.rs` 的 `Pending` 为两个流分别收字节，短前缀先保存在内存，超过阈值才建临时文件。需要找回输出时 `save` 保留非空流到数据目录的 `cache/tool-outputs/`，记录每个文件实际保存的字节数及是否到达磁盘上限。
2. `native_engine/tool_loop.rs` 的 `model_tool_output` 进入 `native_engine/model_tool_output.rs` 的 `render`，把工具 JSON 转成模型文本。长命令另经 `command_preview` 综合捕获元数据、字节预算和摘要开关。`bash_needs_spill` 区分短输出、后台任务和需要保留的前台结果；`saved_bash_note` 按流给出恢复路径并注明是否完整。
3. 构建预览由 `native_engine/command_output_summary.rs::build_body` 在裁切前折叠相邻的同类进度行。识别规则在 `performance/command_lines/build_progress.rs`。超预算时优先为测试结论、诊断和两端原文留空间；`summarize` 用原始范围和行号说明哪些内容没显示。

## Invariants and pitfalls

折叠标记不是原文，不计入可见源字节，也不能推进行号。stdout/stderr 分开计数；无效 UTF-8、捕获本身的中间缺口都影响换算。保存的原始流和保存的已裁切模型文本不是一回事；文件达到磁盘上限时不应承诺「完整输出」。

## Change together

改预览预算或折叠规则时，一起核对 `build_body` 返回的可见范围、`summarize` 的遗漏统计和 `model_tool_output.rs` 的保存提示。不要为了缩短预览而改写 `bash_spill.rs` 保存的字节。

## Tests

core 库过滤器 `bash_build_progress_` 覆盖多组测试、错误行号和短输出；`bash_spill_tests` 检查恢复文件，`model_tool_output_command_lines_follow_unlabeled_stdout` 检查摘要不重复已展示的错误。
