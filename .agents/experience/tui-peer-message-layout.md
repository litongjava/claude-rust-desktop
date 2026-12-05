---
name: tui-peer-message-layout
description: Show the sender or recipient and full peer message in the default terminal layout, including on resume, without changing other tools or the native receipt.
---

## Symptom

In the default TUI, a successful send showed `SendMessage(send)`, then `To`, `Delivery` and a shortened message. An incoming message could show only a generic `Agent` label. Switching to compact tool display changed what the user could read.

## Cause

The compact renderer alone used the structured receipt and resolved recipient label. Default history replay also treated committed peer envelopes as ordinary user input instead of matching them with stored peer notices.

## Fix

Share the successful-send and incoming-message rendering across terminal layouts. On replay, match notices by message ID, resolve stored peer names, and distinguish host-recorded peer input from text merely quoting an envelope. Wrap the full body at the viewport width instead of passing it through the ordinary tool preview. Keep the native receipt and ordinary tool layouts unchanged.

## Verification

The four-view transcript fixture covers live display, active and idle Ctrl+O, and resume. The scrollback tests cover narrow columns and the final line of a multiline body. The saved-send and child-panel tests cover both tool layouts, renamed recipients, forks and typed lookalikes. A real tmux resume showed the named sender and recipient, each followed by the expected message body.
