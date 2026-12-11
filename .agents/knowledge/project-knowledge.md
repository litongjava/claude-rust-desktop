---
name: project-knowledge
description: 修改项目知识的扫描、过期诊断、首条提醒或工具结果提示时读。
paths: crates/core/src/project_knowledge/**, crates/core/src/prompt/knowledge.rs, crates/cli/src/doctor_commands/knowledge.rs, crates/cli/tests/hooks_security/experience/knowledge.rs
symbols: scan_with_symbols, render_report, card_staleness, CardHints::for_result, first_message_reminders, execute_tool_batch
verified_at: fbb0109d679c287416f467138640f9bd9016f99a
---
## Responsibility

知识卡记录一个区域如何跨文件工作，不替代单个故障的经验或符号查询。`project_knowledge/` 只读仓库；Agent 根据引导语自行维护文件，扫描、注入和 doctor 都不会修写卡片。

## Entry points and flow

1. K1：`crates/core/src/project_knowledge/mod.rs` 的 `scan_with_symbols` 扫描工作区根与一级子目录，拒绝符号链接、超限或无法解析的文件，同名卡优先用根目录版本。`parse.rs` 区分卡片的 `paths` 模式与概览地图的实际路径。`git.rs`、`stale.rs` 检查提交基准、已提交及工作区变更、地图引用；基准不明不能算新鲜。
2. K2：`prompt/knowledge.rs::prepare` 在启用且有外部工作区时扫描。`Turn::finish` 首次用执行器的工具目录渲染引导语并冻结整个块；没有可用知识也冻结为空。`prompt/mod.rs::first_message_reminders` 把块放在经验之后。存在概览时注入正文和地图状态，否则给出创建指引和有预算的卡片索引；都不发送卡片正文。
3. 同一会话后续真实用户回合只推进变化基线：新增卡显示索引行，删除卡显示名称，`Overview updated:` 只列新增或改写的正文行。历史重放不消耗变化。首次提醒不会因文件增删、工具切换或恢复而重写。
4. `native_engine/tool_loop/calls.rs::execute_tool_batch` 让 `hints.rs` 的 `CardHints::for_result` 从成功的 Read、Grep、Glob 或 CodeGraph explore 结果提取工作区路径；每个结果最多提示三张，已读或已提示的卡按会话记录，恢复后继续去重。

## Invariants and pitfalls

`watch` 与 `paths` 用来匹配变化；区域列表写相对路径，不写 glob 或 Markdown 链接。`scan_with_symbols` 可接受符号存在性探针；普通 `scan` 不查询 CodeGraph，doctor 的 `fresh` 不是符号核验。关闭开关不抹掉旧会话已冻结的首条提醒。

## Change together

改渲染预算时同步检查 `render.rs` 的整行裁切和索引行 token 估算。`crates/cli/src/doctor_commands/knowledge.rs::report` 使用同一份扫描；`--strict` 检查过期概览与跳过的 Markdown，不要求空仓库先有概览。修改冻结文件或提示状态时，同时检查主会话、前台子会话、重放及会话文件清理。

## Tests

core 库过滤器 `project_knowledge` 覆盖解析、基准、路径失效、预算、冻结及提示去重。CLI 用 `--test hooks_security experience::` 核对首条用户消息和恢复后工具结果的实际内容；仓库文件用 `dcl doctor knowledge --strict` 检查。
