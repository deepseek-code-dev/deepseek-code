---
name: computer-use
description: "Observe and operate native desktop applications via DeepSeek Code's built-in `cua_js` Accessibility-first QuickJS REPL (`ToolLoad({\"names\":[\"computer_use\"]})`). Use whenever the user asks to inspect, click, type into, screenshot, or automate desktop GUI apps."
---

# Computer Use (`cua_js`)

Control native desktop apps on macOS, Windows, and Linux using DeepSeek Code's native Accessibility-first Computer Use engine (`cua_js` + `cua_js_reset`).

## Core Rules

1. **Load only if missing**: if `cua_js` is available, call it directly, including after compaction. Otherwise `ToolLoad({"names": ["computer_use"]})` loads `cua_js` and `cua_js_reset`. Only load `computer_control` when legacy global screen-coordinate input or full-screen screenshots are explicitly requested.
2. **Use `cua_js` for UI actions**: do not bypass `cua_js` with `Bash` (`osascript`, AppleScript, `screencapture`, System Events) unless the user explicitly asks for shell diagnostics. On Linux this includes `xdotool`, `wmctrl`, `import` and `scrot`. If one step does need such a command, for example typing into an app that exposes no controls, return to `cua_js` for the next step.
3. **Prefer purpose-built tools first**: if a dedicated CLI, API, or file tool can complete the task directly without GUI interaction, prefer it.
4. **State belongs to the running worker**: top-level `var` bindings survive calls, not worker restarts (including idle exit), resets or script timeouts. After a fresh start, rebind with `cua.getApp` and refresh the target window's AX tree. Reloading tools does not recover variables.

## Standard Workflow

1. **Preflight permissions first**:
   ```js
   const diag = await cua.diagnostics();
   nodeRepl.write(diag);
   ```
   If `diag.ready !== true`, stop and report the exact missing permissions or lock state (`diag.hints`) and tell the user to run `dcl cua setup` in a local GUI terminal (or use Desktop's Computer Use setup dialog). Do not loop blindly when permissions are missing or the screen is locked.
2. **Discover and bind the target app**:
   - `cua.listApps()` returns `{ apps: AppSummary[], platform: string }` (an object, **not** an array — iterate `res.apps`).
   - `var app = await cua.getApp("TextEdit")` binds the app (and on macOS launches it in the background if not yet open).
3. **Batch deterministic actions + state observation**:
   - Combine deterministic actions and the trailing `await app.getAXState()` in one `cua_js` call to minimize round trips.
   - `getAXState()` returns a compact **diff** against the previous AX tree by default; pass `{ disableDiffing: true }` only when you need a fresh full tree (or after a screenshot-only call).
   - Use `await app.findElements("query")` to locate elements. Check `enabled` and `actions`; do not click through a disabled control. If a window disappeared, refresh `app.listWindows()` rather than reusing its ID.
   - Use `await app.getScreenshot()` or `await app.getAXStateAndScreenshot()` for visual confirmation. Reuse the attached screenshot's saved path instead of recapturing or changing settings just to obtain an image.
4. **Verify end-to-end**: never treat sending a click or keystroke as completion. Confirm the requested outcome is visibly present in the latest AX state or screenshot.

## Native password fields (macOS and Linux X11)

For an authorized sign-in, load `dc-vault` and follow its native password instructions for this platform. Only a standalone `cua.fillFromVault()` host action can consume the reference, not a JS expression. Do not reveal, capture or read back passwords.

On macOS, use `cua.diagnostics()` to check `ready` and `supports_secure_field_v1`. Before filling, check the app, destination and focused secure field's `AXIdentifier` in `getAXState().notes`. Never substitute a screenshot click, keyboard input, clipboard or `setValue` for a missing secure field.

## Reference Guides

- Complete TypeScript API & exact return shapes: [references/api.md](references/api.md)
- Platform nuances, AX diffing, and troubleshooting: [references/guidance.md](references/guidance.md)
- High-risk action confirmation boundaries: [references/confirmations.md](references/confirmations.md)
