---
name: ios-agent-ready-timeout-after-reconnect
description: An installed DeviceKit runner can still time out after moving a paired iPhone from network to USB.
---

## Symptom

Device discovery and `devicectl device process launch` worked, but `mobilecli apps foreground` and accessibility snapshots timed out waiting for the agent to be ready.

## Cause

App launch and UI inspection use different connections. CoreDevice initially reported `localNetwork`; after reconnecting it reported `wired`, but the existing automation session still timed out. The observation does not isolate the daemon from the on-device runner as the source of the stale session.

## Fix

Confirm `result.connectionProperties.transportType` is `wired` in `devicectl device info details --json-output -`. Stop the local mobilecli daemon when it is not serving other work. If the DeviceKit XCTest runner is still running on the target phone, identify its current PID with `devicectl device info processes` and terminate only that runner. Call `mobilecli apps foreground` to open a fresh session. No reinstall or phone reboot was needed.

## Verification

The first foreground query after USB reconnect still timed out. After refreshing the daemon and runner on the wired connection, the foreground query identified Messages and `mobilecli snapshot` returned accessibility controls in both Messages and Settings.
