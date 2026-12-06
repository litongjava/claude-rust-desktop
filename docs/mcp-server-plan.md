# dcd-server 远程 MCP 端点计划

## 目标

`dcd-server --enable-mcp-server` 在 `/api/mcp/{mode}/gemini` 提供 MCP（Streamable HTTP），让 Gemini 网页 Developer Mode 等远程 MCP 客户端经 HTTPS（例如 cf-tunnel）调用本机的内置工具，由远程模型规划并编辑本地代码。远程模型消耗的是客户端一侧的额度，dcd 不调用 DeepSeek 模型（auto 权限分类器除外）。

## 设计

### 端点与模式

- `POST /api/mcp/{mode}/gemini`：JSON-RPC（`initialize`、`tools/list`、`tools/call`、`ping`），响应用 `application/json`；需要推送 `notifications/tools/list_changed` 时用 SSE（`GET /api/mcp/{mode}/gemini`）。会话用 `Mcp-Session-Id` 标识。
- 末段 `gemini` 表示端点按 Gemini Developer Mode 的行为设计（见下文“Gemini 实测”）；只有 `/api/mcp/{mode}/gemini` 是 MCP 端点，`/api/mcp/{mode}` 不放行。
- `{mode}` 是现有的 dcl 模式 id（`dcl mode list`）。工具集合取自模式的工具选择（`Customization::loading`）。`servers`、`oauth` 是保留名。
- 端点只接受本服务签发的 OAuth access token，不接受 server-token；令牌绑定 mode，用错端点返回 403。
- 留在 `/api/` 下：`server_mode.rs` 的 `is_public` 在 server 模式下放行所有非 `/api/` 路径。

### OAuth 2.1

- `/.well-known/oauth-protected-resource`（RFC 9728）与 `/.well-known/oauth-authorization-server`（RFC 8414）。
- 未认证的 MCP 请求返回 401，带 `WWW-Authenticate: Bearer resource_metadata="..."`。
- 静态客户端：`dcd-server --print-mcp-client` 生成或读取 `<data dir>/mcp/server/client.json` 中的 client_id/secret，用户填进 Gemini 表单。redirect_uri 不预先固定，但授权页显示它，确认后才签发。
- `GET /api/mcp/oauth/authorize`：要求 PKCE S256；未登录跳到现有 server-token 登录；确认页显示客户端、redirect_uri、mode、初始工作区。
- `POST /api/mcp/oauth/token`：authorization_code（校验 code_verifier）和 refresh_token。access token 1 小时、refresh token 30 天；只存 SHA-256 哈希于 `<data dir>/mcp/server/grants.json`；refresh 轮换。
- 撤销：Desktop 设置页或删除 grants.json。
- `is_public` 只额外放行两个 well-known、authorize、token。

### 工具执行

- 每个 MCP 会话对应一个 dcd 会话（conversation，来源标记为 mcp），在 Desktop 历史中可见，工具调用照常落库。
- 调用走引擎的真实执行路径（与 ToolScript 的 `run_nested_group` 相同：prepare、硬拒绝、权限、hooks、沙箱、受保护文件夹、结果截断），不直接调 `tools::execute_tool`，避免另一套权限语义。
- 工具描述沿用内置描述；只读工具带 `readOnlyHint: true`，其他带 `destructiveHint`，让客户端自己的确认弹窗生效。
- 结果超过上限截断，并提示用 Read 的 offset/limit 或 Grep 缩小范围。

### 权限

- 默认 auto（现有的 `PermissionMode::Auto`）；可改为 bypass（`BypassPermissions`）或其他现有模式。
- 新增 `yolo`：等于 bypass + `danger-full-access` 沙箱（与 `--full-access` 相同），不审批、不包沙箱。
- 沙箱与权限模式互相独立：沙箱只包住 Bash 等子进程（默认 workspace-write），bypass 下仍生效；`--full-access`（bypass + danger-full-access）才关闭。Write/Edit 在进程内执行，不受沙箱约束；bypass 还跳过 `.git` 等受保护路径的编辑确认。
- bypass 基本不再审批：显式 deny 规则和被禁用的工具仍拒绝；明文 http 的 WebFetch 在有显式确认规则时仍询问。
- 不另加 MCP 专属的路径边界，行为与 dcl 相同。
- 配置在模式上：`mcp.permission_mode` 与 `mcp.rules`（复用 `PermissionRuleset` 的规则格式）；也可用 `dcd-server --mcp-permission-mode`。
- auto 里需要用户确认的调用：推到 dcd 现有审批通道（Desktop 与网页的权限提示），工具调用最多等 60 秒；超时返回“等待审批，批准后重试同一调用”，批准结果在本会话内保留。

### ToolLoad

- 模式开启 ToolLoad 时，`tools/list` 只列常驻工具和 ToolLoad；已加载集合按 MCP 会话保存（复用引擎的 `LoadedTools`）。
- ToolLoad 成功后经 SSE 发 `notifications/tools/list_changed`。
- 模式可设 `mcp.tool_load: false`：全部工具常驻（客户端不刷新工具列表时的退路）。

### 额外工具

- `get_project_context`：AGENTS.md/CLAUDE.md、工作区路径、平台、沙箱模式与受保护文件夹、当前模式工具与权限摘要。复用系统提示词中对应段落的构造。描述里写明开始任务前先调用。
- `workspace_list`：dcd 已有项目与其文件夹，标出当前工作区。
- `workspace_create(name, path?)`：创建并信任 dcd 项目；`name` 必填；`path` 可选，可为一个或多个路径（字符串或数组，dcd 项目支持多文件夹），省略时为 `<第一个 workspace_root>/<name>`；目录不存在时创建；所有路径必须在 `mcp.workspace_roots` 内（默认用户主目录）。
- `workspace_switch(id|path)`：切换当前 MCP 会话的工作区（新开对应 dcd 会话）。
- git 不单独做工具，走 Bash。

### 开关

- `dcd-server --enable-mcp-server`，默认关闭；不增加 HTTPS 检查，HTTPS 由 cf-tunnel 终止（cloudflared 指向 `127.0.0.1:30085`）。
- OAuth 元数据里的公开地址取自 `X-Forwarded-Proto` + `Host`，可用 `--mcp-public-url` 覆盖。
- `dcd-server --print-mcp-client`：生成（首次）或读取 client_id/secret 并打印后退出。
- Desktop 窗口版本暂不开放。

## 代码位置

- `crates/core/src/mcp/server/`：JSON-RPC 与 Streamable HTTP 协议、工具目录与注解、`get_project_context`、workspace 工具、OAuth 授权存储（与 axum 无关的部分）。
- `crates/core/src/native_engine/`：外部驱动的工具执行入口（参照 `toolscript_bridge.rs`）。
- `src-tauri/src/bridge/routes/mcp_endpoint.rs`：`/api/mcp/{mode}/gemini`、OAuth 与 well-known 路由。
- `src-tauri/src/bridge/server_mode.rs`：`is_public` 放行与 `ServeOptions` 字段。
- `src-tauri/src/bin/dcd-server.rs`：`--enable-mcp-server`、`--print-mcp-client`、`--mcp-permission-mode`、`--mcp-public-url`。

## 需求与验证

| # | 需求 | 验证 |
|---|---|---|
| R1 | 未开开关时 `/api/mcp/{mode}/gemini` 不存在 | Bridge 集成测试 |
| R2 | `--print-mcp-client` 首次生成、再次读取同一对；公开地址按转发头或 `--mcp-public-url` 生成 | 单元测试 |
| R3 | OAuth：PKCE 必需、code 单次、refresh 轮换、哈希存储、令牌绑定 mode | core 单元测试 + Bridge 集成测试（完整授权码流程） |
| R4 | 401 带 resource_metadata；well-known 可公开访问；其他路径仍需凭据 | `server_mode` 单元测试 + 集成测试 |
| R5 | `initialize`/`tools/list`/`tools/call` 符合 MCP 2025-06-18 | 集成测试；本地 MCP 客户端（dcl 自己 `mcp add --transport http`）端到端 |
| R6 | 工具集合跟随模式；注解正确 | 单元测试 |
| R7 | 调用走引擎权限：auto 下读放行、需确认的进入审批、超时返回提示；bypass 放行且 deny 规则仍生效；Bash 在 bypass 下仍在沙箱内；yolo 下 Bash 不包沙箱 | core 引擎测试（mock，不调模型；auto 分类器用本地 mock 端点） |
| R8 | ToolLoad 加载后 tools/list 变化并推 list_changed；`tool_load: false` 全常驻 | 集成测试 |
| R9 | get_project_context 内容 | 单元测试 |
| R10 | workspace_list/create/switch，root 限制 | 单元测试 + 集成测试 |
| R11 | 调用记录出现在 dcd 会话历史 | 集成测试 |
| R12 | Gemini 网页实机：授权、列工具、读写文件、Bash、审批、list_changed 是否被响应 | 手工，经 cf-tunnel；记录到 dev-support |

## 分步

1. 协议 + OAuth + 只读工具 + get_project_context + workspace 三个工具；Gemini 实测 R12 的授权与读取部分。
2. Edit/Write/Bash + 权限（auto/yolo/规则/审批）。
3. ToolLoad 与 list_changed。
4. 文档（deepseek-code-docs）与回归清单。

## 第 1 步状态（2026-12-05）

与上面设计的差异：

- 端点设置放在 `<data dir>/mcp/server/config.json`（`permission_mode`、`workspace_roots`），不放进模式定义；权限规则直接沿用 `settings.json` 的规则，不另设 `mcp.rules`。
- 每个 MCP 会话用独立的 `PermissionManager`，模式只作用于该会话，不改 Desktop 的权限模式。
- 审批通道（ask 推到 dcd 审批）未做：执行器以无审批宿主运行，需要确认的调用返回拒绝说明。属第 2 步。
- `yolo` 目前按 bypass 运行；关沙箱需要把进程级的 full-access 改为按执行器生效（`sandbox::effective_policy` 三个调用点与 `PermissionManager` 的 full-access 判断）。属第 2 步。
- MCP 调用暂不写入 dcd 会话历史（R11 未做）。
- 不提供需要模型或交互的工具：Agent、team、Workflow、AskUserQuestion、Enter/ExitPlanMode、CompactContext、Restart、ProposeGoal、ImageGeneration。

需求与证据（已实现并验证）：

- R1 未开开关不提供：`mcp_endpoint_bridge::disabled_endpoint_is_not_served` 通过。
- R2 `--print-mcp-client`、公开地址：`oauth::tests::client_credentials_are_created_once_with_private_mode`、`dcd-server` 的 `mcp_server_options_are_opt_in`，`oauth_flow_and_mcp_calls` 校验转发头生成的 `resource_metadata`。`--print-mcp-client` 的打印本身未单独运行。
- R3 OAuth：`mcp::server::oauth` 11 个测试 + `oauth_flow_and_mcp_calls`（授权页、错误令牌 401、拒绝回跳带 state、PKCE 换码、码单次使用、令牌绑定模式 403、刷新轮换后旧令牌 401）。
- R4 公开路径：`mcp_endpoint::tests::public_paths_cover_oauth_and_modes_but_not_server_management`，集成测试中 `/api/mcp/servers` 无令牌 401；`server_mode` 库测试 10 个、`server_mode_bridge` 3 个通过。
- R5 协议：`session::tests::initialize_negotiates_the_version_and_notifications_get_no_reply`，集成测试中 initialize、通知 202、缺会话 400、未知会话 404、tools/list、tools/call。
- R6 模式与注解：`tools_follow_the_mode_and_carry_annotations`、`the_code_mode_never_offers_model_driven_tools`。
- R9 get_project_context：`project_context_reports_instructions_and_mode`。
- R10 workspace 三个工具：`workspaces_are_created_inside_roots_and_switched`（默认路径、多路径、根目录外与 `..` 拒绝、缺 name、切换与 current 标记）。

未实现或未验证：R7（审批、yolo）、R8（ToolLoad、list_changed）、R11（会话历史）、R12（Gemini 实机）。

## Gemini 实测（2026-12-05）

Gemini 网页 Developer Mode 经 trycloudflare 隧道实测，litonglinux 账号。观察到的客户端行为与对应处理：

- 每次工具调用都新开一个 MCP 会话（initialize → initialized → tools/call），与网络快慢无关。状态因此按 OAuth 授权（grant id，刷新时不变）保存，而不是按会话：当前工作区与已加载的工具写在 `<data dir>/mcp/server/clients/<grant id>.json`，同一授权的会话共用一个执行器（`HostCache`，30 分钟空闲回收），Read 之后的 Edit 在另一个会话里也能通过“先读后改”检查。
- 服务重启后 Gemini 继续用缓存的会话 ID，收到 404 后不带令牌重新 initialize 并放弃。改为：带有效令牌、格式为 UUID 的未知会话 ID 直接以该 ID 恢复会话。
- 工具 schema 只接受函数声明的子集；含 `oneOf`、类型数组、`exclusiveMinimum`、`additionalProperties` 等关键字时整个应用报错。`tools/list` 只输出白名单关键字（`portable_schema`）。Gemini 在连接时缓存 schema，改了 schema 要在 Tool schemas 页点 Sync schema。
- 非只读工具会弹出“Let Gemini use X?”确认（Allow once / Always allow）。
- 工具结果返回模型回合看到的文本（`model_tool_output`），不返回工具原始 JSON。
- “Deeper analysis（Neon）”模型下，所有工具调用成功后最终回复仍说没有工具权限（2 次中 2 次）；Auto（3 次）与 Task 模式（Hydrogen，2 次）完成“切换工作区 → Read → Edit → Bash git diff”全流程并展示 diff。问题在 Gemini 一侧，文档建议用 Auto 或 Task。
- SendMessage 不对外提供（需要会话内的收件方）。

证据：`mcp::server` 23 个测试（含 `a_client_continues_in_its_workspace_with_its_loaded_tools`、`sessions_of_one_client_share_its_executor`、`tool_results_are_the_text_the_model_gets`、`every_listed_schema_stays_inside_the_portable_subset`）；`mcp_endpoint_bridge` 2 个（含丢失会话恢复、无令牌 401、裸 `/api/mcp/code` 不是端点）；实机记录与脚本在 `~/code/deepseek-code-dev/mcp-gemini/`（`server.log`、`scripts/`）。

R12 已验证：授权、列工具、读写文件、Bash、Gemini 一侧的确认。仍未实现或未验证：R7 的 dcd 审批通道与 yolo 关沙箱、R8 的 list_changed（ToolLoad 已按授权保存）、R11 会话历史。
