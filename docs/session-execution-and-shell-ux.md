# Session 执行提示词、Bash 输出与后台唤醒交互设计

本文记录针对长会话轨迹（如真机构建与 `dsb` 验收场景）暴露出的 6 类典型问题所做的设计决策与原因。

## 1. Brush 路径示例对齐与单工具串行批处理提示

**问题背景**
- `Bash` 工具 schema 声明 `brush` 使用 Windows 盘符路径（`D:/...`，非 MSYS2 `/d/...`），但 `SESSION_TIPS` 尾部的构建示例仍写着 `dst="/d/bin/app.exe"`，导致模型在 `brush` 会话中照抄 `/d/...` 路径并失败。
- 实测长会话中 87.8% 的模型请求仅调用单个工具（其中 97 轮为单次 `Bash`），大量 30ms~300ms 的短检查/验收命令拆成几十轮请求，模型 TTFT 占总耗时 70% 以上。

**设计决策**（`crates/core/src/prompt/mod.rs`）
- 根据冻结的会话环境（`- Shell: brush`）自动选择 `SESSION_TIPS_BRUSH` 或 `SESSION_TIPS`：保持跨轮次前缀完全稳定（不影响 Prompt Cache），同时消除 `brush` 下的路径示例矛盾。
- 在批处理提示中补充对“重复短检查 / CLI / UI 验收命令合并为单次脚本或单次 JSON 评估”的指引，并明确区分前台持久 `cwd` 与后台任务从 workspace 根启动的行为。

## 2. 首条 User 消息中记忆 `<system-reminder>` 合并

**问题背景**
- 首条 `user` 消息原先将 `<global_memory>`、`<project_memory>`、`<session_memory_location>`、`<profile_memory>` 拆成 4 个独立的 `<system-reminder>` 块，增加上下文结构碎片。

**设计决策**（`crates/core/src/prompt/mod.rs`）
- 在 `first_message_reminders()` 渲染层将 `resident_indexes` 与 `profile_memory` 中被 `<system-reminder>` 包裹的记忆块解包合并为单个 `<system-reminder>`。
- **为什么放在渲染层而不是修改底层存储**：保留 `IndexState` 与 `profile_reminder` 在 `session.db` 中的既有冻结格式，确保旧会话恢复与已有持久化测试 100% 兼容。

## 3. Bash 模型输出格式与 `cwd` 切换提醒

**问题背景**
- 旧格式为 `cwd: <path>\nMetadata: {"duration_ms":19}\nOutput:\n...`：`duration_ms` 被包在 JSON `Metadata:` 中产生冗余噪音；`Output:` 与 `Python` 工具的 `stdout:` 不一致；前台切换目录与首次汇报使用同一前缀 `cwd:`，导致 `deepseek-v4.1` 模型频繁忽略目录已切换并重复执行 `cd <subdir> && ...` 报错。

**设计决策**（`crates/core/src/tools/mod.rs`、`crates/core/src/native_engine/model_tool_output.rs`、`crates/core/src/native_engine/tool_loop.rs`）
- 在前台 `Bash`（`brush` 与子进程两条路径）发生目录变化或越界重置时标记 `"cwd_changed": true`。
- 模型视图渲染调整为：
  - 目录变化时输出 `cwd changed to: <path>`（未变化但需汇报时仍为 `cwd: <path>`）；
  - 不再输出 `duration_ms`（宿主耗时对下一步没有帮助；长输出摘要在 10 秒以上仍附 `Elapsed:`），`note` 作为单独一行文字输出，正常情况下不产生 `Metadata: {...}`；
  - 将 `Output:` 统一为 `stdout:`（同时在 `project_alias` 中向后兼容历史 `Output:\n`）。
- 仅对 `deepseek-v4.1*` 模型且前台 `cwd` 实际变化时，在当前 tool result 之后追加一条 `user` role `<system-reminder>` 提醒当前目录已生效且后台任务仍从 workspace 根启动。只在目录变化时追加在尾部，不修改历史前缀，**不破坏 Prompt Cache**。

**Bash 纠偏提示（2026-12-09）**（`crates/core/src/native_engine/tool_loop/coaching.rs`）
- 冗余前置 `cd`、只读 Shell 命令、同轮多个前台 Bash、连续只读单 Bash 四类提示不再写进工具结果的 `note`（旧做法会被格式化成 `Metadata: {"note":...}`），而是并入本轮工具结果之后的 `<system-reminder>`，与其他纠偏共用每类 4 轮冷却。工具只在结果里留内部字段 `__redundant_cd`，执行器在保存和展示前取走。
- 连续单 Bash 只在连续 3 轮、每轮唯一调用都是只读命令时提示。旧规则数“连续两轮各一次前台 Bash”，会把“先确认用法、再执行”这类依赖前一步输出的正常步骤也判成错误。
- 提示只提可用的替代：`Read`/`Grep`/`Glob` 可用时提并行调用，`dc-read`/`dc-grep`/`dc-glob` 可用时提在一个 Bash 调用里串联。

## 4. `TaskStop` 主动取消不唤醒新 Turn

**问题背景**
- 模型在最终总结前调用 `TaskStop` 清理后台保活任务（如 `adb start-server && sleep infinity`），几百毫秒后进程退出产生 `status = cancelled` 通知，随即自动拉起一个新的空转 Turn，额外消耗整份上下文请求并在界面上紧挨着出现两个 `✻` 结束标志。

**设计决策**（`crates/cli/src/background_commands.rs`）
- `shell_notifications()` 对 `status == "cancelled"` 的后台 shell 只返回 UI 通知 `● Background command "..." was stopped`，**不再**向 `input_queue` 入队唤醒新的模型 Turn。
- 仅 `completed` / `failed` 等需要模型继续处理结果的后台任务才入队自动唤醒。

## 5. 后台唤醒 Turn 触发头 UI 与状态栏修复

**问题背景**
- 后台任务在前一轮流式输出期间完成时，通知被打印在上一轮正文之前；紧接着 `wake_for_notifications()` 静默拉起下一轮，没有任何触发头，导致视觉上像同一轮出现两个 `✻`。
- 连续从上一轮结束无缝进入 `wake_for_notifications()` 时：
  1. `open_display()` 先启动 `LiveTurn` 线程再异步发送 `Update::StatusBar`，首帧 `state.status_bar` 为 `None`；
  2. 上一轮 `hand_off()` 留下的 `HANDOFF` 行号在 Windows ConPTY 下与新 Turn 高度错位，导致底部状态栏被清掉；
  3. 原始 `<task-notification>` XML 被当作 `pinned_prompt` 覆盖了顶部固定栏。

**设计决策**（`crates/cli/src/background_commands.rs`、`crates/cli/src/main.rs`、`crates/cli/src/terminal/live.rs`、`crates/cli/src/worker_frontend.rs`、`crates/cli/src/session.rs`）
- `wake_for_notifications()` 在拉起后台唤醒 Turn 前显式调用 `release_handoff()`，并在上一个 `✻` 下方打印 `↳ <summary>` 触发头，使每个自动唤醒的 Turn 都有清晰归属；空闲态即将唤醒时不再在上方重复打印完成/失败通知。
- 新增 `TurnDisplay::new_with_status_bar()`，将初始 `StatusBarData` 直接传入 `LiveTurn::start_with_initial()` 并在首帧绘制前写入 `state.status_bar`，彻底消除首帧竞态。
- 对 `<task-notification>` 唤醒的 Turn 传 `pinned_prompt = None`，保留用户原始 prompt。

## 6. 内置只读工具命令（`dc-glob` / `dc-grep` / `dc-read`）与公开子命令 `dcl tool` / `dcl brush`

**为什么采用 `brush` 内置命令 + 非 `brush` 公开子命令 `dcl tool` shim，而非 `ToolScript` 编排**
- **Token 更省**：无需额外常驻 Tool schema（仅在 `Bash` 说明里加一行），模型在所有 Shell 中统一使用简短命令 `dc-glob` / `dc-grep` / `dc-read`，且输出可直接通过管道 `|` / `head` / `awk` 过滤后再进上下文。
- **性能更优**：`brush` 会话通过 `brush_core::builtins::Builtin` 在 Rust 进程内直接调用 `search::glob` / `search::grep` / `read::execute`（零子进程开销）；非 `brush` 宿主 Shell（bash、zsh、Git Bash、PowerShell、cmd）由 `<DATA_DIR>/state/tool-shims/` 下的轻量 PATH shim 转发至公开子命令 `dcl tool <glob|grep|read>`，并在 `cli_main` 入口早分支执行（不初始化 Tokio 多线程与 DB），同时通过 `DEEPSEEK_CODE_TOOL_ALLOWED_ROOTS` 透传 `path_scope::allowed_roots()`。
- **公开 `dcl brush` 替代隐藏自重入 `--exec-brush`**：`detach: true` 与 OS 沙箱独立子进程直接调用正式公开的 `dcl brush [-o pipefail] -c "<script>"`，移除隐藏的 `--exec-brush` 内部标志，用户也可在终端直接运行内置 `brush` Shell。
- **安全边界清晰**：只暴露纯只读三件套（命名避开 POSIX `read` 与 GNU `grep`）；写文件（`Edit`/`Write`/`ApplyPatch`）和引擎控制工具保留原生路径以维持文件级审批、Diff 预览与变更统计；图片文件仍提示改用原生 `Read` 工具。

## 7. 回归验证命令

```bash
cargo test --locked -p deepseek-code-core --lib -- brush_shell::tests shell_tool_description model_tool_output first_message_reminders deepseek_v4_1_cwd_switch_helpers changed_shell_directory_is_reported_above_stdout
cargo test --locked -p deepseek-code-cli --bin dcl -- background_commands::tests wake_header_formats_task_notification_summaries_with_arrow_prefix status_bar
git diff --check
```
