---
name: agent-center-resume
description: The agent picker must hand the selected session to resume; rendering its transcript does not change where the next prompt goes.
---

## Symptom

Enter on an agent showed its messages, but did not give the user an input bound to that agent.

## Cause

The center handled Enter by toggling its transcript view. Neither the REPL nor the standalone command received a selection, and the live worker frontend had no action to switch sessions.

## Fix

Keep Space as a non-mutating preview. Return the selected session ID on Enter and use the existing resume path. When a foreground worker is attached, detach its display without cancelling the job and process the resume command in the local REPL, not as input to the worker.

## Verification

In macOS tmux, select a real completed child from another project and send a unique follow-up. Check that the model request includes the child's earlier answer and that only the child's message table contains the follow-up. Repeat through the standalone center and during an attached turn. In a second terminal, enter an occupied child, try sending a message, then exit: the message must not reach the model and the original worker must still finish.
