# 原生 Rust Computer Use 与按需 JS REPL 架构

DeepSeek Code 内置两套职责分明的桌面自动化 crate，均默认作为**按需加载（`on-demand`）**工具，避免在普通编码会话中占用模型工具上下文：

| 组件 | Crate | 模型可见工具 | 定位与特点 |
| --- | --- | --- | --- |
| **Computer Use（推荐）** | `crates/computer-use` + `crates/toolscript` | `cua_js`、`cua_js_reset` | 纯 Rust 跨平台 **Accessibility 优先、非抢占式** 桌面自动化，内嵌 QuickJS 持久 REPL 编排多步操作，零 Node.js 依赖、天然沙箱。 |
| **Computer Control（旧版保留）** | `crates/computer-control` | `computer_control` | 基于全局坐标 `enigo` 键鼠输入与全屏截图的传统桌面控制，供明确需要全局屏幕级输入时使用。 |

---

## 1. 跨平台后端能力矩阵（`crates/computer-use`）

| 平台 | 实现技术 | 核心能力 | 当前验证状态 |
| --- | --- | --- | --- |
| **Windows** | Win32 + COM `IUIAutomation` + `PrintWindow(PW_RENDERFULLCONTENT)` + UIPI 完整性检查 + `CreateDesktopW` 独立后台桌面 | `list_apps`、`list_windows`、`get_app_state`（含 `include_ax` / `include_screenshot`）、`click`、`perform_secondary_action`、`scroll`、`drag`、`type_text`、`press_key`（支持单键与 `Ctrl+S`/`Ctrl+Shift+Z`/`Alt+F4`/`Win+R` 等组合键）、`set_value`（写后 600ms 校验）、`create_desktop`/`launch_in_desktop`/`close_desktop` | 已在本机 Windows 编译并通过跨平台契约单测 + 独立后台桌面真机实测。 |
| **Linux** | `zbus`（AT-SPI2 D-Bus）+ `x11rb`（X11 窗口几何、`GetImage` 截图、XTEST 输入） | 核心 9 工具（`list_windows` / `window_id` 明确返回 `Unsupported`） | 跨平台契约与会话逻辑已验证；**未在原生 Linux X11/AT-SPI2 桌面真机实测**。 |
| **macOS** | `ApplicationServices`（`AXUIElement` FFI）+ `CoreGraphics`（`CGWindowListCopyWindowInfo`、`CGWindowListCreateImage`、`CGEvent::post_to_pid`）+ `CGVirtualDisplay` Objective-C shim | 核心 10 工具（`press_key` 支持 `Cmd+C`/`Ctrl+Shift+Z` 等组合键）+ 虚拟显示器独立后台桌面 | 跨平台契约与会话逻辑已验证；**未在 macOS 14+ 真机实测**。 |

---

## 2. 在 `dcl` 中通过按需内部工具使用（`cua_js` / `cua_js_reset`）

`cua_js` 与 `cua_js_reset` 默认配置为 `ToolLoading { enabled: false, on_demand: true }`，且列在 `DANGEROUS_TOOLS` 中，遵循统一权限审批（不授予 Plan/Auto 只读免批）。

模型通过 `ToolLoad({"names": ["cua_js", "cua_js_reset"]})` 加载后，可在持久 QuickJS 会话中编写异步 JS：

```js
// 第一轮：列出应用、绑定目标窗口、仅读取 Accessibility 树（不截屏，低延迟）
var apps = await cua.listApps();
var app = await cua.getApp('Notepad');
var state = await app.getAXState();
nodeRepl.write(state.rendered_tree);
```

```js
// 第二轮：直接复用上一轮的 `app` 变量与缓存的 element_index
await app.setValue(0, 'Hello from DeepSeek Code');
// 支持单键与组合键（如 Enter、Ctrl+S、Ctrl+Shift+Z、Alt+F4、Win+R、Cmd+C）
await app.pressKey('Ctrl+S');
await app.waitForSettledState({ settleMs: 150 });
// 仅在需要视觉确认时抓取窗口截图（自动作为图像块附给模型）
await app.getScreenshot();
```

如需清空 JS 变量和已缓存的 `element_index` 快照，调用 `cua_js_reset` 即可。

> **TUI 与模型输出格式**：`dcl` 终端中 `cua_js` 折叠标题会预览执行代码（`● #N cua_js(code…) (click to expand)`），点击展开后完整显示多行代码与格式化后的纯文本输出；发送给大模型的 `function_call_output` 也自动转换为干净纯文本（去除 `fresh_vm`、`mime_type: null`、`screenshot_path: null`、`tool_calls` 等冗余元数据字段）。

### 独立后台桌面（不打扰主桌面：Windows & macOS）

- **Windows**：通过 Win32 `CreateDesktopW` + `SetThreadDesktop` + `CreateProcessW(lpDesktop)` 创建完全隔离的后台桌面，所有 Win32 / Electron / Chromium 应用都在该后台桌面运行、读写 UIA 树与 `PrintWindow` 截图，**不抢占主桌面（`Desktop 1`）焦点或鼠标**。
- **macOS**：通过内置 Objective-C shim（`crates/computer-use/src/platform/macos_virtual_display.m`）创建 `CGVirtualDisplay` 独立虚拟显示器，并通过 `open -g -a` 后台拉起目标应用（不抢前台），关闭时自动销毁虚拟显示器（*注：macOS 需在 macOS 14+ 真机环境实测*）。

```js
// 1. 创建并切换到独立后台桌面
await cua.createDesktop();
// 2. 在独立后台桌面启动应用（如画图、记事本或浏览器）
await cua.launchInDesktop('mspaint.exe');
// 3. 正常枚举、操作与截图（全部在后台桌面执行）
var apps = await cua.listApps();
var paint = await cua.getApp('mspaint');
await paint.getAXState();
await paint.drag(300, 300, 600, 300);
await paint.getScreenshot();
// 4. 关闭独立后台桌面并清理其内启动的进程（返回主桌面）
await cua.closeDesktop({ terminateProcesses: true });
```

> 边界提示：UWP / Store 应用（如新版 Windows 11 计算器）依赖主桌面的 `ApplicationFrameHost` 壳层，需在主桌面会话中操作，不适合在独立 Win32 桌面上启动。

---

## 3. 对外接口：供 Codex `node_repl` 或其他 MCP 客户端调用

`dcl` 提供了两个零配置子命令，直接暴露 `crates/computer-use` 的原生能力：

```powershell
# 1. 启动标准 stdio MCP 服务（暴露 10 个核心工具，支持 MCP text + image 块）
dcl cua mcp

# 2. 单次 CLI 调用（输出 JSON）
dcl cua call list_apps
dcl cua call get_app_state --args '{"app":"Notepad","include_screenshot":false}'
```

### 在 Codex `node_repl` 中调用 DeepSeek Code 的 Computer Use

仓库内置零依赖 ESM 客户端 [integrations/codex-node-repl/cua_client.mjs](../integrations/codex-node-repl/cua_client.mjs)，可在 Codex 的 `node_repl` 中直接拉起 `dcl cua mcp` 并将返回的 PNG 字节送入 `nodeRepl.emitImage`：

```js
var { createDclCua } = await import('file:///D:/code/project/project-harven/deepseek-code/integrations/codex-node-repl/cua_client.mjs');
var cua = await createDclCua({ dclPath: 'dcl' });

var apps = await cua.listApps();
nodeRepl.write(JSON.stringify(apps.data));

var state = await cua.getAppState({ app: 'Notepad', include_ax: true, include_screenshot: true });
nodeRepl.write(state.data.rendered_tree);
if (state.imageBytes) {
  await nodeRepl.emitImage({ bytes: state.imageBytes, mimeType: state.mimeType });
}

await cua.close();
```

---

## 4. 安全与校验约定

- **密码管理器拒绝列表**：内置屏蔽 1Password、Bitwarden、KeePass/KeePassXC、LastPass、Dashlane、Enpass、Keychain Access 等，既不出现在 `list_apps` 中，也拒绝观测与操作。
- **选择性观测与索引作废**：`get_app_state` 要求 `include_ax` 与 `include_screenshot` 至少一项为 `true`；仅截屏（`include_ax: false`）会主动使该应用之前的 `element_index` 失效，避免误点。
- **元素身份校验**：Windows 元素动作前核对 RuntimeId、角色、AutomationId 与完整名称 SHA-256 摘要，变化即报 `StaleElement`。
- **UIPI 权限边界（Windows）**：目标窗口进程完整性级别高于当前进程时拒绝投递输入。
- **超时与死循环恢复**：QuickJS 持久 REPL 通过中断钩子捕获同步死循环；超时或取消后自动销毁并重建干净 VM。
