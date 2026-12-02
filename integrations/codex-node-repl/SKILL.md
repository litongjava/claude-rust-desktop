---
name: codex-node-repl
description: 使用已显式配置的 Codex node_repl MCP 运行有状态的 JavaScript、返回图片，或诊断 macOS、Windows 的 Sky 连接。Linux 仅在本机有完整运行时时用于 JS；不是浏览器工具。
---

直接调用 `mcp__node_repl__js`，参数是 `code` 和可选的 `title`、`timeout_ms`。如果工具在按需列表里，先 `ToolLoad`，等下一次模型请求再调用。如果未注册，不要用 Bash 或普通 Node 冒充 REPL。

- 用 `nodeRepl.write(String(6 * 7))` 检查 JS。变量在同一服务器的后续调用中保留；`mcp__node_repl__js_reset` 会丢失当前状态。不要调用宿主清理工具 `turn_ended`。不要自行增加模块搜索目录或信任目录。
- 长文档先保存在 REPL 变量里，按需要用 `nodeRepl.write(text.slice(start, end))` 分段读。返回图像用 `await nodeRepl.emitImage({bytes, mimeType: 'image/png'})`（MIME 要与实际编码一致），不要把 base64 打印成文本。仅当当前模型支持图像且真的看到了图像，才描述其内容。截图会作为模型输入，不要捕获无关窗口。
- 浏览器操作使用项目指定的浏览器工具。本集成不依赖 dsb，不提供 Chrome 或 Codex 的内嵌浏览器；没有可用的浏览器工具时，不改用 Sky 代替。

### 仅在用户明确要求验证 Sky 时

默认配置不挂载 Sky；Linux 预览版不提供 Computer Use。在 macOS 或 Windows 上已选择 `--with-sky` 时，用本机 Python 运行 `-I "<本技能目录>/launch.py" paths`。读取当前平台的 `sky_api` 和本机 computer-use 插件的指导、确认规则。没有适用于当前平台的说明或授权就停止。返回的 browser 路径只作安装诊断。

用 `var { sky } = await import('@oai/sky')` 导入。Windows 先用 `nodeRepl.write(String((await sky.list_windows()).length))`；macOS 用 `list_apps()` 检查应用，不套用 Windows 的窗口接口。能导入不代表能枚举。管道不可用、`spawn EPERM`、系统权限或应用授权被拒、用户中断时就停止；不要修改沙箱、管道身份或审批，也不要用其他工具的结果冒充 Sky 成功。

枚举成功后，仅对用户指定且唯一匹配的目标，按本机 API 读取 Windows 的 `get_window_state` 或 macOS 的 `get_app_state`。只在未自动附图时，通过 `nodeRepl.emitImage` 返回该目标的截图。使用最新观察；发布、删除、交易、传输敏感数据等操作前另行确认，JS 工具的调用许可不能代替操作许可。
