---
name: Account-scoped Services paths
description: A Services scaffold preview accepted a parent outside the account workspace.
---

## Symptom
Project preview offered Create for an outside parent. Import preview rejected the same location.

## Cause
The generic account guard recognized `source` but not all local path fields of typed peripheral requests. The service also resolved relative inputs against the server process, not the account workspace.

## Fix
Resolve local paths on the deserialized peripheral request before dispatching it. Distinguish local catalog and SSH files from HTTP URLs, remote paths and project-relative Magic Docs checks.

## Verification
`cargo test --locked -p deepseek-code-server --test accounts peripheral::` exercises denied and allowed scaffold requests and checks that local catalog and SSH files are refused before dispatch.
