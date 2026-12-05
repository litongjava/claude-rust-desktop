---
name: Lark and Feishu Markdown final replies
description: Select a Markdown card for completed CLI model replies without changing the shared text path for commands or notifications.
---

## Symptom
The bot delivers the full answer, but the user sees literal Markdown punctuation instead of a formatted message.

## Cause
The non-streaming CLI sends the final answer as `msg_type: text`. The existing interactive-card path is selected by the presence of buttons; a model reply has none.

## Fix
Format completed model replies as schema 2.0 `interactive` cards with a `markdown` body element. Apply the size limit to each card and preserve code fences across chunks. Keep the standard text path for command results, errors and proactive notifications.

## Verification
The IM tests exercise the Hub against local Feishu and Lark endpoints, including text-only command/error replies and split Markdown. A production Lark send through the Rust formatter and channel returned a platform message ID. That receipt confirms API acceptance, not client rendering.

In a domestic Feishu private chat, a newly sent `/help` returned the plain-text command list. A separate model prompt produced one rendered Markdown card: a bold span, two list items, and a code block containing `print(42)`. The Feishu guide in the docs repository includes element screenshots of both replies (`cli/im-feishu.md`). This verifies the web client with a short reply, not mobile or multi-card rendering.
