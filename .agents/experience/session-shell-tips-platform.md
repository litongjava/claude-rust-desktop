---
name: Shell examples follow the session platform
description: Use when the dcl system prompt shows Windows install paths for brush on Linux or macOS.
---

## Symptom
On Linux, the shell tips suggested copying `app.exe` to `D:/bin/app.exe`.

## Cause
`SessionReminders::session_tips` selected a Windows example from the shell name alone. Brush also runs on non-Windows platforms.

## Fix
Read the platform from the session's environment block. Only on Windows does the shell determine whether the destination uses `D:/` or `/d/`. Keep the surrounding tips in one template.

## Verification
The core prompt test `standalone_sections_match_the_reported_platform_and_shell` passed with Windows/brush, Windows/bash, Linux/brush, and macOS/zsh environment fixtures. It checks the install paths, Windows drive-path hint, and standalone section headings without relying on the test host's OS.
