---
name: git-rebase-onto-skip-rebased-duplicates
description: Push a local branch whose commits were already rebased upstream by replaying only the local-only tail with git rebase --onto, instead of replaying duplicates.
---

# Symptom

Local `main` was 39 commits ahead of `github/main` while the remote was 49 ahead. `git rebase github/main` skipped 32 patch-equivalent commits, then replayed four commits that were already upstream in rebased form and conflicted in `customization.rs` and in the freshly extracted `crates/server` crate (`add/add`, `rename/rename`).

# Cause

The remote branch had been produced by rebasing the same local commits: same subjects, same file/diffstat counts, different hashes. Those four commits differed only in context because later remote commits had edited the same functions, so their patch IDs did not match and rebase treated them as new work that then collided with the code it had already introduced.

# Fix

Find the last local commit whose content is already upstream, then replay only the local-only tail:

```bash
git cherry github/main main          # '+' = not upstream by patch-id
git show --stat <local> <remote>     # compare counterpart diffstats
git rebase --onto github/main <last-shared-logical-commit> <branch>
```

In this repo `cf2a7830` (equivalent to remote `c3df6206`) was the last shared commit, so only the three brush commits were replayed, cleanly.

# Verification

`git diff --stat github/main <branch>` showed only the 8 brush files from the replayed commits, and `cargo check --locked -p deepseek-code-cli -p deepseek-code-server` exited 0. `crates/core` test targets `ocr_worker_pipeline` and `session_db` fail to compile identically on `github/main` before the rebase, so that failure is baseline and unrelated.
