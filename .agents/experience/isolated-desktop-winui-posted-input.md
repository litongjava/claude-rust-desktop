---
name: isolated-desktop-winui-posted-input
description: drag/click/type_text on the isolated Windows desktop cannot ink WinUI 3 apps such as Paint or Notepad; only UIA patterns change their content.
metadata:
  type: project
---

## Symptom

On an isolated `dcl-agent-*` desktop, `mspaint.drag(...)` against the canvas reports `delivered: true` ("Drag delivered via non-preemptive window messages"), but the following `getScreenshot()` shows a blank canvas. `click(element_index)` on the canvas and `typeText()` into Notepad's document element are silently lost as well; the Notepad AX value stays empty.

## Cause

The Windows backend injects input with `PostMessageW`: `drag` posts `WM_LBUTTONDOWN`/`WM_MOUSEMOVE`/`WM_LBUTTONUP` to the top-level window, `type_text` posts `WM_CHAR`. WinUI 3 apps (paint, Notepad 11, the Calculator shell) dispatch pointer and keyboard input through their XAML input site and ignore synthetic posted messages. Classic Win32 controls still act on them, which is why the documented Paint example worked on older builds.

## Fix

Do not diagnose this as a coordinate or desktop-isolation bug: verify with a WinUI app that `getAXState` shows the window and `setValue`/UIA `Invoke` still work, then treat pointer/typing injection as unsupported for that app. Content changes for WinUI apps go through UIA patterns (`Invoke`, `Toggle`, `ValuePattern`) — this is how the Calculator keys and the Notepad write were driven.

## Verification

Isolated desktop `dcl-agent-26688-1` (mspaint pid 12940, window 1536x864): `drag(400,420 → 900,650)` then `drag(450,450 → 950,700)` after UIA-toggling the Pencil button both returned `delivered: true` ("posted drag ..."), and both `getScreenshot()` calls showed a blank canvas with Pencil visibly selected.

Isolated desktop `dcl-agent-23568-1`: four `drag` calls over canvas coordinates (350,420)-(850,640) returned `delivered: true`, and the subsequent `getScreenshot()` plus a canvas `click` left the canvas blank. On the same desktop Notepad `typeText('KEYTEST')` left the document value empty, while `setValue(2, 'DeepSeek Code 独立后台桌面测试 12345')` returned `set value ... via UIA ValuePattern` and read back `value="DeepSeek Code 独立后台桌面测试 12345"` (28 characters).
