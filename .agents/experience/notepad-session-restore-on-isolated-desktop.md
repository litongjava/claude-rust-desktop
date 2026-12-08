---
name: notepad-session-restore-on-isolated-desktop
description: A fresh isolated desktop launches Notepad with the user's previously restored tabs and text already present, so an empty-document assumption makes setValue verification meaningless.
metadata:
  type: project
---

## Symptom

After `cua.createDesktop()` plus `launchInDesktop('notepad.exe')`, before any write the window title is already `*<previous test text> - Notepad` and `getAXState` shows `document "Text editor" value="<previous test text>"`. On the first launch the window may also not be enumerable for a second, so `listWindows('notepad.exe')` can throw `target not found` even though the process started.

## Cause

Windows 11 Notepad persists open tabs and unsaved buffers in per-user app state, shared across desktops. The packaged app runs under a different pid than the one reported by `launchInDesktop` (the launcher), and it restores the last session when started on a new isolated desktop.

## Fix

Before writing, clear the document with `setValue(..., '')` and confirm the value attribute disappears, then write and read back. Treat the restored text as pre-existing state, not as proof of the current write; cite the read-back value plus the status-bar character count instead.

## Verification

Desktop `dcl-agent-26688-2` (launched notepad pid 13400, window owned by pid 8728): title already `*DeepSeek Code 独立后台桌面测试 12345 - Notepad` with tabs `stderr.log` and two text tabs. `setValue(2, '')` removed the document value; `setValue(2, 'DeepSeek Code 独立后台桌面测试 12345')` read back exactly that value, status bar showed `28 characters`, screenshot confirmed. After `closeDesktop({terminateProcesses:true})` (which again reported `terminated_pids: []`), `tasklist` showed no Notepad process.
