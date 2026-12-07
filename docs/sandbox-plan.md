# 沙箱增强计划（参考 Codex）

本文档供新会话直接接手实现。写于 2026-12-05，基准为 main 37ea8684；Codex 参考代码在 `~/code/codex`（358e46452，Apache-2.0，借鉴实现时保留出处注释，不整段复制）。

## 现状

dcl 已有沙箱，按 Claude Code 的设计实现，默认关闭。用户文档：`deepseek-code-docs/cli/sandbox.md`。

- 入口：[sandbox.rs](../crates/core/src/tools/sandbox.rs)。
  - `settings` 依次合并数据目录 `config/settings.json`、项目 `.claude/settings.json`、`.claude/settings.local.json` 的 `sandbox` 段，网络域名列表累加。
  - `policy` 生成 `{writable, network, network_rules, allow_unsandboxed}`；`effective_policy` 在 `--full-access` 且处于 bypass 模式时返回 `None`。
  - `wrap` 生成实际命令：Linux 用 `bwrap --ro-bind / / --dev /dev --proc /proc --die-with-parent`，可写路径 `--bind`，断网或域名过滤时 `--unshare-net`；macOS 拼 `sandbox-exec` 的 SBPL profile（未在 macOS 实测）；Windows 直接报错。
  - 域名过滤：主机上的 HTTP/CONNECT 代理，Linux 沙箱内由 `dcl __sandbox-bridge` 把 Unix socket 转成本地端口。
- 调用方：Bash 在 [tools/mod.rs](../crates/core/src/tools/mod.rs) 约 2356 行（`dangerouslyDisableSandbox` 分支）；Python 在 [python.rs](../crates/core/src/tools/python.rs) 约 778 行；策略由 [builtins.rs](../crates/core/src/native_engine/tool_loop/builtins.rs)、[shell_cwd.rs](../crates/core/src/native_engine/tool_loop/shell_cwd.rs)、[pinned_shell.rs](../crates/core/src/native_engine/pinned_shell.rs) 通过 `effective_policy` 注入为 `__sandbox`。Bash PTY 在开启沙箱时明确拒绝。
- 只管子进程：Write、Edit 等在 dcl 进程内写文件的工具不受沙箱限制，只受权限检查。
- 相关但独立：[protected_paths.rs](../crates/core/src/permissions/protected_paths.rs) 让 `.git`、`.vscode`、`.idea`、`.claude`、`.deepseek-code` 和 shell 配置文件的编辑始终需要确认；这是审批规则，不是沙箱。
- 测试：`crates/core/tests/mcp_tools/sandbox_defaults.rs`、`full_access.rs`，`crates/cli/tests/sandbox/sandbox_network.rs`，以及 sandbox.rs 内的单元测试。

## 需求

1. 沙箱设置改为从项目的 `.agents/` 下读取。
2. 增加受保护文件夹：可写目录内的指定子目录在沙箱中保持只读。
3. 增加三种沙箱模式：`read-only`、`workspace-write`、`danger-full-access`。
4. 增加 Linux 额外加固（seccomp、no_new_privs、命名空间隔离）。
5. Windows 沙箱：本期只调研，结论见文末，不实现。

## 设计

### 1. 设置位置改为 `.agents/`

- 项目层改读 `.agents/settings.json` 和 `.agents/settings.local.json`，合并顺序不变：用户 `config/settings.json` → `.agents/settings.json` → `.agents/settings.local.json`。
- 只改 `sandbox` 段的读取（含随沙箱一起收集的 `WebFetch(domain:...)` 允许规则）。`.claude/settings*.json` 的其他用途（权限规则、hooks 等，见 `grep -rn '\.claude/settings' crates`）不在本期范围。
- “不再询问此主机”目前把 `WebFetch(domain:...)` 写进 `.claude/settings.local.json`（见 [permission_updates.rs](../crates/core/src/services/permission_updates.rs) 与 builtins.rs 的 `approve_sandbox_host`）。改为写 `.agents/settings.local.json`，保证写入位置和读取位置一致。
- 不读旧的 `.claude/settings*.json` 中的 `sandbox` 段，也不做迁移（开发阶段项目，见“不兼容旧数据”的约定）。文档里写明位置变化。
- `.agents/settings.local.json` 应被 git 忽略；dcl 首次写入时如项目有 `.gitignore` 且未忽略，参照现有 `.claude/settings.local.json` 的处理方式（先查现有行为再决定，不新增提示行）。

### 2. 受保护文件夹

参考 Codex `protocol/src/permissions.rs` 的 protected metadata（`.git`、`.codex`、`.agents`）和 `linux-sandbox/README.md` 的挂载顺序。

- 默认受保护：每个可写根目录下的 `.git/hooks`、`.git/config`、`.agents`、`.claude`、`.deepseek-code`。`.git` 为文件时（worktree 的 `gitdir:` 指针），保护文件本身和它所指仓库（commondir）的 `hooks`、`config`。
- 实现时的调整（2026-12-06）：沙箱已默认开启，保护整个 `.git` 会让所有 agent 的 `git commit` 默认失败（Super Agent 的 Coder/Tester 流程直接卡死）。能逃出沙箱的是钩子和可指定程序的配置，`git commit` 不写这两处，因此只保护它们。缺失的 `.git` 不放占位目录：空 `.git` 会被 dcl 的记忆作用域、git 快照和会话身份当作仓库。Linux 只为缺失的 `.agents`、`.claude`、`.git/hooks` 建空占位目录，随命令结束（后台命令随任务结束）在仍为空时删除。
- 配置：`sandbox.filesystem.protect`（追加）和 `sandbox.filesystem.allowWriteProtected`（显式放开某个默认项，例如需要沙箱内 `git commit` 时放开 `.git`）。
- Linux：在 `--bind <root> <root>` 之后追加 `--ro-bind <root>/.git <root>/.git`；路径不存在时挂 `/dev/null` 到第一个不存在的组件上，防止沙箱内新建同名目录绕过（Codex 同样做法）。路径中有符号链接时同样处理。
- macOS：在 `allow file-write*` 之后追加 `(deny file-write* (subpath ".../.git"))`，SBPL 后写的规则优先。
- 与 `protected_paths.rs` 的关系：沙箱保护作用于子进程，审批规则作用于 Write/Edit；两份名单收敛到一个常量，避免不一致。
- 影响：沙箱内 `git commit`、`git checkout` 会失败。这与 Codex 默认行为一致；在失败信息中给出被保护的路径，让模型能说明原因，而不是反复重试。

### 3. 三种沙箱模式

参考 Codex `app-server-protocol` 的 `SandboxMode` 与 `SandboxPolicy`。沙箱模式与权限模式（plan/default/acceptEdits/auto/bypass）互相独立：前者决定命令能做什么，后者决定什么时候问人。

- 设置：`sandbox.mode`，取值 `read-only`、`workspace-write`、`danger-full-access`。
  - 默认开启：未设置 `mode` 且未设置 `enabled` 时为 `workspace-write`（用户 2026-12-05 决定）。`enabled: false` 视为 `danger-full-access`，`enabled: true` 视为 `workspace-write`。
  - 默认开启但当前平台没有可用后端（Windows、Linux 未安装 bwrap 或无法创建 user namespace、macOS `sandbox-exec` 探测失败）时：不包裹命令，在会话启动信息中给出一行警告，说明沙箱未生效以及如何安装或关闭。只有用户显式设置了 `mode` 或 `enabled: true` 时，后端不可用才让 Bash/Python 报错（现有行为）。这样默认开启不会让 Windows 和未装 bwrap 的 Linux 直接无法使用。
  - 默认开启后，现有依赖沙箱外写入的用法会受影响（例如写 `~/.cache`、全局 npm/pip 安装、`git commit` 写 `.git`）。实现时用 CLI 回归清单和本仓库的日常命令实测，把常见需要的路径（如各语言包管理器缓存）评估后决定是否加入默认可写列表，并在文档中列出。
  - 测试与 CI：现有测试大量直接运行 Bash，默认开启后在没有 bwrap 的 CI 上会走“警告并不包裹”分支；有 bwrap 的环境会真正包裹。需要确认两种环境下现有测试都通过，必要时测试夹具显式设置模式。
  - CLI 参数 `--sandbox <mode>` 覆盖设置，只作用于本次启动；`--full-access` 继续等价于 bypass + `danger-full-access`。
- `read-only`：
  - 子进程：只有系统临时目录可写（Codex 的 ReadOnly 连临时目录都不给；dcl 的 Python 工具把脚本写在临时目录，需要保留读权限，可写性按实现时的测试结果决定，并写进文档）。
  - 网络默认关闭，`sandbox.network` 显式配置时按配置。
  - dcl 进程内的写文件工具（Write、Edit、NotebookEdit、apply_patch 类）也必须拒绝写入工作区，否则只读模式形同虚设。在工具派发前统一检查，错误信息指明当前是 read-only 模式。
- `workspace-write`：现有行为，加上第 2 项的受保护文件夹。
- `danger-full-access`：不包裹子进程。
- 显示：`/status`、`/config` 和启动信息显示当前沙箱模式；`/config` 里可切换（复用现有设置面板，不新增独立命令）。切换后从下一次工具调用生效。
- app-server：Codex 协议的 `thread/start`、`turn/start` 带 `sandbox`/`sandboxPolicy` 字段。当前 [app_server.rs](../crates/cli/src/app_server.rs) 忽略它们；本期把 `sandbox` 映射到子进程的 `--sandbox`，这样 ds-harness-remote 选择的模式能生效（[headless.rs](../crates/cli/src/headless.rs) 的 `Launch` 需要加字段，模式变化时换子进程）。

### 4. Linux 额外加固

参考 Codex `linux-sandbox/src/seccomp.rs`、`linux-sandbox/README.md`、`process-hardening`。

- 实现时的调整（2026-12-06）：不加 `--unshare-pid`。沙箱默认开启后，每条命令各有一个 PID 命名空间，后一次调用看不到、也停不了前一次调用在后台启动的服务，命令输出的 PID 对 dcl 的进程树清理也没有意义（`task_input`、`interrupt_signals`、`toolscript_bridge` 等测试因此失败）。seccomp 不经 `__sandbox-exec`，而是在子进程 exec bwrap 之前用 `pre_exec` 安装，bwrap 及其后代都继承；域名过滤时由 bridge 为它启动的命令再叠加一层。
- bwrap 参数增加 `--unshare-user --unshare-pid --new-session`（`--new-session` 防止通过 TIOCSTI 向外部终端注入输入；PTY 模式另议，目前 PTY 与沙箱互斥）。
- 在沙箱内、执行用户命令之前设置 `PR_SET_NO_NEW_PRIVS` 并安装 seccomp 过滤器。实现方式：bwrap 之后先执行 `dcl __sandbox-exec <policy> -- <shell> ...`（复用现有 `__sandbox-bridge` 的入口模式），由它安装过滤器后 `exec` 目标程序。依赖 `seccompiler`（Codex 同款）。
- 过滤规则：
  - 始终拒绝：`ptrace`、`process_vm_readv`、`process_vm_writev`、`io_uring_setup`、`io_uring_enter`、`io_uring_register`（io_uring 可绕过 socket 过滤）。
  - 断网时：拒绝 `socket`、`socketpair` 之外的 AF_UNIX 以外的地址族（AF_INET、AF_INET6 等），以及 `connect`、`bind`、`listen`、`accept` 等；`--unshare-net` 之外再加一层。
  - 域名过滤时：bridge 建好后允许 IP socket（只能连到 bridge 的本地端口，因为在独立网络命名空间里），拒绝新建 AF_UNIX socket（防止连到主机上的其他 Unix socket），保留 `socketpair`。
  - 网络开放但文件受限时：拒绝 AF_VSOCK。
  - 被拒绝的系统调用返回 `EPERM`，不杀进程。
- bwrap 不可用时的提示：现在只在执行时报错。改为在启用沙箱的会话启动时探测一次（复用 `available_backend`），包括“bwrap 存在但无法创建 user namespace”的情况（部分发行版、容器内），在启动信息中给出一行警告。不内置 bwrap 二进制（Codex 会内置；dcl 暂不做，避免分发 GPL 组件，见“待定”）。
- 不做：Landlock 路线（Codex 已标为 legacy，因无法隔离 Unix socket）。

## 实现顺序

每项单独合入 main（测试和 CI 通过后），按以下顺序：

1. `.agents/` 设置位置（小改动，先做，后面的设置都放在新位置）。
2. 三种模式的设置解析与 `policy` 改造，含 read-only 对进程内写文件工具的拦截。
3. 受保护文件夹（Linux 与 macOS 两套生成逻辑，共用名单）。
4. Linux 加固（`__sandbox-exec`、seccomp、bwrap 参数、启动探测）。
5. app-server 传递沙箱模式。
6. 用户文档 `deepseek-code-docs/cli/sandbox.md` 随每项同步更新（同名 docs worktree）。

## 需求与验证

实现前在此补全命令，完成后填结果与证据路径（`dev-support/deepseek-code`）。

- R1 `.agents/` 读取：单元测试——只在 `.agents/settings.json` 配置时生效、`.claude/settings.json` 中的 `sandbox` 不再生效、local 覆盖顺序；“不再询问”写入 `.agents/settings.local.json` 后下一次调用直接放行。
- R2 受保护文件夹：Linux 集成测试（参照 `sandboxed_commands_write_only_to_allowed_paths_and_can_lose_network`）——沙箱内写 `<ws>/.git/x`、新建不存在的 `<ws>/.agents`、经符号链接写 `.git` 均失败，写 `<ws>/src/x` 成功；`allowWriteProtected` 放开后成功；worktree 的 `gitdir:` 目标同样受保护。macOS 在 Mac 测试机上跑同一组用例。
- R3 三种模式：单元测试覆盖设置解析（含 `enabled` 兼容）；集成测试——read-only 下 Bash 写工作区失败、Write/Edit 工具被拒、Python 仍能运行；`--sandbox` 覆盖设置；danger-full-access 不包裹。CLI 端到端（mock 模型）验证 `/status` 显示。
- R4 Linux 加固：集成测试——沙箱内 `ptrace` 类操作（如 `strace true`）失败；断网时 `python -c 'socket.socket()'` 连接失败；域名过滤时连接主机上的 Unix socket 失败而代理访问正常；io_uring 被拒；无 user namespace 时启动出现警告（可用 `unshare` 模拟或在容器中验证，写明实际验证环境）。
- R5 app-server：`crates/cli/tests/sessions_misc/sdk/app_server.rs` 增加用例，`thread/start` 带 `sandbox: "read-only"` 时子进程参数含 `--sandbox read-only`，写文件被拒。
- 回归：按 `docs/cli-regression-tests.md` 选择 sandbox、Bash、Python、PTY、full-access 相关条目；Windows 上确认开启沙箱仍是明确报错。

### 结果（2026-12-06）

每项都在合入前跑了 GitHub CI（ubuntu-22.04、macos-15、windows-latest 的 Runtime 套件）和 Mac 测试机全量 core、CLI 回归（`temp/mac-run.sh`，与 main 基线比较无新增失败）。本机（Debian，bwrap 可用）的运行日志在 `~/code/deepseek-code-dev/logs/`。

- R1 已实现并验证：`tools::sandbox::tests::settings_merge_and_policy_lists_writable_paths`、`permission_updates::tests::sandbox_hosts_are_saved_where_the_sandbox_reads_them` 通过；合入 3ce3b29b、4dd9999a。
- R3 已实现并验证：`mode_comes_from_launch_then_mode_then_the_legacy_switch`、`read_only_policy_writes_only_temp_and_keeps_network_off_by_default`、bwrap 下 `read_only_commands_cannot_write_the_workspace_but_use_temp`、`sandbox_mode_tests::read_only_sandbox_refuses_file_tools_and_reads_on`、CLI `status_shows_the_sandbox_mode_and_the_launch_override` 通过；合入 1ac377c4。默认开启时 PTY 不进沙箱的修复与 `model_pty_runs_unwrapped_under_the_default_sandbox`（修复前复现为 `/usr/bin/bwrap`）合入 abd014d8。
- R2 已实现并验证（Linux）：`protected_folders_stay_read_only_inside_the_workspace` 用真实 git 仓库验证写钩子、`git config`、经符号链接写钩子失败，`git commit`、切换分支成功，缺失 `.agents` 不能新建且不留占位，worktree 的 `.git` 文件与主仓库的钩子、配置只读；合入 5e1d3ac6。macOS 上此前整个测试模块只在 Linux 编译；2026-12-06 起在 macOS 编译，同一用例经 `sandbox-exec` 在 Mac 测试机上通过（临时把跳过改为失败，确认未跳过），macos-15 CI 通过。
- R4 已实现并验证（Linux x86_64）：`tools::sandbox_seccomp` 两个用例验证三种网络情况的套接字族与 `ptrace`/`io_uring`/`process_vm_readv`/`TIOCSTI`/`TIOCLINUX` 返回 `EPERM`；bwrap 下 `sandboxed_commands_get_seccomp_and_die_on_timeout` 验证沙箱内 `ptrace`、IP 套接字被拒，超时后子进程全部结束。无 user namespace 时的启动警告：在 Docker 默认 seccomp 配置的 Debian 12 容器（装有 bwrap，`bwrap --unshare-user` 报 No permissions to create new namespace）里经伪终端启动 dcl，横幅显示 “Sandbox not active: install bubblewrap (bwrap) and allow unprivileged user namespaces…”；放开 seccomp 与 AppArmor 的对照容器中没有这行。aarch64：在 GitHub `ubuntu-24.04-arm` 上（关闭 AppArmor 的 user namespace 限制）`tools::sandbox` 与 `tools::sandbox_seccomp` 16 个用例全部通过（运行 47739193753），该 workflow 是临时的，未合入。
- R5 已实现并验证：`sdk::app_server::app_server_read_only_sandbox_reaches_the_child_and_refuses_writes` 检查子进程 `/proc/<pid>/cmdline` 含 `--sandbox read-only` 且 `approval.txt` 未写入；`sandbox_policies_map_to_dcl_sandbox_modes` 覆盖映射。

## 待定（实现时按默认处理，无需再问）

- read-only 下临时目录是否可写：默认可写（Python 工具需要），文档写明。
- 是否内置 bwrap：默认不内置，缺失时提示安装。
- `.claude/settings*.json` 其他段落是否也迁到 `.agents/`：本期不做，另立任务。

## Windows：Codex 做了什么（调研结论，本期不实现）

Codex 的 Windows 沙箱在 `codex-rs/windows-sandbox-rs`、`windows-sandbox-service`、`mxc-sandbox`，配置项 `WindowsSandboxLevel` 有三个值：`disabled`、`restricted-token`、`elevated`。

- `restricted-token`（无需管理员）：用受限令牌（restricted token）启动子进程，去掉大部分权限组，再用文件 ACL 只给工作区等可写目录授予写权限（`acl.rs`、`workspace_acl.rs`），可选拒绝读取（`deny_read_acl.rs`）。限制比 elevated 弱，网络隔离有限。
- `elevated`（一次性管理员安装）：
  - 创建两个专用本地账户 `CodexSandboxOffline`、`CodexSandboxOnline`（`setup.rs`），密码用 DPAPI 加密保存（`dpapi.rs`），命令以这些低权限账户身份运行，并在独立桌面上运行（`desktop.rs`）。
  - 用 Windows Filtering Platform 安装持久的防火墙过滤器（`wfp.rs`），按账户阻断网络，Offline 账户完全断网。
  - 可写目录通过 ACL 授权给沙箱账户。
  - 安装通过 UAC 辅助程序或常驻的 `windows-sandbox-service` 服务完成。
- MXC（实验）：调用微软的 MXC `BaseContainerRunner` 容器运行时，需要系统支持 PSEC，不改 ACL、不建用户。
- 对 dcl 的意义：restricted-token 路线工作量最小、不需要安装，是将来做 Windows 沙箱的起点；elevated 路线需要账户管理、防火墙和服务，维护成本高。
