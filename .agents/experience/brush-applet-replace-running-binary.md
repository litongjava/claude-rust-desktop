---
name: brush-applet-replace-running-binary
description: Replacing the dcl executable that hosts the brush shell breaks every bundled coreutil until the path exists again.
metadata:
  type: project
---

## Symptom

While installing a new build over `D:\bin\dcl.exe`, `mv` moved the running executable away and the following `cp` failed with
`cp: i/o error: The system cannot find the file specified. (os error 2)`. After that, `head`/`tail`/`ls` in the same shell
failed the same way, so output pipes returned nothing.

## Cause

The brush shell runs inside `dcl`, and bundled coreutils (`cp`, `head`, `tail`, ...) are brush builtins that re-execute
`std::env::current_exe()` as `dcl applet <utility>`. Moving the host executable left `current_exe()` pointing at a path that no
longer existed, so every applet spawn failed before the utility ran; the failing command was the applet's parent, not the
utility's own error.

## Fix

Restoring the binary at the original path makes applets resolvable again. For the install itself, do the rename and the copy in
one non-brush step (PowerShell `Move-Item` + `Copy-Item`), or copy first and rename second, so `current_exe()` always resolves:

```powershell
Move-Item D:\bin\dcl.exe D:\bin\.dcl-previous-<ts>\dcl.exe
Copy-Item target\release\dcl.exe D:\bin\dcl.exe
```

## Verification

After restoring `D:\bin\dcl.exe`, `dcl applet head -n 1 <file>` exited 0, a brush pipeline (`dcl brush -c 'echo "a b" | tr " " X'`)
printed `aXb`, and the installed binary's SHA-256 matched `target/release/dcl.exe`.
