# Repository Guidelines

## Project Structure & Architecture

- `src/`: React/TypeScript UI, API adapters, hooks, stores, and colocated tests. Assets live in `src/assets/` and `public/`.
- `crates/core/`: shared Rust engine, persistence, permissions, and services. Keep business logic here, independent of Tauri.
- `crates/computer-use/`: cross-platform Accessibility-first Rust Computer Use engine (Windows/Linux/macOS) and stdio MCP server (`dcl cua mcp`).
- `crates/computer-control/`: legacy global-coordinate + full-screen screenshot desktop control crate (`computer_control` on-demand tool).
- `crates/design-converter/`: standalone embedded reference design-converter assets crate.
- `crates/toolscript/`: embedded QuickJS (`rquickjs`) bounded scripting and persistent REPL (`ReplSession`) engine.
- `crates/cli/`: standalone `dcl` executable; it must work without Desktop or the port 30085 Bridge.
- `src-tauri/`: Desktop adapters and Bridge routes.
- `scripts/`: build orchestration; `docs/`: architecture and migration references.

## 项目地图：按任务找入口

路径相对本仓库根目录 `deepseek-code/`。在这里运行 CodeGraph，而不是在包含多个仓库的上级目录。先从表中选一个符号：`codegraph node compose_customized` 看实现，`codegraph callers compose_customized` 找调用方，`codegraph impact cache_blocks` 查改动会影响谁。同名符号可用 `--file` 限定；遇到索引标注文件已变更，以工作区源码为准。

| 要改什么 | 从这里开始 | 接着看哪里 |
|---|---|---|
| CLI 启动、恢复、提交一轮 | [main.rs](crates/cli/src/main.rs) 按运行模式选择入口；[session.rs](crates/cli/src/session.rs) 的 `Session::open_interactive` 与 `Session::open` 区分交互与严格打开 | 从 `Session::turn` 查提交路径；使用 worker 的分支交给 [worker_frontend.rs](crates/cli/src/worker_frontend.rs) 的 `turn` |
| 配置命令与交互面板 | `dcl config` 在 [config.rs](crates/cli/src/config.rs) 的 `run`；`/config` 从 [interactive_config.rs](crates/cli/src/interactive_config.rs) 的 `handle` 进入，带参数走 `settings_menu`，终端面板走 [settings_dialog.rs](crates/cli/src/settings_dialog.rs) | 提供商等设置在 [config/mod.rs](crates/core/src/config/mod.rs) 的 `AppConfig`（`config/config.json`）；[assistant_name.rs](crates/core/src/config/assistant_name.rs) 读写 `config/settings.json` 中的助手名；提示词追加、替换和工具开关在 [customization.rs](crates/core/src/services/customization.rs) |
| 实际发给模型的系统提示词 | [engine_core.rs](crates/core/src/native_engine/engine_core.rs) 的 `QueryEngine::prepare_turn` 读取定制并调用 [prompt/mod.rs](crates/core/src/prompt/mod.rs) 的 `compose_customized` | `static_sections` 拼内置段，`cache_blocks` 识别缓存段；改段落边界时也查 [performance/mod.rs](crates/core/src/performance/mod.rs) 的 `apply_prompt_cache` |
| 工具调用与具体实现 | [tool_loop/](crates/core/src/native_engine/tool_loop/) 中 `openai.rs` 的 `continue_openai`、`anthropic.rs` 的 `continue_anthropic` 都会调用 `calls.rs` 的 `execute_tool_batch`；执行器的状态定义在 [tool_loop.rs](crates/core/src/native_engine/tool_loop.rs) | 按工具名查 `dispatch.rs` 的 `dispatch_tool_call` 和 `builtins.rs` 的 `execute_builtin_tool`，再看 [tools/](crates/core/src/tools/) 下的实现；工具是否发给模型另由 `Customization::loading` 决定 |
| Desktop 前端到 Rust Bridge | 例如提示词设置页的请求在 [customization.ts](src/api/customization.ts) 的 `customizationApi` | 按 HTTP 方法和路径对应到 [routes/customization.rs](src-tauri/src/bridge/routes/customization.rs) 的 `/api/customization`；保存提示词走共享 core 的 `save_prompt`，不是前端直接写文件 |
| 会话历史和消息存储 | [runtime.rs](crates/core/src/runtime.rs) 的 `RuntimePaths::open_stores` 打开数据目录的存储 | [session_store/history.rs](crates/core/src/db/session_store/history.rs) 的 `messages` 读取当前会话；行查询在 [message_repo.rs](crates/core/src/db/message_repo.rs) 的 `get_messages_by_conversation` |

选验证入口：终端和共享引擎查 [CLI 回归清单](docs/cli-regression-tests.md)；Desktop 界面与 Bridge 查 [Desktop 回归清单](docs/desktop-regression-tests.md)。

## Build, Test, and Development Commands

Use Node.js 22+, Rust, and the platform's Tauri prerequisites.

- `npm ci`: install locked frontend dependencies.
- `npm run tauri -- dev`: launch Desktop with the Vite development server.
- `npm run dev`: run the frontend development server alone (`TAURI_DEV_HOST` or `-- --host <ip>` to serve it beyond loopback).
- `npm run build:all`: build CLI, Desktop, and installers into `artifacts/`.
- `cargo build --locked -p deepseek-code-cli`: build only the standalone CLI.
- `npx tsc --noEmit`: check TypeScript types.
- `npm run test:run`: execute frontend tests once.
- `cargo test --locked -p deepseek-code-core --lib --tests`: run core tests; use `-p deepseek-code-cli` or `-p deepseek-code-desktop` for those packages.
- `cargo check --locked -p deepseek-code-desktop --all-targets`: check Desktop targets.

Cargo output is configured under the workspace root `target/`.

## Coding Style & Naming

Match surrounding code: TypeScript uses two-space indentation, PascalCase components, and camelCase functions/hooks. Rust uses four-space indentation, snake_case modules/functions, and PascalCase types. Format changed Rust code with `rustfmt`; avoid unrelated formatting churn. No ESLint or Prettier configuration is currently provided. Run `git diff --check` before committing.

## Testing Guidelines

Frontend tests use Vitest, jsdom, and React Testing Library; name files `*.test.ts(x)` or `*.spec.ts(x)`. Rust integration tests live in each crate's `tests/` directory. No numeric coverage threshold is configured. After changing `crates/cli` or `crates/core`, read `docs/cli-regression-tests.md` and run the checks it selects for the changed files, so other features are confirmed unaffected. After changing `src/` or `src-tauri/`, do the same with `docs/desktop-regression-tests.md`. New features need unit tests; what code cannot test goes into those documents as test instructions. Test changed behavior, failures, cancellation, and persistence where applicable; use temporary directories and local mock endpoints instead of real credentials.

When a task carries an explicit plan or requirements, keep a lightweight requirement-to-evidence list in the task's own record instead of a new workflow. Before implementing, name each requirement and how it will be verified. Before reporting, bind each one to the exact command or scenario, its result, and the evidence path. Report implemented, verified, and unverified separately, and leave unrun items unverified rather than inferring them from related tests. Check the test names and counts actually produced: a filter can match another module, and a suite may be ignored or cover only one protocol. Do not move a scale or a result from one evidence layer (unit, integration, ConPTY, Desktop) to another. A completed run status means the process ended normally, not that every requirement passed.

## Commits & Pull Requests

Use English imperative messages with existing prefixes such as `feat:` and `fix:`. Describe the problem, resulting behavior, and validation in PRs; link relevant issues and include screenshots for UI changes. Identify unverified platforms or external integrations explicitly.

## Agent & Documentation Instructions

Read PowerShell text explicitly as UTF-8; avoid console tables. The sibling `deepseek-code-docs` repository holds user documentation. Keep reusable development records, acceptance evidence and test scripts in the sibling `dev-support/deepseek-code` directory, screenshots in its `assets/` folder, and reusable test environments in `D:\wsl`. Use `temp` only for disposable work. For browser testing, use `D:/code/project/project-browser-use/deepseek-browser-use`, read its skills, and show the test process. Continue CLI work from `docs/cli-remaining-work.md`. Never commit credentials or modify the original CLI repository.

<!-- aoci:begin -->
