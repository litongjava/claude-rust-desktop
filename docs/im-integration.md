# DeepSeek Code IM 集成架构与渠道标准

`deepseek-code` 采用**双模 IM 架构**，同时支持**纯 Rust 内置标准渠道**（零中间层进程）与**外部 `dsh-im` 全渠道扩展**：

- **内置标准框架（`crates/im` / `deepseek-code-im`）**：提供渠道无关的 `ImChannel` 标准 Trait、`ChannelCapabilities` 能力矩阵、`AgentPort` 引擎抽象、`ImHub` 共享运行时（命令路由、审批与问答状态机、去重、同会话串行排队、长回复按段落拆分发送、引用缓存、主动推送队列）。
- **外部扩展（`dsh-im`）**：通过实现 `HarnessClient` 的 `apiProxy` 接缝（`DeepSeekCodeApiProxy`）对接 `dcd-server` / Desktop Bridge 的 HTTP + SSE API，无需改动 Rust 协议即可接入全量 14 个渠道。

---

## 1. Crate 结构（`crates/im`）

| 模块 | 职责 |
|---|---|
| `channel.rs` | `ImChannel` trait、`ChannelCapabilities`（`StreamMode` / `ButtonMode` / 媒体与配额能力）、`InboundEvent`、`OutboundMessage`、`LoginSession` |
| `agent_port.rs` | `AgentPort` trait 与 `AgentTurnEvent`，将 IM 逻辑与具体引擎解耦（`dcd`/`dcd-server` 通过 `NativeAgentPort` 进程内直连 `NativeEngine`） |
| `interactions.rs` | `InteractionManager`：待审批/待提问状态机（绑定会话、一次性生效、10 分钟超时），无原生按钮渠道自动降级为中英双语文本/编号回复 |
| `router.rs` | `SessionRouter`：统一斜杠命令（`/new` `/list` `/switch` `/model` `/effort` `/workspace` `/current` `/compact` `/cancel` `/help`）、工作区 `realpath` 校验 |
| `state.rs` | `ImStateStore`：`<data_dir>/im/state.json`（`0o600` 原子写入），保存账号、长轮询游标、会话绑定、去重 LRU、引用缓存、待补发通知与配额账本 |
| `hub.rs` | `ImHub` 单例运行时：管理渠道启停、消息分发、同会话串行排队、长回复按段落拆分、能力自动降级与主动推送 |
| `channels/wechat/` | 首个内置标准实现：**微信（Tencent iLink 协议）** |

---

## 2. 内置渠道路线图

| 阶段 | 内置渠道 | 状态 |
|---|---|---|
| Phase 1 | **微信（WeChat iLink）** | ✅ 已实现（扫码登录、长轮询、文字/图片/文件/视频/语音转写、10 条 `context_token` 配额与预警、`-14` 冷却、typing 刷新） |
| Phase 3 | 飞书（Feishu） → Lark → 钉钉（DingTalk） → Telegram | 规划中（均实现同一 `ImChannel` trait） |

---

## 3. 使用方式（Desktop / `dcd-server` / CLI 共享登录态）

三端共用 `<DEEPSEEK_CODE_DATA_DIR>/im/state.json`，在任意一端完成微信扫码登录，其他端自动复用绑定状态。

### 3.1 CLI 终端扫码登录

```bash
# 发起微信扫码登录（终端直接渲染二维码）
dcl im login wechat

# 前台常驻监听并桥接到本地 NativeEngine（默认 Auto 权限模式，每 2 秒自动热加载新增扫码账号）
dcl im run
dcl im run --workspace /path/to/project --model deepseek-chat

# 停止当前正在运行的 `dcl im run` 并重新启动（支持 `--detach` 后台拉起，未传参时沿用旧进程的工作区与模型）
dcl im restart
dcl im restart --detach
# 在微信/IM 对话内也可直接发送 `/restart` 或 `/restart --continue`（或由模型调用 `Restart` 工具），
# 仅在 `dcl im run` 宿主下生效；非 `dcl im run`（如 Desktop / `dcd-server`）会返回不支持提示而不中断宿主。

# 查看内置渠道状态
dcl im status
dcl im status --json

# 断开全部或指定微信账号绑定
dcl im disconnect wechat
dcl im disconnect wechat --account <account_id>
```

### 3.1.0 内置 `ImNotify` 主动推送工具
所有 `deepseek-code` 会话（CLI / Desktop / `dcd-server` / 定时任务）内置 `ImNotify` 工具：
- `ImNotify({ action: "list_targets" })`：列出已连接的 IM 平台、账号及目标用户。
- `ImNotify({ action: "send", channel: "wechat", account_id: "...", chat_id: "...", text: "...", file_path: "..." })`：向选定平台和用户主动推送文本或本地文件（若多账号未指定 `account_id`，返回候选列表供选择；若微信回复窗口关闭则自动入队待补发）。

### 3.1.1 多微信用户严格隔离
- **多账号并发轮询**：支持多个微信用户分别执行 `dcl im login wechat` 扫码绑定，`WeChatChannel` 为每个已登录账号独立运行长轮询、独立维护 `get_updates_buf` 游标与 `-14` 冷却，出站发送和输入态严格按 `target.account_id` 路由。
- **默认严格会话隔离（`strict_account_isolation = true`）**：每个 `(channel_id, account_id)` 创建的会话会记录归属；`/list` 与 `/switch` 仅允许查看和切换本账号拥有的会话，两个微信用户之间无法看到或切入彼此的会话。另支持隐藏指令 `/resume [编号|ID]`（不展示在 `/help` 中），可恢复本账号及本地 CLI/Desktop 会话，但仍禁止跨 IM 账号恢复他人会话。
- **账号级工作区策略**：可在 `state.json` 的 `settings.account_policies["wechat:<account_id>"]` 中为每个账号单独指定 `default_workspace` 与 `allowed_workspace_roots`。

### 3.1.2 会话来源提醒（`# Session origin`）
- 所有入口（`cli`、`desktop`、`web`、`h5`、`im`、`dsh-im`）在首条用户消息的 `<system-reminder>` 中会注入 `# Session origin`（位于 `# gitStatus` 之后、`skills` 之前），告知模型会话来源、渠道（如 `wechat`）、会话类型（`direct`/`group`）、账号与发起人（不可信显示名会做单行清洗与长度截断）。
- 来源信息在首轮持久化冻结至 `session.db`，后续轮次或跨端 `--resume` 不会改写首条消息前缀，保证 Prompt Cache 稳定。

### 3.2 Desktop / `dcd-server` HTTP 接口

Bridge 启动时自动初始化单例 `ImRuntime`（挂在 `AppState.im_runtime`），并在检测到已保存账号时自动启动监听：

| 方法与路径 | 说明 |
|---|---|
| `GET /api/im/channels` | 列出所有内置渠道及其能力与连接状态 |
| `POST /api/im/channels/{id}/start` | 启动渠道监听 |
| `POST /api/im/channels/{id}/stop` | 停止渠道监听 |
| `POST /api/im/channels/{id}/disconnect` | 断开并清除该渠道凭据 |
| `POST /api/im/channels/{id}/login/start` | 启动二维码登录，返回 `auth_state`（含 `qr_content` 与 `qr_svg`） |
| `GET /api/im/channels/{id}/login/status` | 轮询登录状态（`qr_ready` / `qr_scanned` / `verify_code_required` / `connected` / `error`） |
| `POST /api/im/channels/{id}/login/verify` | 提交安全验证码 `{ "code": "..." }` |
| `POST /api/im/channels/{id}/login/cancel` | 取消当前登录流程 |
| `POST /api/im/notify` | 主动推送消息或文件；若回复窗口已关闭（微信 `-14`/`-2`）自动入队，待用户下次发消息时补发 |

Desktop 设置面板（`IMIntegrationPanel.tsx`）已接入上述接口，在微信卡片点击**生成二维码**即可直接显示可扫描 SVG 二维码并自动轮询登录状态。

---

## 4. 微信（iLink）协议关键配置与注意事项

- **客户端版本覆盖**：默认 `iLink-App-ClientVersion` 对应 `2.4.10`（`132106`）。如微信侧提升版本门槛，无需重编译，设置环境变量即可覆盖：
  ```bash
  export DEEPSEEK_CODE_WECHAT_ILINK_VERSION=2.4.10
  ```
- **回复窗口配额**：微信每个 `context_token` 窗口最多允许 10 条出站消息。系统在第 8 条发送提醒，主动推送在窗口关闭后自动进入 `pending_notifications` 队列（保留 24 小时，最多 20 条）。
- **长回复分段发送**：当回复长度超过渠道单条字数上限（如微信 4,000 字）时，`ImHub` 会按空行段落（`\n\n`）拆分并逐条发送（单段超限时降级按行/字符边界拆分），不再生成手机端难以打开的 `.md` 文件附件。
- **同会话串行排队**：同一会话连续收到多条消息时，`ImHub` 会按 `session_id` 自动串行排队执行（`/cancel`、审批与提问回复不受阻塞），避免触发 `Session is already executing in another owner`。
- **模型、推理强度与上下文压缩**：
  - `/new [title]` 返回完整会话 ID，方便直接用于 `dcl --resume <session_id>`。
  - `/model [number|name]` 以 `provider:model (effort)` 格式展示模型列表（仅当前生效模型标记 `*` 与当前会话 effort），并与 `dcl` 的 `cli.json` 和 `session.db` 双向同步。
  - `/effort [default|off|low|medium|high|xhigh|max]` 查看或设置当前会话模型的推理强度，并同步持久化到 `session.db` 与 `cli.json`。
  - `/compact` 获取会话执行租约并调用核心压缩服务生成摘要与压缩边界。
  - IM 回合会实时持久化 `thinking` 与 `RequestSnapshot`，使用 `dcl --resume` 观察或回放时可完整查看 Thinking 块。
- **工具审批与提问**：Agent 触发工具审批或 `AskUserQuestion` 时，会在微信发送编号提示；直接回复 `1` / `允许` 或 `2` / `拒绝`（或选项编号）即可继续执行。
