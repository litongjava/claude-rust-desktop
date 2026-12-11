---
name: overview
verified_at: fbb0109d679c287416f467138640f9bd9016f99a
watch: Cargo.toml, crates/*/Cargo.toml, crates/*/src/lib.rs, crates/cli/src/main.rs, src-tauri/src/main.rs, src/App.tsx, package.json
---
## 项目是什么

DeepSeek Code 让模型在用户选定的工作区里读写代码、调用工具。终端 `dcl` 和桌面端 `dcd` 共用 Rust 引擎；换前端不应改变权限判定或会话记录的含义。

## 分层与依赖方向

`crates/cli` 直接使用 `crates/core`。桌面端从 `src/` 的 React 界面经 `src/api/` 请求 Bridge；HTTP 路由在 `crates/server/src/bridge/`，`src-tauri/` 提供桌面宿主。两条路径都把业务逻辑留在 core。`crates/computer-use/` 处理原生无障碍操作，`crates/toolscript/` 承载有界的 QuickJS 脚本执行。

## 主流程

1. CLI 在 `crates/cli/src/session.rs` 的 `Session::turn` 接收输入；需要 worker 时交给 `crates/cli/src/worker_frontend.rs` 的 `turn`。普通用户输入经 `crates/core/src/db/session_store/history.rs` 的 `SessionDb::admit_prompt` 写入会话，不等模型回复才保存。
2. `crates/core/src/native_engine/engine_core.rs` 的 `QueryEngine::prepare_turn` 读取工作区模式和提示词设置，调用 `crates/core/src/prompt/mod.rs` 的 `compose_customized`，组装首条消息的提醒并配置执行器。
3. `crates/core/src/native_engine/tool_loop/` 下，`openai.rs` 的 `continue_openai` 或 `anthropic.rs` 的 `continue_anthropic` 发送请求。模型要求用工具时，两条路径都调用 `calls.rs` 的 `execute_tool_batch`；`dispatch.rs` 的 `dispatch_tool_call` 判定如何执行，需要运行内置工具的调用走 `builtins.rs` 的 `execute_builtin_tool`。结果随下一次请求返回模型。
4. CLI 收集回复及工具事件；`crates/core/src/db/session_store/segment.rs` 的 `save_segment` 把正文和工具记录写到相应助手消息。读取历史从 `crates/core/src/db/session_store/history.rs` 的 `messages` 进入。

## 区域地图

- Bash 与输出预览: crates/core/src/tools/bash_process.rs, crates/core/src/tools/bash_spill.rs, crates/core/src/native_engine/model_tool_output.rs → bash-output-preview.md
- CLI 启动与会话: crates/cli/src/main.rs, crates/cli/src/session.rs, crates/cli/src/worker_frontend.rs → (no card)
- Desktop 前端与 Bridge: src/api/customization.ts, crates/server/src/bridge/routes/customization.rs, src-tauri/src/lib.rs → (no card)
- GitHub 工具: crates/core/src/tools/github.rs, crates/core/src/tools/github → github-tool.md
- MCP: crates/core/src/mcp, crates/cli/src/mcp_menu.rs → (no card)
- Provider 面板: crates/cli/src/provider_panel.rs → (no card)
- ToolScript: crates/toolscript, crates/core/src/native_engine/toolscript_job.rs → (no card)
- 会话存储: crates/core/src/runtime.rs, crates/core/src/db/session_store, crates/core/src/db/message_repo.rs → (no card)
- 定时任务: src/components/SettingsPage.tsx, crates/core/src/scheduler → scheduled-tasks.md
- 工具循环: crates/core/src/native_engine/tool_loop.rs, crates/core/src/native_engine/tool_loop → tool-loop.md
- 权限判定: crates/core/src/permissions, crates/core/src/native_engine/tool_loop/permission_check.rs → permission-decision.md
- 界面语言: src/locales, src/hooks/useI18n.ts → ui-languages.md
- 桌面操控: crates/computer-use, crates/computer-control → (no card)
- 系统提示词: crates/core/src/prompt, crates/core/src/native_engine/engine_core.rs, crates/core/src/performance/mod.rs → system-prompt.md
- 经验文件: crates/core/src/experience.rs, crates/core/src/experience → (no card)
- 配置与 /config: crates/cli/src/config.rs, crates/cli/src/interactive_config.rs, crates/cli/src/settings_dialog.rs, crates/core/src/config → (no card)
- 项目知识: crates/core/src/project_knowledge, crates/core/src/prompt/knowledge.rs, crates/cli/src/doctor_commands/knowledge.rs → project-knowledge.md

## 全局不变量

- core 不依赖 Tauri；CLI 不依赖 Desktop 或 Bridge 进程。CLI 的内部角色在主运行时初始化前分流并退出。
- 同一运行上下文共用一个 `PermissionManager`；不要在工具入口另建一套权限策略。
- 凭据只经安全存储或环境变量取得，不写入仓库。测试用临时目录和本地 mock，不用真实凭据。

## 构建与验证

- [仓库构建与测试约定](../../AGENTS.md)
- [CLI 回归清单](../../docs/cli-regression-tests.md)
- [Desktop 回归清单](../../docs/desktop-regression-tests.md)
