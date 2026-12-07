# Computer Use Confirmation Policy

Always distinguish between safe local inspection/drafting and actions with external or irreversible side effects.

## Safe to Execute Directly (Within User's Request)
- Running `cua.diagnostics()`, `cua.listApps()`, `cua.listWindows()`.
- Reading Accessibility trees (`getAXState`, `findElements`) and capturing screenshots (`getScreenshot`).
- Navigating, scrolling, switching tabs, or typing into local scratch/draft windows explicitly requested by the user (e.g. TextEdit/Notepad smoke tests).

## Ask User Confirmation Before Executing
Stop and ask the user for explicit confirmation before performing any GUI action that:
1. **Communicates externally**: sending emails, chat/IM messages (Lark, Slack, WeChat, Messages), posting comments, or publishing content.
2. **Involves money or account state**: purchasing, checking out, subscribing, changing billing plans, transferring funds, or modifying security/2FA settings.
3. **Destroys or overwrites important data**: deleting files/projects, emptying Trash/Recycle Bin, resetting app configurations, or overwriting non-trivial user documents.
4. **Submits credentials or sensitive forms**: entering passwords, API keys, payment cards, or authorizing OAuth/system privilege prompts.
5. **Changes OS security/privacy settings**: toggling macOS Privacy & Security switches or system-wide firewall/proxy rules on the user's behalf (guide the user to click `Allow` themselves via `dcl cua setup`).
