---
name: system-prompt
description: 修改系统提示词、首条消息的提醒顺序或 Anthropic 缓存边界时读。
paths: crates/core/src/prompt/**, crates/core/src/native_engine/engine_core.rs, crates/core/src/performance/mod.rs
symbols: QueryEngine::prepare_turn, compose_customized, static_sections, first_message_reminders, cache_blocks, apply_prompt_cache
verified_at: 39c1c263ff5a371a7e40cd4cb9ee84e17b28a4bc
---
## 职责

组装请求时有两处不同的上下文：系统消息说明助手如何工作；首条用户消息承载会话开始时的项目资料。要判断一段文字该放哪，先看它会不会随项目或会话改变。

## 入口与流程

1. `native_engine/engine_core.rs` 的 `QueryEngine::prepare_turn` 读取当前模式、定制设置和记忆开关，将模式指引及请求附加说明传给 `prompt/mod.rs` 的 `compose_customized`。
2. 默认由 `static_sections` 依次拼身份、编码工作规则、行为规则及记忆指引（只含启用的作用域）。非空的 Replace 替换内置段，Append 在内置段后追加；请求附加说明放在最后的 `additional_instructions` 中。
3. `first_message_reminders` 按固定顺序收集存在的块：经验 → 项目知识 → 可加载工具 → 可用技能 → 内联技能 → 环境 → 常驻索引与个人资料 → 日期 → Git → 会话来源 → 已调用技能。项目规则另入系统消息。项目知识在 `prompt/knowledge.rs` 首次生成时按执行器提供的编辑工具写引导语，此后复用冻结块。
4. `performance/mod.rs` 的 `apply_prompt_cache` 调 `prompt/mod.rs` 的 `cache_blocks` 识别内置前缀，转成 Anthropic 文本块：静态块加 `cache_control`，动态尾部不标记。无法识别且至少 4096 字节的系统文本走整块标记的后备分支。

## 不变量与坑

- `environment_section` 的缺失程序列表按 Bash 工具配置的默认 shell 判断：Brush 内建 `rg`，外部 shell 才需要在 `PATH` 上找到它。单次调用可以覆盖默认 shell，所以 `BashCoachingState::append_missing_command_notice` 以错误结果里的 `shell` 为准。
- `tool_loop/catalog.rs::request_system_prompt` 在无交互宿主时追加不应提问的提示；首条消息的按需工具清单和逐请求工具定义仍按相同的加载设置处理 `AskUserQuestion`，不因宿主能否应答而改变。
- `history_replay.rs::prepare_summary_request` 优先使用进行中的请求头或已完成请求的快照。没有请求头时需重建普通请求，`prepare_turn` 对 Browser 的默认加载策略仍检查 dsb 健康状态；只探测，不创建浏览器任务。

`cache_blocks` 按文字和分隔符识别前缀，不是按标题模糊匹配。改变段间空行也可能让提示词落到后备分支。不要把每轮变化的卡片或工具清单重新拼到首条消息里；变化提醒属于当前用户消息，不是新的静态段。

## 改动时一起改

改内置段时一起核对 `static_sections`、`cache_blocks` 和 `apply_prompt_cache`。改会话提醒时一起检查 `SessionReminders`、`first_message_reminders` 与 `native_engine/delegation.rs` 的前台子会话路径，不要只改主会话。

## 测试

core 库过滤器 `static_sections_become_cached_blocks`、`cache_marks_static_system_blocks`、`first_message_reminders_keep_the_stable_order` 分别检查段、缓存标记和顺序。CLI 的 `--test hooks_security experience::` 检查两种协议实际发出的首条消息以及恢复后的字节稳定性。
