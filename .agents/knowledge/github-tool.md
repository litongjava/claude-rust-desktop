---
name: github-tool
description: 增删 GitHub 操作、调整 gh 参数、审批或写入结果时读。
paths: crates/core/src/tools/github.rs, crates/core/src/tools/github/**, crates/core/src/permissions/manager.rs
symbols: execute_with, is_read_operation, run_gh, write_arguments, unknown_outcome, covered_gh_write
verified_at: fbb0109d679c287416f467138640f9bd9016f99a
---
## Responsibility

`crates/core/src/tools/github.rs` 把一组固定操作转换成本机已登录的 `gh` 命令，返回结构化结果；它不是任意运行 shell 或调用任意 GitHub API 的入口。

## Entry points and flow

- `definition` 给出 schema；`execute` 从 PATH 找到 `gh`，`execute_with` 校验操作、仓库和超时。只读操作是 `repo_view`、`issue_list`、`issue_view`、`pr_list`、`pr_view`。列表按 `page`、`per_page` 分页；有下一页时返回 `next_page`。
- 写操作是 `issue_create`、`issue_comment`、`pr_create`、`pr_comment`、`pr_merge`。`write_arguments` 生成参数；正文写进临时文件，回卷后经 stdin 交给 `gh`，不拼成 shell 命令。
- `run_gh` 在工作区目录直接启动进程，设置 `GH_PROMPT_DISABLED=1`、`GH_NO_UPDATE_NOTIFIER=1`、`GH_PAGER=cat`、`PAGER=cat`、`GIT_TERMINAL_PROMPT=0`，经 `bash_process::run_raw` 限制时间与捕获大小。

## Invariants and pitfalls

写入超时或疑似传输故障不代表服务器没收到请求：结果为 `outcome: unknown`，不自动重试，先读回状态。创建成功后的详情查询失败不撤销创建。`gh pr merge` 返回零也可能只是排队：只有后续 `pr_view` 证实合并才报告 `merged`，否则保留 `accepted`。

## Change together

操作名同时出现在 schema、读写分派和权限代码里。`permissions/manager.rs` 用 `is_read_operation` 区分阅读与变更；`COVERED_GH_WRITES` 连接 shell 写命令、类型化操作及拒绝提示。新增操作时也检查只读清单、参数校验和响应字段，不要把新的写操作误归到读路径。

## Tests

core 库过滤器 `tools::github::` 运行 `github/tests.rs` 的假 `gh` 用例及命令识别测试；不需要在线仓库。权限侧用 `github_shell_` 与 `github_reads_are_read_only_and_writes_need_approval` 检查 shell 与类型化工具的差别。
