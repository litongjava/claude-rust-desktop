# 可选：在 dcl 中使用本机 Codex Node REPL

dcl 可以把已安装的 Codex（新版名为 ChatGPT）桌面发行包里的 `node_repl` 当作普通 stdio MCP 服务。用途是有状态的 JavaScript 和向模型返回图片。**默认不安装、不注册、不探测**；不使用此功能的机器不需要 Codex 或 Python。此预设只含[本项目的启动器和 Skill](../integrations/codex-node-repl)，不附带 OpenAI 的程序、JS、文档、账号或权限配置，也不需要运行 DeepSeek Code Desktop。

## 先看平台和能力

| 平台 | 运行时从哪里找 | 已知边界 |
| --- | --- | --- |
| Windows | 按当前用户的 Store 包注册信息查安装目录，不遍历 `WindowsApps`，也不信任 `config.toml` 中可能过期的版本路径。 | 无 Codex 桌面进程时，用实际 dcl 验证了 JS 和合成 PNG。Sky 可导入，但本机未能枚举窗口，故没有 Windows 截图或遮挡验证。 |
| macOS | 检查 `/Applications` 和 `~/Applications` 中的 `ChatGPT.app`、`Codex.app`，使用包内 `cua_node/bin`、`cua_node/lib/node_modules` 和同包 Codex CLI。 | 官方桌面应用支持 Computer Use；本预设实现了 macOS 发现和启动，目录用夹具验证，未在 Mac 上运行。独立 MCP 是否能用已授权的 Sky helper 需要另测，不能假定桌面应用的授权也对 dcl 生效。 |
| Linux | 对系统已安装的桌面包查询文件清单：Debian/Ubuntu、Fedora 为 `chatgpt`，Arch 为 `chatgpt-bin`。只有找到可执行的 `node_repl`、配套 Node、模块目录和同包 CLI 才开放 JS。 | **桌面预览版可安装，Computer Use 明确不受支持**，启动器拒绝 `--with-sky`。查到 Linux 代码分支或安装了 npm Codex CLI 都不是独立 REPL 能运行的证据。本次 WSL 没装桌面包，仅验证了缺失时的行为和目录夹具，未实测原生 Linux REPL。 |

依据：[官方桌面应用](https://learn.chatgpt.com/docs/app)、[Linux 预览版安装与限制](https://learn.chatgpt.com/docs/linux/linux-app)、[Computer Use 平台与权限](https://learn.chatgpt.com/docs/computer-use)。Linux 预览文档列出 Ubuntu 24.04/26.04、Debian 13、Fedora 43/44 和 Arch 桌面，x64 和 ARM64；不是对每个发行包内独立 MCP 的承诺。本预设不依赖 dsb，也不挂载 Chrome 服务或 iab。浏览器操作使用项目指定的浏览器工具；移除 dsb 不影响 REPL。

## 显式安装

在可信的本项目源码根目录运行。需要 Python 3（仅标准库）和已安装的官方桌面包。`paths` 只读，找不到运行时就报错退出，不下载安装任何东西。已有同名技能或服务时先检查，别覆盖。若 dcl 是用 `--data-dir` 指定目录启动的，下面的 `data` 应改为同一目录。

**Windows（PowerShell）：**

```powershell
$src = Join-Path $PWD 'integrations/codex-node-repl'
python -I "$src/launch.py" paths
if ($LASTEXITCODE -ne 0) { throw '本机未找到完整的 Codex 运行时，未注册' }
$data = if ($env:DEEPSEEK_CODE_DATA_DIR) { $env:DEEPSEEK_CODE_DATA_DIR } else { "$HOME/.deepseek-code" }
$skill = Join-Path $data 'skills/codex-node-repl'
if (Test-Path $skill) { throw "请先检查已有目录：$skill" }
New-Item -ItemType Directory -Path $skill -ErrorAction Stop | Out-Null
Copy-Item "$src/SKILL.md", "$src/launch.py" -Destination $skill -ErrorAction Stop
$json = python -I "$skill/launch.py" config
if ($LASTEXITCODE -ne 0) { throw '配置检查失败，未注册' }
$entry = ($json -join "`n" | ConvertFrom-Json).mcpServers.node_repl
$serverArgs = @($entry.args)
dcl --data-dir $data mcp add node_repl $entry.command @serverArgs
if ($LASTEXITCODE -ne 0) { throw '注册失败，未更改已有服务状态' }
dcl --data-dir $data mcp state node_repl on-demand
```

**macOS / Linux（sh）：**

```sh
(
  set -eu
  data=${DEEPSEEK_CODE_DATA_DIR:-"$HOME/.deepseek-code"}
  skill="$data/skills/codex-node-repl"
  src=integrations/codex-node-repl
  py=$(python3 -I -c 'import sys; print(sys.executable)')
  "$py" -I "$src/launch.py" paths
  mkdir -p "$data/skills"
  mkdir "$skill"  # 目录已存在则停止，不覆盖
  cp "$src/SKILL.md" "$src/launch.py" "$skill/"
  "$py" -I "$skill/launch.py" config
  dcl --data-dir "$data" mcp add node_repl "$py" -I "$skill/launch.py" serve
  dcl --data-dir "$data" mcp state node_repl on-demand
)
```

`config` 只输出 JSON 片段，不要把它重定向覆盖现有 `mcp-servers.json`。注册使用固定名称 `node_repl` 和个人技能目录中的启动器；不注册临时工作树的程序。之后每次启动该服务都会重新定位当前发行包，不把版本路径写死。`on-demand` 控制**工具定义**何时发给模型；注册并启用后，dcl 仍可在发现工具时启动服务。完全不启动它请用 `dcl mcp disable node_repl`。彻底撤销可用 `dcl mcp remove node_repl`，另用 `dcl skills state codex-node-repl off` 隐藏技能（均使用同一数据目录）。

## 验收与排错

1. **普通启动**：用另一个空 `--data-dir` 启动一轮，不应出现 `node_repl`。安装技能本身不会注册服务。
2. **JS 和长结果**：在已选择按需加载的会话中调用 `ToolLoad({"names":["mcp__node_repl__js"]})`，下一次模型请求才调用 JS。先执行 `var answer = 6 * 7; nodeRepl.write(String(answer))`，应收到 `42`。长结果放进同一个 REPL 变量，再按需要 `nodeRepl.write(text.slice(start, end))`；重置或重启会失去变量。除了 `js`，实测服务器还列出 `js_add_node_module_dir`、`js_reset` 和宿主清理用 `turn_ended`；不要调用后者，也不要把 JS 的 `readOnlyHint` 当成 Plan 执行许可。
3. **图片**：对已知 PNG 字节执行 `await nodeRepl.emitImage({bytes, mimeType:'image/png'})`。在支持视觉的测试模型请求中检查实际图像块；OpenAI Chat 为工具结果后的 `user` → `image_url`。文本里的 base64 或“已截图”不能算成功。合成 PNG 仅验证传输，不能证明语义识别或窗口截图。
4. **Sky（仅显式测试）**：PowerShell 安装示例只需给 `config` 加 `--with-sky`，它生成的参数已含该选项。macOS 的 sh 示例须同时给 `config` 和实际注册的 `serve` 加上该选项。Linux 不接受此选项。先查看 `paths` 返回的当前平台 `sky_api` 和本机插件说明。Windows 从 `list_windows()` 开始；macOS 从 `list_apps()` 开始，屏幕录制、辅助功能和目标应用同意均由用户决定。仅获授权且能枚举时，才对一个指定测试窗口获取状态、回传截图；要验视觉，可在无敏感内容的窗口显示一个模型事先不知道的标记，再让它读出。拒绝、管道缺失或 `spawn EPERM` 时停止，不移除 `CODEX_CLI_PATH`、不关闭沙箱，不以其他工具替代证据。

**Sky 是否必须经过 Codex？** 不需要调用 Codex 模型。当前 dcl 集成复用本机 Codex 发行包中的 `node_repl` 和 Sky。本机 `@oai/sky` 0.7.26 的实现也有不经过 `nodeRepl` 的本地客户端分支，但 Windows 客户端仍需要可用的原生服务；存在该分支不代表普通 Node 就能独立控制桌面。

本次 Windows 测试未运行 Codex 桌面应用。指定管道时，`list_windows()` 找不到管道（系统错误 2）；不指定管道时，启动原生辅助进程被拒绝（`spawn EPERM`），没有定位到具体拒绝规则。两次都没有取得窗口列表，不是列表为空。

若工具已列出但首个 JS 请求提示 kernel reset，检查是否改写了 Windows 用户配置或系统的 `TEMP`/`TMP`；只隔离 dcl 数据目录和测试工作区。不要照搬 Codex 的 `startup_timeout_sec`：当前 dcl stdio 配置无此字段。`paths` 也会按数字版本选择最新完整的本机插件文档/脚本；`null` 表示该参考项不存在或无法访问，不影响纯 JS；不必为此更改插件目录的权限。

## 在 Codex `node_repl` 中调用 DeepSeek Code 原生 Computer Use

若要在 Codex 的 `node_repl` 中直接调用 DeepSeek Code 的跨平台 Rust Computer Use（替代闭源 Sky），可使用仓库自带的 [cua_client.mjs](../integrations/codex-node-repl/cua_client.mjs) 通过 `dcl cua mcp`（stdio JSON-RPC）通信，详见 [docs/computer-use.md](computer-use.md)。
