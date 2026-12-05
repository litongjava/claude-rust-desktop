---
name: Lark connects but its published event list is empty
description: An active Lark socket and granted message permissions are not enough when the published app has no message event subscription.
---

## Symptom

The production bot connected, but sending it a message left no inbound record in the CLI. The event configuration page showed persistent connection mode and an empty **Events added** table.

## Cause

Tenant permissions allow the app to receive direct messages or mentions, but do not subscribe the app to the message event. The socket can connect without that subscription.

## Fix

Under **Events & Callbacks → Add Events**, choose **Message received** (`im.message.receive_v1`) under tenant token-based subscriptions. Save and release a version without changing the app's existing availability.

## Verification

The production console showed **Released** and **Approved**. Reopening event configuration showed the published banner and a **Tenant token** row for the exact event ID. This verifies configuration; only a new private message and its reply verify delivery.
