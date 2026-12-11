---
name: Isolate dsb health in SDK tool catalog tests
description: The default SDK tool list depends on whether the host's dsb service is reachable.
---

## Symptom
The default-core SDK test saw one extra tool, `Browser`, on a host running dsb.

## Cause
The CLI inherited the developer's endpoint. Its read-only health probe correctly made Browser resident, so the test did not exercise the intended offline case.

## Fix
Set an unreachable loopback `DSB_BASE_URL` and clear `DSB_TASK_ID` in the SDK client fixture. Pass a local HTTP mock explicitly in the resident case; do not stop a shared service to make a test deterministic.

## Verification
Both `sdk::sdk_cli_requests_default_core_tools_and_loads_an_on_demand_one` and `sdk::toolscript_approval::sdk_resident_browser_reaches_toolscript_worker` passed in the `sessions_misc` test binary with the host's real dsb service still running.
