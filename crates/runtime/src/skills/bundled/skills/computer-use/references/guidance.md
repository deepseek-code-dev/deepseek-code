# Computer Use Platform & Workflow Guidance

## Observation Efficiency
- **Batch steps**: a call costs a model round trip of several seconds, a click well under one. When the layout is known, run the whole sequence in one call and look at the end:
  ```js
  await app.getScreenshot();
  var tap = async (...points) => { for (const p of points) await app.clickScreenshot(p); return await app.getScreenshot({ settle: true, keep: true }); };
  await tap([120, 40], [240, 40]); // two clicks, one look
  await tap([360, 40]);
  ```
  Stop batching when the next step depends on what appears, or before anything hard to undo.
- **Type and confirm in one go**:
  ```js
  await app.clickScreenshot([300, 650]); await app.typeText('make test\n'); await app.getScreenshot({ settle: true });
  ```
- **Terminal contents**: read text instead of a picture. If the terminal runs tmux, `tmux capture-pane -p -t <session>` in Bash returns it. Without tmux (it is not part of Windows and often not installed elsewhere; do not install it for this), try `getAXState({ textLimit: 'max' })`, then a screenshot.
- **Do not guess delays**: `getScreenshot({ settle: true })` returns as soon as the window has reacted and is still. `settled: false` means it was still changing at `timeoutMs`. For slow work such as a connection, raise `changeMs`.
- **Prefer AX over screenshots**: `await app.getAXState()` is fast and token-light. Use `getScreenshot()` or `getAXStateAndScreenshot()` only when visual verification or pixel coordinates are needed.
- **Leverage AX tree diffing**: subsequent `getAXState()` calls on the same window return only added/removed lines (`+`/`-`) or `(no accessibility tree changes)`. A screenshot of that same window preserves indices. On a window change or stale index, request `getAXState({ disableDiffing: true })` on the intended window.
- **Do not repeat identical no-op observations**: if `getAXState()` reports no changes, perform an action or switch to `getScreenshot()` rather than polling the same AX tree repeatedly.
- **Prefer element indices over pixel coordinates**: use `app.click(elementIndex)` and `app.setValue(elementIndex, text)` whenever the control appears in the AX tree. Only fall back to `[x, y]` coordinates when AX actions are unsupported.
- **Use the right coordinate space**: `app.click([x, y])` takes window-relative units, not Retina pixels. After `await app.getScreenshot()`, use `await app.clickScreenshot([x, y])` with pixels of the attached image, whose size is `screenshot_size`. Pass `{width, height}` only when you read the point from the full, uncropped image at another size. One screenshot serves any number of clicks while the window keeps its size and position. Refresh after UI changes and verify the result before any further input.
- **Only invoke documented secondary actions**: `performSecondaryAction(idx, action)` must use an action name actually listed in `actions=[...]` for that element.

## macOS Specifics
- **Permissions**: both **Accessibility** and **Screen Recording** must be granted to the local host terminal/IDE or DeepSeek Code Desktop app.
  - If `cua.diagnostics()` shows `accessibility_trusted: false` or `screen_recording_granted: false`, instruct the user to run `dcl cua setup` in a local macOS terminal (or grant permissions in Desktop settings).
  - After enabling Screen Recording, the user must fully quit (`Cmd+Q`) and reopen the terminal app.
- **SSH sessions**: `sshd-session` cannot inherit desktop permissions. `cua_js` can reach the desktop through the authorized helper; check `cua.diagnostics()` first. A separate shell or legacy screenshot can still fail. A failed capture does not prove earlier input failed.
- **Locked screen / sleeping display**: when `screen_locked: true`, macOS hides non-active windows and renders black frames. Ask the user to unlock the desktop before retrying.
- **Background launch**: `cua.getApp("TextEdit")` or `cua.getApp("com.apple.TextEdit")` automatically launches the app in the background if no window is currently visible.

## Linux Specifics
- **Off-screen points**: a screenshot can include pixels outside the screen. Bind the intended normal window with `var app = await cua.getApp(String(pid), {windowId: id})`. `await app.fitWindow()` asks the X11 window manager to move and shrink that window into the work area and returns its verified bounds. Take a fresh `await app.getScreenshot()` and locate the control again; never reuse the old point. If the manager refuses, inspect the window or ask the user to resize it. For menus use navigation keys instead.
- **X11 menus**: after a click, use the reported menu ID or find the first `[Menu]` in `await cua.listWindows(String(pid))`. Bind `var menu = await cua.getApp(String(pid), {windowId: id})`, then `await menu.getScreenshot()` and `await menu.clickScreenshot([x,y])` using that image. Scroll or use `pressKey` with arrows, Home, End, Enter, Escape or a mnemonic letter. Rebind to the top submenu when it opens. Never type or fill secrets in a menu. A menu may close after selection; check the result without replaying the action.
- **Apps without controls**: many apps expose no AX tree. `getAXState()` then returns `element_count: 0` with a screenshot attached; continue with `clickScreenshot([x, y])`.
- **Focus**: click, scroll and drag bring the window to the front themselves, so no `xdotool windowactivate` or `wmctrl` is needed. If it reports that the window was not focused, look for a dialog of the same app with `listWindows()`.
- **Keyboard**: `typeText` and `pressKey` go to the focused control, so click it first in the same call. In `typeText`, `\n` presses Enter and `\t` presses Tab; one call takes up to 2000 characters. Prefer `setValue` for long text in an editable element. Typing stops when the window loses the focus and says how much was typed: look before you continue, and never replay the whole text. Desktop shortcuts such as `Super+…` and `Alt+Tab` are refused.

## Windows Specifics
- **Isolated background desktop**: use `await cua.createDesktop()` + `await cua.launchInDesktop('notepad.exe')` to automate classic Win32/WPF apps without disturbing the user's primary desktop, and always clean up with `await cua.closeDesktop({ terminateProcesses: true })`.
- **UWP / Store apps** (e.g. modern Calculator): run on the primary desktop (`ApplicationFrameHost`).

## Safety Built-ins
- Password managers (1Password, Bitwarden, KeePass/KeePassXC, LastPass, Dashlane, Enpass, Keychain Access, Passwords.app) are blocked at the engine level.
