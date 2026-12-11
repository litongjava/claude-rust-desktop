---
name: permission-decision
description: 修改工具审批顺序、权限模式或 shell 中的 GitHub 写操作判定时读。
paths: crates/core/src/permissions/**, crates/core/src/native_engine/tool_loop/permission_check.rs, crates/core/src/tools/github.rs
symbols: PermissionManager::evaluate_permission, evaluate_with_github, static_decision, covered_gh_write, covered_gh_write_powershell
verified_at: fbb0109d679c287416f467138640f9bd9016f99a
---
## Responsibility

`crates/core/src/permissions/manager.rs` 不只回答「能否运行」：`PermissionDecision` 还记录理由来源。显式要求人确认和默认询问虽然都显示审批框，但不能都交给自动分类器。

## Entry points and flow

1. `evaluate_permission` 进入 `evaluate_with_github`；宿主可传入查询当前 GitHub 工具可用性的回调。`evaluate_permission_inner` 先取模式和成员继承的策略，再用 `static_decision` 求本地决定，必要时与 Router 策略合并，最后记录审计事件。
2. `static_decision` 先处理完整访问的 bypass 快速路径。其余情况汇总运行时、会话、启动及全局显式规则；显式拒绝、工具禁用先于普通放行。HTTP 明文请求和 Browser 仍检查显式网络策略。非 bypass 的本地 WebFetch 有单独的确认边界。
3. 普通 bypass 在上述检查后返回；其余模式再区分只读、委派、shell。`tools/github.rs` 的 `covered_gh_write` 及 PowerShell 版本识别受支持的写命令：在 ask、accept-edits、dont-ask、plan 下，未命中显式允许且 GitHub 可用时，拒绝这次 shell 调用并指出对应的 GitHub 操作，不替用户执行。
4. plan 拒绝交互 PTY、危险 shell 和一般写操作；普通 shell 仍检查显式确认。计划文档、只读 MCP 等有各自分支。之后才处理普通显式确认、工具确认和经宿主验证的记忆文档。auto 不走 GitHub 重定向；先过滤过宽授权，危险 shell 需要人确认，其余按具体授权或 `auto_policy` 决定放行、确认或分类。
5. 默认路径还检查危险命令、已有审批、受保护的编辑目标和模式默认行为。ask/accept-edits 可直接放行工作区内识别为只读的 shell；没有匹配的放行条件才落到默认询问。

## Invariants and pitfalls

不要把 `GitHub` 工具整体标成只读，也不要把所有 `gh` 都当作写。守卫在 plan 的普通 shell 放行之前；auto 跳过守卫不等于无条件放行。区分完整访问的快速路径与带限制的 bypass，不能把一条「拒绝优先」规则套到所有模式。

## Change together

模式改动同时核对 `permissions/decision.rs` 的决定来源和 `native_engine/tool_loop/permission_check.rs` 的执行边界。新增 GitHub 写操作时同步 `tools/github.rs` 的命令映射及 Bash、PowerShell 两条路径。

## Tests

core 库测试过滤器 `github_shell_` 覆盖模式矩阵、命中规则及工具不可用；`github_reads_are_read_only_and_writes_need_approval` 检查操作分类，`github_write_permissions_follow_live_session_tool_switches` 检查实际目录开关。
