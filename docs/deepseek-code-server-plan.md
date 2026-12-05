# DeepSeek Code Server 实施规划

日期：2026-11-13。状态：设计提案，产品功能尚未实施。适用基准：`64124534e5dcd7f030b5d109810a96a86eec6ca6`。面向项目维护者和后续实施者。

建设一个可选的共享 Agent 后台服务，统一接收 CLI、IM 和后续 Desktop 客户端的请求，复用现有 core 和会话 worker。先完成本机可靠接入，再完成飞书闭环，最后迁移 Desktop；普通 dcl 和 SDK 默认执行路径先保持兼容。

成功后的体验是：用户启动一次服务，打开多个终端仍连接同一服务；一个飞书机器人根据群聊和话题进入不同会话；同一会话按顺序执行，不同会话可以并行；关闭观察终端不会结束后台任务；重连可以找回状态和审批。

## 1 设计决策

| 项目 | 本方案选择 | 原因 |
|---|---|---|
| 产品名 | DeepSeek Code Server | 与 CLI、Desktop 同属一个产品，覆盖后续客户端 |
| 技术描述 | 共享 Agent 后台服务，也可称 App Server | 同时说明服务接口与后台运行职责 |
| 启动入口 | `dcl serve` | 前台运行，便于调试及交给系统托管 |
| 常驻管理 | `dcl service start/stop/status/logs` | 与现有复数 `dcl services` 区分 |
| 服务边界 | 单 OS 用户、单内核环境、单 canonical data-dir 一个服务 | 与现有数据库及执行锁一致 |
| 初始传输 | Unix domain socket；Windows named pipe | 复用现有本地 IPC 基础，不新增默认公网端口 |
| 协议 | 带版本握手的 JSON-RPC 2.0，IPC 上 JSONL | 与传输解耦，支持请求和事件；不宣称兼容 Codex RPC |
| 执行模型 | 现有持久 Session Worker 加可查询的幂等接收协议 | 保留成熟的进程隔离、工具生命周期和执行锁 |
| 默认模式 | 服务显式启用，CLI 显式连接 | 先验证再考虑自动发现，不改变已有脚本 |
| 首个 IM | 飞书；先文本、会话路由和审批 | 当前 Desktop 有飞书执行接线，迁移基础最明确 |
| Web 入口 | 继续使用 dcd-server，后续转为兼容网关 | 不同时维护两套 HTTP 会话执行实现 |

命令和表名均为提案，不表示当前二进制已经支持。MVP 包含第 13 节 P0–P3；飞书闭环增加 P4；Desktop 全面统一是 P6，不能把 MVP 描述为已统一所有客户端。

不纳入初版：多用户权限系统、跨机器集群调度、分布式主备、多台机器共用 SQLite、远程任意文件系统、所有 IM 平台、移动端本机执行迁移、所有终端菜单的 RPC 化、通用外部副作用 exactly-once 保证。

## 2 当前实现与复用边界

本节是基于上述提交的源码事实；后续章节均为拟实施行为。源码路径相对于代码仓库，完整内容哈希见 [source-audit.json](deepseek-code-server-plan-records/source-audit.json)。

| 已有部分 | 源码锚点 | 对方案的影响 |
|---|---|---|
| dcl 直接使用 core，不依赖 Bridge | `crates/cli/src/main.rs::run`，`crates/cli/Cargo.toml` | 独立运行是明确兼容要求，不能因加服务而失去 |
| 默认数据目录与共享数据库 | `crates/core/src/runtime.rs::RuntimePaths`、`resolve_default_data_dir` | 默认 `~/.deepseek-code`；环境覆盖与 `--data-dir` 必须进入服务发现域 |
| 会话执行排他锁 | `services/session_messages.rs::ExecutionLease`，`crates/cli/src/session.rs::run_turn_origin` | 相同 root/session 的顶层回合互斥；服务不能取代或绕过这层锁 |
| 持久 worker 与 supervisor | `services/session_worker.rs::ensure_worker`、`Request`；`session_worker/recovery.rs` | 复用启动锁、生命周期锁、进程和任务记录，避免新造 supervisor |
| worker 的当前 Submit | `Request::Submit { id, prompt, arguments, environment }`；`persistent_worker.rs::run_from_env` | 内部请求有 ID，但不是已承诺的、可恢复公共幂等接口；必须补协议和回执 |
| 忙碌回合拒绝与 finalize 等待 | `persistent_worker.rs::Admission`、`await_admission` | 已有“前一回合完成但归属尚未释放”的窗口处理，不能用 sleep 替代 |
| worker 空闲与孤儿策略 | `persistent_worker.rs::should_expire`、`ORPHAN_GRACE` | 空闲无 shell 约 300 秒退出；supervisor 消失触发孤儿处理。Server 不应成为取代 supervisor 的单点父进程 |
| CLI 已能观察并脱离任务 | `worker_frontend.rs::attach`、`present` | 复用终端渲染；观察失败不会自动取消执行 |
| 持久输入队列 | `services/input_queue.rs::enqueue`、`claim_next`、`handoff` | 已有 request_id 唯一约束、revision、next_turn/steer 和事务交接，应扩展而非另建竞争队列 |
| Desktop 调度及 HTTP 接口 | `bridge/routes/chat.rs::start_chat`、`input_queue.rs::dispatch` | 当前部分调度依赖进程内 gate 和 generation_runs；迁移需要统一执行入口及持久状态 |
| 独立 HTTP 服务 | `src-tauri/src/bin/dcd-server.rs`、`bridge/server_mode.rs` | 已有 HTTP、静态前端、令牌、TLS 和 scheduler 启动，不应复制到 dcl 首版 |
| 通用服务租约 | `services/lifecycle.rs::Lease` | SQLite 租约按到期时间接管；不能直接当作新 Server 单实例及机器人严格排他证明 |
| IM 适配器和路由 | `im_integration/message_router.rs::UnifiedMessage`、`MessageRouter` | adapter 目前按 platform 索引；消息没有独立的 bot_account_id/event_id 字段，须扩展 |
| 飞书接线 | `src-tauri/src/main.rs` 的 IM_Processor | 只处理飞书，直接调用 NativeEngine；模型和 workspace 选择需改为明确配置 |
| 飞书会话映射 | `commands/feishu_chat.rs::feishu_get_or_create_conversation_inner` | 当前按 chat_id 查询；建会话与写映射分开执行并吞掉部分 SQL 错误，不能作为新网关的并发正确性基础 |
| IM webhook 路由 | `bridge/routes/im.rs::im_webhook_handler` | 当前解析并返回 received；该返回不能当作新网关已持久接收和执行的证明 |

另有 [本机任务登记和资源协调设计](/home/dev/code/dev-support/deepseek-code/local-coordination-design-20261113/design.md)，其基准为 `713a1fc`，状态是提案。它负责机器资源槽和仓库操作协调，并刻意支持不依赖 daemon 的 CLI。新 Server 不重写它，也不把它当作已实现依赖。

官方参考只用于设计比较：

- [Codex App Server](https://learn.chatgpt.com/docs/app-server)：参考会话、回合、事件和审批的协议边界，不复制其协议或假定所有 CLI 共用一个 daemon。
- [OpenCode Background service](https://opencode.ai/docs/cli#background-service)：参考共享后台服务与显式 standalone 的产品分工。
- [Claude Code 程序化运行](https://code.claude.com/docs/en/headless)及 [Remote Control](https://code.claude.com/docs/en/remote-control)：参考自动化入口与远程操作分离。

以上官方页面在本次会话中已于 2026-11-13 核对；产品演进不改变本方案自身的接口契约。

## 3 架构与代码归属

```mermaid
flowchart TB
    CLI[连接服务的 dcl 终端] --> RPC[本地 RPC]
    Desktop[Desktop 与 dcd-server 兼容网关] --> RPC
    RPC --> Server[DeepSeek Code Server]
    IM[飞书等平台] --> Gateway[IM Gateway]
    Gateway --> Server
    Server --> Queue[持久输入队列与请求账本]
    Server --> Control[审批与事件订阅]
    Queue --> Worker[会话 worker 与 supervisor]
    Worker --> Core[core 引擎 权限 工具 历史]
    Direct[独立 dcl 与现有 SDK] --> Core
    Core --> Locks[共享会话执行锁]
```

图中的 Desktop 箭头是迁移目标，首版不改变现有 Desktop 路径。IM Gateway 初版是 Server 内可选组件，不单独部署一个微服务。

建议模块布局：

| 位置 | 职责 |
|---|---|
| `crates/core/src/services/server/`，拟新增 | 请求账本、派发状态机、恢复、控制权和版本契约；业务逻辑不依赖 Tauri |
| `crates/core/src/services/input_queue.rs` | 扩展事务内 API，使队列、入站消息、请求账本能原子提交 |
| `crates/core/src/services/session_worker*` | 增加 worker 协议版本、接收回执和精确任务查询；保留现有锁与恢复 |
| `crates/core/src/im_integration/` | 账号身份、规范化事件、路由、inbox/outbox 与适配器接口 |
| `crates/server/`，拟新增库包 `deepseek-code-server` | 本地 RPC listener/client、服务发现、宿主启动与关闭；依赖 core，不依赖 cli 或 Tauri |
| `crates/cli/src/server_commands.rs`、`server_frontend.rs`，拟新增 | clap 命令、服务客户端、终端渲染适配 |
| `crates/cli/src/persistent_worker.rs` | 在既有执行宿主实现新 worker 协议，保持 Session 初始化语义 |
| `src-tauri/src/bridge/` 与相关 commands | HTTP/Tauri 兼容适配、客户端错误映射，不再另行派发已迁移会话 |

依赖方向固定为 CLI → server → core；Desktop → server/client → core。server 通过 `WorkerLauncher` 抽象使用经过版本校验的 dcl 可执行文件，不链接 CLI Rust 模块，不创建循环依赖。`dcl serve` 使用自身可执行路径；Desktop 包装时明确打包、定位和校验 sidecar，不能假定 PATH 上任意 dcl 都兼容。

先复用现有 worker 的独立进程。其内部存在进程级 cwd、环境变量和权限状态设置，把多个会话直接塞入 Server 的同一进程并发执行会扩大隔离风险。未来若抽取 CLI Session 宿主，单独做隔离性重构。

### 与本机资源协调的边界

Server 的并发额度限制“本服务允许多少个会话回合运行”；资源协调设计限制“参与者之间有多少个重型命令或仓库操作可同时运行”。两者不共享一个计数器。

不同 data-dir 的服务可以同时运行，但仍可加入同一个机器资源协调域。Server 只能协调采用协议的参与者，不能阻止旧版本 dcl、外部脚本或别的 OS 用户修改文件。首版提示共享工作目录风险，支持用户绑定独立 worktree；不自动切分、合并或删除用户仓库。

## 4 命令和使用契约

以下为拟新增命令，不立即启用默认自动连接：

```bash
dcl --data-dir /path/to/data serve
dcl --data-dir /path/to/data service start
dcl --data-dir /path/to/data service status --json
dcl --data-dir /path/to/data service logs
dcl --data-dir /path/to/data service stop --drain --timeout 30
dcl --server auto
dcl --server auto --resume SESSION_ID
dcl --standalone
```

- `serve`：前台持锁运行，无终端也能运行；日志去 stderr/日志文件，RPC 不混入日志。指定目录已有服务时明确报 already_running。
- `service start`：幂等，连接已有兼容服务或启动一个后台子进程，等到握手成功才返回；启动超时保留诊断，不连续拉起未知状态的第二个服务。
- `--server auto`：只发现并连接当前数据目录的已运行服务；找不到则提示启动命令，不暗中改成独立执行。地址只接受本地 IPC 的显式端点；远程 URL 留到后续网关阶段。
- 默认无参数 `dcl`、`dcl -p`、SDK stream-json：首版继续原路径。`--standalone` 显式固定原路径，并与 `--server` 互斥。
- `dcl services` 原有功能不改名。`service` 管理 Server 进程；`services` 继续管理原有业务后台服务，帮助文本互相链接。
- `service status` 无启动副作用，不创建会话、不运行模型、不因状态查询触发恢复；显示 canonical root、进程代际、协议版本、worker/队列/审批数量和是否可接收请求。
- 连接模式只承诺已迁移命令；未实现菜单或 slash 命令给明确错误，不偷偷在客户端直接修改同一会话。P3 先支持聊天、历史、排队、取消、审批、脱离/重连和模型选择。
- 客户端掉线或关闭观察窗口只脱离。显式取消操作定位 request/job，不能把连接断开等同于 cancel；连接模式中的 Ctrl+C 行为按空闲/输入中/运行中分别验收。现有独立 SDK 信号语义保持不变。

`request.cancel` 只取消指定请求，后续队列默认继续；`session.queue.pause` 只暂停后续派发，不取消当前回合；“停止会话”组合为先持久暂停、再取消当前 request。客户端和 IM 的 `/cancel` 应显示取消范围，不复用一个含糊的 stop 布尔值。现有 Desktop stop 的暂停队列语义通过兼容适配保留。

后续是否让普通 dcl 自动发现/启动服务，必须在 P6 兼容性验收后另行决策。此计划不预先承诺变更默认行为。

## 5 服务身份与生命周期

### 单实例和发现

服务域为 OS 用户身份、内核环境和数据目录 canonical 身份的组合。先创建/解析目录，再建立稳定域标识；符号链接别名必须解析到同一域。Windows junction、大小写语义和长路径需要平台测试，不能只对路径字符串转小写。复制运行中的数据库或跨机器共享目录不受支持。

运行元数据存于 `<data-dir>/server/`，至少包含：`instance.lock`、`metadata.json`、`logs/`。端点可位于 OS 用户私有 runtime 目录，名字采用服务域摘要以满足 Unix socket 长度限制；metadata 记录实际端点、server_id、启动时间、进程身份、build/protocol/schema 版本。凭据不写入 status 输出。

启动顺序：

1. 解析配置和目录身份，验证文件权限。
2. 取得稳定 inode/文件上的 OS 排他锁，持有到进程退出；不删除锁文件来抢占。
3. 检查协议和数据库版本，在明确的迁移锁下执行兼容迁移。
4. 生成本次 server_id，绑定端点，完成有界恢复扫描。
5. 原子发布 metadata，开始接受业务请求；只有实际 RPC 握手才算 ready。

PID、端口可访问、心跳新鲜与旧 metadata 都不能单独证明归属。锁仍被持有且 RPC 不响应时返回 unresponsive，不强行接管。若已证明旧实例退出，清理属于该代际的旧 socket/metadata，再创建新代际；不能杀死复用同一 PID 的无关进程。

同一数据目录一个 Server，不代表同一用户只能有一个 Server。WSL 与原生 Windows、不同容器 PID namespace 初版视为独立域，不共享锁和 SQLite。

### 关闭和重启

`service stop --drain` 先停止新入站，暂停新派发，等待已运行回合及审批按既定策略结束，落盘后退出；已排队但未执行的请求保留。达到 timeout 返回非成功，服务恢复运行态并说明阻塞项，不擅自 kill worker。`--cancel-active` 是另一种显式选择，逐任务取消并等待清理；未完成清理不得报告已停止。

Server 意外退出时，worker 与原 supervisor 尽量继续当前任务；Server 重启恢复观察，并查询 worker 的持久接收记录。必须实际测试服务托管的进程组策略，避免 OS service manager 在重启 Server 时连带终止全部 worker；若被连带终止，则进入中断恢复路径，不能承诺无损继续。

Server 不替代 worker 的 supervisor，已有 supervisor 丢失时的退出策略继续生效。空闲 worker 可按既有策略回收；后续请求重新建立 worker，但不重放历史任务。活动 Bash、PTY、子代理等资源是否允许回收，仍由现有生命周期规则决定。

## 6 请求存储与调度

### 一个队列和明确的事实来源

沿用 `deepseek_code.db` 与 `session_input_queue`。新增薄的请求账本，关联 queue_item、session、job 和 worker，避免在另一数据库复制 prompt 与队列状态。IM inbox、路由映射和 outbox 也放在同一数据库，使入站接收与入队可以使用同一事务。

| 拟新增或扩展记录 | 唯一性与职责 |
|---|---|
| `server_requests` | 唯一 `(client_scope, request_id)`；存规范化载荷摘要、session_id、queue_item_id、预分配 job_id、状态、revision、worker_generation、接收/完成时间 |
| `server_session_owners` | session 唯一；标明 legacy/server 执行模式、当前 owner generation 和迁移状态；只约束升级后的参与者 |
| `worker_receipts` | job_id 唯一；记录已接收载荷摘要、worker generation、状态和终态引用；由 worker 写入，供失联后查询 |
| `server_approvals` | approval_id 唯一；绑定 session/job/tool/request revision，记录决定和消费状态 |
| `server_events` | 持久关键状态事件与单调 cursor；终端大体积输出引用已有 job 日志，不全部复制进 SQLite |
| `im_accounts` / `im_routes` | 账号维度配置与稳定路由唯一约束；凭据存引用，复用配置/凭据组件 |
| `im_inbox` | 唯一 `(platform, bot_account_id, event_id)`；记录规范化摘要及关联请求 |
| `im_outbox` | 唯一业务回复键；记录发送尝试、平台消息 ID、重试和 ambiguous 状态 |

这些是逻辑表定义，P0 要审查是否可复用现有表，P1 冻结正式 migration 和字段。会话历史继续由现有持久化路径负责；worker job 是执行状态依据，request 是接收/派发依据，事件是可重建投影，不能同时维护三个可独立决定“完成”的状态源。

对现有 `enqueue`/`handoff` 增加接受 transaction 的内部方法，保留原公开包装，禁止在事务内另开 DbManager 连接。一次提交原子完成 request 去重、队列入队和必要的 inbox 绑定；数据库提交成功后才回复 accepted。

### 幂等与排队

同一 client_scope/request_id 加相同规范化载荷，返回原请求；不同载荷返回 conflict。载荷摘要覆盖 session、内容、附件标识、模型/策略选择和执行模式。JSON 对象字段顺序不应造成假冲突。不同 IM event_id 即使正文相同，也不能按文本哈希合并。

同一会话严格按服务接收顺序派发 `next_turn`，一次只有一个顶层回合；并发限额默认建议 2，队列每会话 100、全局 1000，作为 P0 压测后可调整的初始配置。满载明确返回 overloaded，不丢弃已 accepted 的请求。不同会话按轮转选择，避免一个长队列垄断服务。嵌套子代理继续其父子归属规则，不与顶层会话额度混算造成死锁；机器重型资源额度另由资源协调模块负责。

`steer` 与 `next_turn` 是不同语义。MVP 仅开放 `next_turn`；现有直接路径 steer 不改。P3 扩展 steer 时必须复用现有交付/未交付取消规则，客户端重连不得把未确认 steer 自动转成新回合。

### 跨进程交接

状态主线：`queued → dispatching → accepted_by_worker → running → completed/failed/cancelled`。另有 `waiting_approval`、`interrupted` 和 `recovery_required`。状态名最终由 P0 对齐现有 job/turn 枚举，不能只凭 UI 显示映射驱动执行。

1. Server 在短事务内选中队列项，CAS 更新 revision，固定 job_id 和输入摘要，写入 dispatching。事务外连接 worker。
2. worker 验证版本、服务域、worker generation、session、job_id 和载荷摘要。重复 job_id 返回已有回执，不重新执行。
3. worker 取得现有 ExecutionLease，再完成事务化队列 handoff、用户消息落盘和 receipt 更新，然后开始模型/工具调用。Server 不持有同一个 ExecutionLease 等待 worker，否则会自锁。
4. 现有 `Session::run_turn_origin` 的取锁与持久化要提取“传入已拥有租约”的内部入口；确保只有一条历史写入路径，不因队列 handoff 再追加一次用户消息。
5. 完成事件必须在终态、历史和账本已持久化后发布。终态通知不代表锁已释放；下次派发仍以实际 admission 为准。

旧 worker 只支持原 Submit 时，新服务拒绝向其发送服务管理任务；显示需要排空/升级。不能把任意 CLI arguments/environment 暴露为公共 RPC，服务端应由类型化参数生成受控 launch 参数。

## 7 故障恢复与重复执行边界

| 故障位置 | 恢复动作 | 禁止动作 |
|---|---|---|
| 入库前断线 | 客户端用同一 request_id 重试 | 以连接异常断言已执行或未执行 |
| 入库成功、accepted 回复丢失 | 查询/重提原 ID，返回已有记录 | 生成新 ID 自动重试 |
| dispatching 后、worker 接收前 Server 崩溃 | 查询固定 job_id 的 receipt；仅在可证明未接收且旧派发无法继续时重新派发同一 ID | 仅凭无 PID、超时或空日志判定未启动 |
| worker 接收后响应丢失 | 按 receipt/job 恢复观察 | 启动另一个相同任务 |
| worker 执行工具后崩溃 | 标记 interrupted/recovery_required，保留历史和诊断，等待用户显式续接 | 重放最后用户请求或自动重复工具 |
| Server 崩溃但 worker/supervisor 存活 | 重新连接该代际，恢复事件与审批 | 因服务心跳超时杀死或替换 worker |
| 数据库 busy | 有界、可取消重试；持续 busy 报错并保留原队列项 | 把错误解释成队列为空或任务完成 |
| receipt 或 job 文件缺失/损坏 | 标记恢复待确认，不推进该会话后续任务 | 新建空账本掩盖未知结果 |
| 系统休眠、时间回拨 | 用 OS 归属和代际核对；心跳仅表示响应性 | 根据墙钟超时接管仍存活实例 |
| 客户端事件游标过期 | 返回 resync_required，先取快照后从新游标订阅 | 静默跳过缺失事件 |

worker 存活但归属不明、原服务的请求可能仍在 IPC 中、执行过但终态落盘失败，均属于“结果未知”，不自动重试外部动作。取消超时也不等于取消成功。

新 Server 代际必须与 worker 握手并撤销旧控制代际，防止晚到的旧提交、取消和审批影响新任务；代际切换只更换控制连接，不使已有 worker 执行记录失效。交接尚未结清时阻塞同会话后续回合。

恢复需有操作入口：拟新增 `dcl service requests show ID` 和 `dcl service requests reconcile ID`，后者只核对原 worker、receipt、历史及进程身份，不启动模型。仍无法确认时，本机操作员可通过显式 `resolve ID --interrupted` 记录处置；只有确认执行者及其受管进程已退出，才释放会话派发阻塞。任何“重新执行”必须生成新 request_id、关联原请求，并明确确认可能重复外部副作用；IM 普通消息不能触发这种管理操作。禁止提供无条件按超时清锁的恢复捷径。

初版恢复承诺覆盖进程退出、连接丢失和经过测试的系统重启，不默认覆盖硬件断电或磁盘失效下的数据持久性。现有数据库采用 WAL/NORMAL；若需要断电后 accepted 必存，P0 应另行定义所有相关写入连接的同步策略并增加故障验证，不能仅凭事务 commit 声称断电安全。

本方案保证可验证的本地幂等接收、单会话排他和保守恢复；不承诺模型请求、Shell、Git push 或 IM 平台消息的端到端 exactly-once。对未知结果做显式处置比静默重复执行更重要。

## 8 RPC 与事件契约

首版 API 采用显式初始化和能力协商。服务端返回协议主/次版本、build、数据域 ID、server generation、功能 capability 和最大消息大小。主版本不兼容拒绝连接；缺能力拒绝调用，不静默降级。服务端鉴权后才返回内部路径等信息。

| 方法族 | 首版能力 |
|---|---|
| `server.initialize/status` | 身份校验、版本、ready/draining/recovery 状态 |
| `session.create/list/get` | 新建、查询、恢复历史；workspace 与模型显式绑定 |
| `request.submit/get/list/cancel` | 幂等提交、查询、取消指定请求；submit 默认 next_turn |
| `request.reconcile/resolve` | 仅管理端可核对和处置未知结果；不自动重放 |
| `session.queue/list/pause/resume` | 查询和控制后续派发，区分停止当前回合与暂停整个队列 |
| `event.subscribe` | 快照加 cursor、按 session/job 订阅、断线补读 |
| `approval.list/respond` | 查询待决审批，提交绑定精确任务的决定 |
| `server.drain/shutdown` | 宿主管理权限专用，普通 IM 用户无权调用 |

RPC 请求 `id` 仅关联一次传输；业务 `requestId` 在断线重试时保持不变。示例：

```json
{"jsonrpc":"2.0","id":7,"method":"request.submit","params":{"requestId":"client-unique-id","sessionId":"session-uuid","content":[{"type":"text","text":"检查这个项目的测试失败"}],"mode":"next_turn"}}
```

```json
{"jsonrpc":"2.0","id":7,"result":{"requestId":"client-unique-id","state":"queued","revision":1,"queueItemId":42}}
```

```json
{"jsonrpc":"2.0","method":"event","params":{"cursor":103,"sessionId":"session-uuid","requestId":"client-unique-id","type":"request.state","state":"running"}}
```

Server 上下文已鉴别 client_scope，禁止任意请求伪造其他客户端 scope。身份不由显示名称提供。

事件持久化优先覆盖接收、派发、审批、终态和错误。正文/工具大输出沿用 job 日志，增加稳定 job/source-offset 游标或批量 checkpoint；不逐 token 做 SQLite 事务。必须明确哪些 delta 可回放、哪些需要快照重建。客户端根据 cursor/source-offset 去重，快照返回对应水位，避免“取快照与开始订阅之间”丢事件。

每个订阅连接有界缓冲；慢客户端超过上限时断开并要求重同步，不拖住 worker，也不无限占用内存。读操作分页，消息和附件大小有限额。关键状态先落盘再通知；若状态提交后通知前崩溃，恢复扫描补出一次业务状态投影，不能重新执行任务。

终态事件建议保留 7 天后按水位清理，输出按既有日志策略限制大小；活跃、待审批和未知结果不按年龄清除。请求幂等 tombstone 与 IM 去重记录独立于可视事件留存，不能删日志时顺便丢去重能力。具体容量和留存值在 P0 冻结，并在客户端协商中公布 resync 边界。

已有 SDK stream-json 继续原协议；后续通过客户端适配层映射本协议，保留字段、退出码、控制回调和取消语义。不能直接把 JSON-RPC 响应写进旧 SDK 输出流。

## 9 IM Gateway

### 机器人身份与连接归属

机器人身份采用 `(platform, tenant_id, bot_account_id)`，来源是平台确认的稳定账号 ID，而不是 token 文本、进程 PID 或随机 adapter ID。更换 token 不应改变会话归属。同一个账号由多个 worker 服务时，IM 仍显示一个机器人；多个机器人账号是独立配置与路由。

在一个服务域内，只允许一个账号 connector 接收事件。为阻止同一 OS 用户在两个 data-dir 意外连接同一机器人，P4 增加用户级账号锁，位于共享本机协调根的独立 `im-accounts/` 命名空间，使用经过测试的 core OS 锁与身份辅助函数，不创建第二套资源队列数据库。与现有协调设计共同确定路径和 canonical 规则。

账号锁跨 data-dir 生效，但仅在相同 OS/内核域内。另一台机器、其他用户或不同协调根不受该锁保护；初版只支持一个机器部署该机器人，跨主机高可用另行设计。旧版 Desktop 不认识新账号锁，因此迁移前必须显式关闭旧 connector，不能宣称新锁可约束旧程序。

### 会话路由

路由唯一键为 platform、tenant、bot account、chat、thread 和可选 sender。默认按聊天/话题共享会话；私聊自然按对应 chat 隔离。群聊若需“每位用户独立上下文”，配置 sender 隔离模式，不能运行中悄悄更改映射键。

建立路由和创建会话必须同一事务，唯一约束决定并发胜者。无项目绑定时只提示管理员完成配置，不让第一条消息任意选择服务器目录。绑定包含可信 workspace、默认 provider/model、权限策略、允许用户/群、是否允许显式取消及审批。

先支持文本和固定命令：`/new` 建新会话并更新本路由、`/status` 查询本路由、`/cancel` 取消本路由指定活动请求。代码执行的 prompt 不得伪造这些控制消息；控制命令在入队前由网关解析、鉴权并审计。旧路由历史保留，改绑需要明确管理员动作。

### 入站持久接收

规范化消息显式携带 event_id、message_id、bot_account_id、tenant_id、chat_id、thread_id、sender_id 和事件类型。当前 UnifiedMessage 的 raw_data 可辅助迁移，但不能作为唯一的隐含身份来源。编辑/撤回消息按事件类型处理，初版不自动重新执行已处理正文。

接收顺序：验证来源/签名与时间窗口 → 校验账号及用户授权 → 规范化 → 同事务写 inbox、路由/会话、request 和 queue → 返回平台成功确认。数据库失败不得提前确认“已接收”。WebSocket 或长轮询 adapter 也需要提供“持久接收后才推进 ack/cursor”的接口，不能沿用先更新 offset 再向内存 channel 发送的流程。

平台重复投递相同 event_id 只关联原请求；摘要不同则记冲突，不能覆盖原内容。去重记录在平台可重投期间保留；实际时长由对应平台官方规范和实测确定，P4 发布前冻结。过期删除需要保留业务幂等 tombstone 或明确重放边界，不能仅清空 inbox。

### 回复和未知发送结果

业务回复先写 outbox 再发送，唯一键建议为 `(bot_account_id, request_id, reply_kind, revision)`。优先使用平台支持的幂等键和稳定消息 ID；流式卡片更新复用同一 message ID，不能每个 token 发送一条新消息。

平台已收到但本机未落盘发送结果时，标记 ambiguous，先查询或使用平台幂等机制恢复；平台无法查询或去重时不盲目重发，提供管理员处置。429/网络重试有上限和退避，单次回复失败不使已完成模型任务重新执行。

P4 先完成非流式最终回复闭环；流式卡片、图片、文件、Telegram、企业微信和钉钉分后续阶段独立验收。“有 adapter 文件”不等于该平台已可作为 Server 接入渠道。

## 10 权限与审批

本地 IPC 以当前 OS 用户为信任边界：Unix 私有目录/文件权限，Windows 当前用户 DACL、拒绝远程 named pipe。元数据文件和凭据引用应拒绝符号链接或 reparse-point 替换。不同客户端可持有不同 capability，但同用户恶意进程不在隔离承诺内。

服务只接收类型化 workspace/provider/model/permission 参数，在服务端重新做信任和权限检查。排队时保存请求意图和策略版本，执行前重新核对当前策略；权限收紧立即生效，配置变宽不得让旧队列任务自动获得此前未授权的权限。执行时不得沿用上一个请求遗留的环境变量、模型、MCP、cwd 或 full-access 状态。

IM 用户不是本机 owner。必须先配置允许的账号/群和 workspace；禁止仅凭机器人 token 的存在把所有群成员都提升为本机操作员。群聊可见的审批卡片不代表所有看到卡片的人都可批准。

审批记录绑定 approval_id、session_id、job_id、tool_call_id、参数摘要、策略 revision 和执行代际。多个已授权客户端可显示同一审批；首个有效决定通过 CAS 生效，后续响应返回 already_resolved。旧审批、错误群聊、错误用户和其他任务的决定均不得释放工具执行。

客户端断开时审批保持 pending，不默认允许；根据请求配置超时后拒绝或取消，不能让后台服务永久隐藏等待。取消回合时撤销相关审批，worker 恢复后先校验审批是否仍属于该活跃调用。审批 UI、目标提议、AskUserQuestion 和工具 elicitation 分别有类型，不能把普通聊天回复当作任意控制响应。

正文、模型凭据、bot token、完整 Shell 参数默认不进入服务诊断日志。状态接口可显示关联 ID 和脱敏错误；详细请求记录仍服从既有显式配置。

## 11 Desktop 和 dcd-server 迁移

保留 dcd-server 的现有命令、HTTP 路由、端口、令牌、TLS 和静态前端能力。目标是让它成为 HTTP/Web 网关，执行请求转给共享 Server；Desktop 原生文件对话框、窗口、剪贴板等能力继续由 Desktop 提供。

迁移单位是整个会话执行路径，不是某一个按钮：聊天、队列、停止、审批、模型选择、恢复、事件、目标和子代理状态必须一起对齐。先通过 feature flag 选择一组会话试点；会话处于哪种模式由持久记录决定，不随某次连接成功与否切换。

1. 把纯业务的会话/队列上下文从 `src-tauri` 提取到 core 服务层；保留 HTTP 入参/出参适配。
2. 增加 `ExecutionBackend` 抽象：legacy 与 server 两个实现，迁移期间同一会话只能选择一个。
3. server 模式的 chat/queue/stop/approval 都走 RPC，事件转换为原 SSE/UI 协议；保留附件、工具 ID、turn ID 和恢复语义。
4. 迁移 scheduler、IM、dream/team 等常驻宿主前分别盘点所有启动点，选定单一 owner。Desktop 关闭不再默认结束已托管任务，但退出提示必须反映真实行为。
5. 删除旧执行路径前完成真实 Desktop、浏览器和手机远程连接回归；Android 本机模式继续独立，不因桌面迁移受损。

Server 不可用时，已选 server 模式的请求报可恢复连接错误，保留输入和 request_id；不自动 fallback 到 legacy 再执行一次。旧 Desktop 仍可能直写同一个数据库，已有 ExecutionLease 只能防止重叠回合，不能完整执行新的模式策略；正式切换要求升级全部写入端，或者在并存期使用隔离 data-dir。

特别是旧 Desktop queue dispatcher 不认识 server_session_owners，不能与新服务共消费同一托管队列。P1 就应给升级后的直接执行和旧队列入口增加模式检查；P6 才完成实际转发。MVP 验收和试用先使用隔离 data-dir；在所有写入端确认升级前，不对旧 Desktop 使用的生产数据目录启用托管队列。迁移不能只增加新服务自己的检查。

## 12 兼容升级和回退

| 场景 | 规则 |
|---|---|
| 未启用服务 | 原 CLI、SDK、Desktop 按已有行为运行 |
| 新 CLI 连接旧 Server | 主版本/能力不符时明确拒绝；不自动换一种执行方式 |
| 新 Server 遇到旧 worker | 不派发服务任务；等待旧任务结束后重建兼容 worker |
| 同数据目录独立 CLI 正在执行 | Server 等待或返回外部 owner 占用，不能强制抢锁 |
| standalone 在 Server 排队期间尝试执行 | 可能先取得现有锁；只保证不重叠，不承诺混合模式全局 FIFO；升级后客户端对托管会话主动拒绝绕行 |
| 升级二进制 | 排空、停止、安装新版本、握手后恢复队列；旧 worker 存活时保留其可执行路径和版本 |
| 降级 | 先停止 connector 和派发，结清活动/未知任务，核对 schema 兼容；不能恢复旧数据库覆盖新任务结果 |

数据库迁移先做增量表/列，保留旧读路径；任何不可逆 migration 先备份并规定最低版本。不要仅依赖新字段阻止旧二进制写入，因为旧代码可能完全不检查版本。不能兼容时，要求所有写入端停止后迁移，提供明确检查命令和失败信息。

回退到独立模式必须显式完成：停用 IM、暂停/处理队列、确认 worker 状态、取消托管标记，再由用户选定会话独立恢复。保留账本与证据；不删除 pending/ambiguous 项来让状态变绿。

`service install/uninstall` 留到 P5：先支持用户级托管，不默认安装系统级服务。Linux systemd user、macOS LaunchAgent、Windows 用户级后台启动分别实现与验证；Windows 的具体托管机制在 P5 spike 确定，未验证前不宣传 Windows 服务安装已支持。卸载只移除自身托管注册，不删除会话、凭据和用户文件。

## 13 分阶段工作包

| 阶段 | 实施范围与主要文件 | 交付物 | 退出条件 |
|---|---|---|---|
| P0 契约和基线 | 核对最新 main/任务登记；审计所有执行入口、queue、worker、审批、scheduler；与资源协调提案对齐 | API/状态机/错误码/能力矩阵；正式迁移设计；故障注入测试清单 | 明确原 worker Submit 缺口、legacy 混用边界、worker 生命周期和副作用歧义；现有相关测试建立当前基线 |
| P1 可靠请求与 worker 交接 | core `services/server/`、`input_queue`、`session_worker`，CLI `persistent_worker`/`session` | 类型化 Submit、receipt 查询、事务化入队/handoff、幂等/CAS/取消/恢复单元和进程测试 | AC04–AC09 的本地 mock 场景通过；不启动 IM，不改默认 CLI |
| P2 本机 Server | 新 `crates/server`、workspace 清单、CLI `serve` 和最小 `service start/status/stop` | IPC、握手、发现、单实例、队列调度、事件/审批协议；最小测试客户端 | AC01–AC03、AC10–AC12 通过；10 个并发启动者仅一个服务；旧接口不变 |
| P3 CLI 客户端 | `args`、`server_frontend`、`worker_frontend` 渲染适配、帮助与连接错误 | `--server`/`--standalone`；聊天、队列、取消、审批、重连；端到端 CLI 测试 | AC13、AC20 及 Linux PTY 通过；Windows named pipe/ConPTY、macOS 本地 IPC 分别验收后声明平台支持 |
| P4 飞书闭环 | core IM 类型、connector ownership、route/inbox/outbox；迁移旧接线的 opt-in 配置 | 一个机器人、多个会话和 worker；非流式回复；授权/重复事件/审批/恢复测试 | AC14–AC17 先本地 mock，后真实飞书；旧 connector 关闭且不会随 Desktop 启动重复连接 |
| P5 常驻与运维 | service 管理、安装器、日志轮转、诊断、版本/迁移检查 | 用户级托管、升级/排空/卸载说明；多平台脚本 | AC18 及系统重启/登出/异常退出场景逐平台通过 |
| P6 Desktop 统一 | `bridge/routes/chat/input_queue/im`、commands、scheduler、前端服务状态 | ExecutionBackend 适配、旧路由兼容、sidecar 打包、按会话迁移 | AC19；Desktop/Web/手机远程与 CLI 交叉操作完整通过，才能移除旧路径 |
| P7 后续增强 | 按需求独立立项 | 流式卡片、多账号/其他平台、远程网关、自动服务模式 | 每项单独验收；不作为前面阶段完成条件 |

开发顺序固定为 P0 → P1 → P2 → P3 → P4。P5 和 P6 的顺序可按部署需求调整，但服务行为与 worker 协议未稳定前不大规模改前端。每阶段独立提交，不把迁移、UI 重构和所有 IM 适配器塞进一个 PR。

跨阶段共改高风险文件：`session.rs`、`persistent_worker.rs`、`input_queue.rs`、Bridge chat/queue。每阶段开始重新检查 main、未合入分支及等价内容；不沿用本设计快照替代实现时的代码审查。

## 14 需求与验收证据

以下 AC 全部处于“未实现、未执行”状态；它们是后续验收要求，不是本次结果。规划本身的 R1–R8 见 [任务记录](deepseek-code-server-plan-records/README.md)。

| 编号 | 场景与必须观察的断言 | 层级及证据目标 |
|---|---|---|
| AC01 | 10 个真实进程同时 `service start`，同 root 仅一个锁 owner/listener；各调用拿到相同 server_id；重复 status 不启动模型 | 多进程集成，`runs/P2/AC01/` 的 PID 身份、锁、握手、模型请求计数 |
| AC02 | 路径别名连接同服务；不同 data-dir 隔离会话；WSL/native Windows 不错误合并；错误 ACL/替换端点拒绝 | 各平台集成，`runs/P2/AC02/` |
| AC03 | 活服务失去响应不能被抢占；PID 复用不杀无关进程；真正退出后只清理旧代际资源 | 故障注入，`runs/P2/AC03/` |
| AC04 | 相同 ID/载荷并发提交得到同一个 queue/job；不同载荷冲突；只产生一条用户消息和一次顶层模型调用 | DB 与真实 CLI mock，`runs/P1/AC04/` |
| AC05 | 同 session 连续两请求不重叠且按序；不同 session 在额度内并行；finalize 未释放时不会重复/丢失下一请求 | barrier 控制进程测试，`runs/P1/AC05/` |
| AC06 | 在入库前后、派发前后、receipt 前后、工具副作用后、终态提交后杀服务/worker；按第 7 节恢复，marker 不重复 | 每个边界独立日志与 DB/marker 证据，`runs/P1/AC06/` |
| AC07 | 数据库持续锁定、磁盘写失败、损坏 receipt；请求不消失、不假完成、不自动重放；错误含安全诊断 | 本地故障 fixture，`runs/P1/AC07/` |
| AC08 | 取消 queued/running/waiting_approval/finalizing；精确定位任务，活动子进程和审批释放，后续队列是否继续符合命令语义 | 进程树及持久状态，`runs/P1/AC08/` |
| AC09 | standalone 与 Server 同会话竞争，仅一回合执行；旧 worker/主协议不兼容时拒绝，不静默回退 | 混合版本与混合入口，`runs/P1/AC09/` |
| AC10 | 终端断线、Server 重启后重连；事件游标无重复显示，快照与订阅无空窗，过期游标明确重同步 | 事件记录对账，`runs/P2/AC10/` |
| AC11 | 慢订阅者、超大消息、队列满；内存有界，服务可取消，其他会话继续；过载回复不丢已接收任务 | 压力/背压记录，`runs/P2/AC11/` |
| AC12 | 两客户端同时答审批只有一结果；撤权、错会话、旧代际、取消后的迟到批准全部无工具副作用 | 本地 mock 与 marker，`runs/P2/AC12/` |
| AC13 | 真实终端连接、输入、滚动、中文、Ctrl+C、审批、脱离/重连；print/stream-json 默认输出和退出码不变 | Linux PTY、Windows ConPTY 分开，`runs/P3/AC13/` |
| AC14 | 同机器人启动第二 connector 被拒绝；不同 root 仍按账号排他；不同账号不串消息；旧 Desktop 接线明确停用 | 本机账号锁及连接计数，`runs/P4/AC14/` |
| AC15 | 同飞书 event 重投 20 次只生成一个请求；不同用户/群/话题按策略隔离；DB 失败前不能确认接收 | mock inbox/queue/平台 ACK 对账，再真实飞书，`runs/P4/AC15/` |
| AC16 | IM 发送成功但回执丢失；平台可去重时恢复同消息，不可确认时 ambiguous；重启不重新调用模型 | mock 出站请求与消息 ID，`runs/P4/AC16/` |
| AC17 | 未授权群/用户、伪造 callback、错审批卡片都不执行；合法用户在指定 workspace 审批后执行且只回复所属路由 | mock 权限、真实账号验证分开，`runs/P4/AC17/` |
| AC18 | drain 超时不谎报停止；OS 托管重启不产生第二 owner；升级/回退保留队列和未知任务；卸载保留数据 | Linux/macOS/Windows 各自记录，`runs/P5/AC18/` |
| AC19 | CLI、Desktop、Web 同时观察/排队/停止同一托管会话；断线不重复执行；原 SSE/附件/权限/手机远程保持兼容 | 真实 Desktop、浏览器及接口对账，`runs/P6/AC19/` |
| AC20 | A/B 会话交替使用不同 cwd/provider/env/MCP/权限；B 不继承 A 的身份和 full-access；独立 worktree 文件互不覆盖 | 真实 worker mock 请求、路径和权限证据，`runs/P3/AC20/` |

现有可复用测试目标，实施时先列出实际测试名和数量再执行：

```bash
cargo test --locked -p deepseek-code-core --test session_concurrency
cargo test --locked -p deepseek-code-core --lib services::input_queue::
cargo test --locked -p deepseek-code-core --lib services::session_messages::
cargo test --locked -p deepseek-code-cli --test session_worker
cargo test --locked -p deepseek-code-cli --test session_messages
cargo test --locked -p deepseek-code-cli --test session_trust
cargo test --locked -p deepseek-code-cli --test standalone
cargo test --locked -p deepseek-code-cli --test sdk
cargo test --locked -p deepseek-code-desktop --test input_queue_bridge
cargo test --locked -p deepseek-code-desktop --test server_mode_bridge
```

建议新增的测试文件为 `crates/cli/tests/app_server.rs`、`app_server_recovery.rs`、`server_frontend.rs` 和 core `tests/im_gateway.rs`；这些目前尚不存在。协议/生命周期单元测试跟随新模块。每个崩溃边界独立 case，不用一个“启动成功”测试代替恢复正确性。

任何阶段修改 core/CLI 后，按 `docs/cli-regression-tests.md` 执行完整必跑命令；修改 Desktop/前端后另按 `docs/desktop-regression-tests.md` 执行。Linux 先按仓库说明加载构建环境，Cargo 串行，测试子进程清除宿主内部 worker 环境并隔离 data-dir/协调目录。现有测试列表与环境要求以实施时的文档为准。

```bash
git diff --check
cargo test --locked --no-fail-fast -p deepseek-code-core --lib --tests
cargo test --locked --no-fail-fast -p deepseek-code-cli
cargo check --locked -p deepseek-code-desktop --all-targets
# 修改 src/ 或 src-tauri/ 时追加
npx tsc --noEmit
npm run test:run
```

新增 server 包后另运行该包的完整测试与 all-targets check。真实浏览器按仓库要求使用 deepseek-browser-use；不能用组件测试冒充 Desktop 界面验收。Windows IPC/ACL/ConPTY、macOS IPC/托管、真实飞书均独立报告；本地 mock 通过不能代替平台和账号结果。

每条证据至少保存基准提交、平台与二进制版本、完整命令、退出码、实际执行/失败/忽略数量、模型/工具/IM 请求次数和断言。过滤器匹配 0 项即未验证；进程 exit 0 不代表 AC 全部通过。不预填测试通过数。

## 15 风险与必须冻结的事项

| 风险或未知 | 处理方式与冻结时点 |
|---|---|
| 会话编排仍在 CLI，直接抽走会牵动 hooks、SDK、权限和压缩 | P0 先定义最小 worker adapter；首版不大搬 Session |
| queue 的事务交接与 Session 的历史写入可能重复 | P1 明确唯一历史写入入口，用 DB 行数与调用次数断言 |
| Server、worker 和旧 Desktop 都可能认为自己能派发 | P1 的锁/receipt 与 P6 的会话迁移模式共同约束，旧二进制不能获得不存在的兼容保证 |
| 现有服务租约到期并不证明旧 owner 已结束 | 新 Server 和 connector 使用 OS 锁；scheduler 等迁移逐一审计副作用边界 |
| Server 进程环境与 worker 的进程级状态污染 | 保留每会话 worker，类型化参数和允许的环境项，执行前清理并测试 |
| 平台 ack、去重窗口和发送查询能力不一致 | P4 查对应平台官方协议并冻结适配器合同；无可靠能力时保持 ambiguous |
| 用户级账号锁与 I8 协调目录重复设计 | P0/P4 对齐同一个路径与锁辅助模块，不依赖 I8 尚未实现的资源队列 |
| 新增 IPC 与旧 HTTP 有两套客户端协议 | 核心业务模型共用，传输适配独立；保留版本和映射契约测试 |
| 用户期待所有 slash 菜单立即可用 | P3 公布 capability 清单；未迁移功能明确报错，不假装完整替代 CLI |
| 无头服务凭据、PATH、keychain 环境不同于终端 | P5 验证实际托管上下文；缺凭据明确停止任务，不复制终端全部环境 |
| 不同会话写同目录仍相互覆盖 | 默认提示共享目录，提供显式 worktree 绑定；不把 Server 宣称为文件冲突保护 |

性能阈值在 P0 用隔离本地 mock 建立：记录启动/握手时间、空闲 RSS/CPU、SQLite 写入频率、队列延迟和事件积压。正式阈值应写入阶段验收，不能用未测量的“低开销”承诺发布。首版限制并发、队列和缓冲，避免无上限增长；不引入每个客户端每秒写一次数据库的心跳。

## 16 首个实施任务

下一步只启动 P0，建议任务名 `server-contracts`。创建任务分支前先更新 `branch-tasks.md`，从最新 main 重新确认本设计的源码事实与未合入工作。不要直接从本文件的历史 SHA 开发并覆盖后续修复。

P0 的具体输出为：

1. 一张覆盖 CLI 普通/print/SDK、持久 worker、后台子代理、Desktop、Bridge、IM、scheduler 的执行入口与 owner 表。
2. 已冻结的请求/回执/审批/事件 schema、兼容版本规则和事务边界；尤其确认传入 ExecutionLease 与唯一历史写入的接口。
3. 测试夹具设计与每个故障注入位置，明确 receipt 与工具副作用之间无法原子化的窗口。
4. 当前基线相关测试结果及精确日志；资源协调、队列和运行时其他任务的集成次序。
5. 供 P1 实现的最小文件改动清单，不同时迁移 Desktop 或接入真实机器人。

文档完成后不自动开始 P0 的代码实施。2026-11-13 的规划交付与静态检查记录见 [README.md](deepseek-code-server-plan-records/README.md) 和 [validation.json](deepseek-code-server-plan-records/validation-20261113.json)。
