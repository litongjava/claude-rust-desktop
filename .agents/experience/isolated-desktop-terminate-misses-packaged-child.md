---
name: isolated-desktop-terminate-misses-packaged-child
description: close_desktop(terminateProcesses) only kills the launched launcher pid, so packaged apps such as Notepad survive as windowless orphans.
metadata:
  type: project
---

## Symptom

After `cua.closeDesktop({ terminateProcesses: true })` the call reports `closed: true` but with `terminated_pids: []`, or with only the short-lived launcher, and `Get-Process Notepad` still shows a process whose `MainWindowTitle` is empty because its window died with the desktop.

## Cause

`IsolatedDesktop::launch_process` records the pid of the process it created with `CreateProcessW`. For packaged apps (`notepad.exe`, Store Paint) that process is an app-exec launcher; the app itself runs under a different `Notepad.exe` / `mspaint.exe` pid (`Notepad.exe /SESSION:...`). `terminate_launched` therefore has nothing to kill, and the real app keeps running without a window.

## Fix

After closing an isolated desktop, list the app processes you launched and stop the survivors explicitly. Do not reason from `terminated_pids` alone.

## Verification

Desktop `dcl-agent-23568-1` (launched mspaint pid 8652, Notepad pid 13812) closed with `terminateProcesses: true`: mspaint was gone, Notepad 13812 was still running with no window and had to be stopped. Desktop `dcl-task2` reported `terminated_pids: []` and left `Notepad` pid 8112 windowless until `Stop-Process` cleaned it up; afterwards `Get-Process Notepad` counted 0.
