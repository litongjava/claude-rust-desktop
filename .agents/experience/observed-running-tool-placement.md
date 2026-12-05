---
name: observed-running-tool-placement
description: In a read-only terminal, pending tool headers belong to the transcript above the owner status, not under the navigation hint.
---

## Symptom

While observing another process, completed tools appeared in the transcript, but pending commands appeared below “Running in another process”. Switching from compact view back to native scrollback could also preserve a stale copy of the pending commands.

## Cause

The observer appended pending tool headers to the footer string. Separately, repainting the native viewport used a full-screen erase (ED 2); tmux could archive the old screen, including temporary rows, before it was repainted.

## Fix

Pass pending headers separately from the owner status. Show them at the end of the compact transcript or just above the native footer, without committing them to history. Redraw the native viewport row by row so a presentation change does not archive the old frame.

## Verification

A real two-process tmux fixture with two simulated tool calls checked that both pending headers appeared above the owner status in native and compact views. After switching back and completing both calls, tmux scrollback contained neither pending header and exactly one copy of each numbered result. The observer and repaint regression tests also passed.
