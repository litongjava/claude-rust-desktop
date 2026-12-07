# Computer Use Platform & Workflow Guidance

## Observation Efficiency
- **Prefer AX over screenshots**: `await app.getAXState()` is fast and token-light. Use `getScreenshot()` or `getAXStateAndScreenshot()` only when visual verification or pixel coordinates are needed.
- **Leverage AX tree diffing**: subsequent `getAXState()` calls on the same window return only added/removed lines (`+`/`-`) or `(no accessibility tree changes)`. Pass `{ disableDiffing: true }` only when you need a fresh full tree (e.g. after `getScreenshot()` invalidated cached indices).
- **Do not repeat identical no-op observations**: if `getAXState()` reports no changes, perform an action or switch to `getScreenshot()` rather than polling the same AX tree repeatedly.
- **Prefer element indices over pixel coordinates**: use `app.click(elementIndex)` and `app.setValue(elementIndex, text)` whenever the control appears in the AX tree. Only fall back to `[x, y]` coordinates when AX actions are unsupported.
- **Only invoke documented secondary actions**: `performSecondaryAction(idx, action)` must use an action name actually listed in `actions=[...]` for that element.

## macOS Specifics
- **Permissions**: both **Accessibility** and **Screen Recording** must be granted to the local host terminal/IDE or DeepSeek Code Desktop app.
  - If `cua.diagnostics()` shows `accessibility_trusted: false` or `screen_recording_granted: false`, instruct the user to run `dcl cua setup` in a local macOS terminal (or grant permissions in Desktop settings).
  - After enabling Screen Recording, the user must fully quit (`Cmd+Q`) and reopen the terminal app.
- **SSH sessions**: `sshd-session` cannot inherit desktop TCC permissions. GUI automation must run from a local macOS desktop terminal or Desktop app.
- **Locked screen / sleeping display**: when `screen_locked: true`, macOS hides non-active windows and renders black frames. Ask the user to unlock the desktop before retrying.
- **Background launch**: `cua.getApp("TextEdit")` or `cua.getApp("com.apple.TextEdit")` automatically launches the app in the background if no window is currently visible.

## Windows Specifics
- **Isolated background desktop**: use `await cua.createDesktop()` + `await cua.launchInDesktop('notepad.exe')` to automate classic Win32/WPF apps without disturbing the user's primary desktop, and always clean up with `await cua.closeDesktop({ terminateProcesses: true })`.
- **UWP / Store apps** (e.g. modern Calculator): run on the primary desktop (`ApplicationFrameHost`).

## Safety Built-ins
- Password managers (1Password, Bitwarden, KeePass/KeePassXC, LastPass, Dashlane, Enpass, Keychain Access, Passwords.app) are blocked at the engine level.
