---
name: computer-use
description: "Observe and operate native desktop applications via DeepSeek Code's built-in `cua_js` Accessibility-first QuickJS REPL (`ToolLoad({\"names\":[\"computer_use\"]})`). Use whenever the user asks to inspect, click, type into, screenshot, or automate desktop GUI apps."
---

# Computer Use (`cua_js`)

Control native desktop apps on macOS, Windows, and Linux using DeepSeek Code's native Accessibility-first Computer Use engine (`cua_js` + `cua_js_reset`).

## Core Rules

1. **Load only if missing**: if `cua_js` is available, call it directly, including after compaction. Otherwise `ToolLoad({"names": ["computer_use"]})` loads `cua_js` and `cua_js_reset`. Only load `computer_control` when legacy global screen-coordinate input or full-screen screenshots are explicitly requested.
2. **Use `cua_js` for UI actions**: do not bypass `cua_js` with `Bash` (`osascript`, AppleScript, `screencapture`, System Events) unless the user explicitly asks for shell diagnostics. On Linux this includes `xdotool`, `wmctrl`, `import` and `scrot`: `typeText`, `pressKey` and screenshots work for every X11 window, also without controls.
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
   - Put every step you can predict in one `cua_js` call: click, type, press Enter, wait, look. Splitting "type" and "look" into two calls doubles the time.
   - A script that ends with input needs no separate look: the result lists the controls that changed. For a window without controls it gives the path of a saved screenshot and whether the window changed. That image is not sent to you; `Read` it only if you need to see it.
   - `getAXState()` returns a compact **diff** against the previous AX tree by default; pass `{ disableDiffing: true }` only when you need a fresh full tree (or after a screenshot-only call).
   - Use `await app.findElements("query")` to locate elements. Check `enabled` and `actions`; do not click through a disabled control. If a window disappeared, refresh `app.listWindows()` rather than reusing its ID.
   - Use `await app.getScreenshot()` or `await app.getAXStateAndScreenshot()` for visual confirmation. Reuse the attached screenshot's saved path instead of recapturing or changing settings just to obtain an image.
4. **Verify end-to-end**: never treat sending a click or keystroke as completion. Confirm the requested outcome is visibly present in the latest AX state or screenshot.

## Chrome and Chromium on Linux

Prefer the built-in Browser tool for web pages. If a site needs an ordinary Chrome without a debugging port, open it here and write the steps like Playwright, all in one call:

```js
var app = await cua.openBrowser({ profile: 'work', url: 'https://example.com/login' });
await app.getByLabel('Email').fill('demo@example.com');
await app.getByRole('button', { name: 'Next' }).click();
await app.waitForURL('/welcome');
return await app.getByRole('heading').first().textContent();
```

- `openBrowser` uses the persistent profiles of the Browser tool, one user at a time. It returns the already open window of the profile when there is one, and the window stays open afterwards. Without `profile` it takes `computerUse.browser.profile` from the user's `settings.json`, else `default`. On `PROFILE_BUSY` close your own Browser page with that profile first (`browserUse.close({})`), or ask the user; never kill Chrome or remove locks.
- `profile: 'system'` is the user's everyday Chrome with their sign-ins. It opens a window of its own and finds it again later. Use it only when the task needs those sign-ins; never open Chrome through desktop menus or screenshots.
- On a page you do not know, end each call with `return await app.readPage()`. It waits until the page has reacted and settled and returns its text and controls, so the next call can fill and click everything at once. Do not search a page with guessed words.
- Locators wait for one visible, enabled match and send input once, so they need no polling, sleeps or window checks of your own. An error names the candidates: narrow it with `exact`, a parent locator or `nth()`. They search the page; `scope:'window'` adds the toolbar and browser prompts.
- `fill` replaces the text of a field and checks it. On Linux X11, text of 200 characters or more and text with several lines goes into a Chrome page at once as a drop, without the clipboard or Enter; a field that refuses the drop gets one-line text typed. Passwords only through `cua.fillFromVault()`: `await app.getByRole('password').click()`, then the separate Vault call.
- If typing stops because a key or button is held down, the user is at the computer: look at the field before continuing.

For a Chrome that is already open, bind its PID and window ID; `goto`, `url()`, `waitForURL` and the locators work there too. Start with `await app.findMany(queries)` or `await app.diagnostics()` without screenshots. For `no_controls`, renderer accessibility may be disabled. For the user's everyday Chrome on Linux, `cua.openBrowser({profile:'system', restart:true})` restarts it with accessibility enabled, reopens its tabs and returns a window of its own. Unsaved input in open pages is lost, so first check that no page holds a draft you can see, and tell the user that you restarted it. Get the user's confirmation before closing any other browser; then start it with `--force-renderer-accessibility` (no CDP or debugging port needed) and rebind the new window.

Batch known steps in one `cua_js` call. Find controls by AX, including off-screen controls. Use `clickAndWait({target, expect})` with exact names and roles or `waitForAX` with a read-only predicate. Check the result before continuing; never repeat uncertain input. A script ending in input already reports control changes as text. Take a screenshot only if the needed controls are missing. Never read back passwords.

## Native password fields (macOS and Linux X11)

For an authorized sign-in, load `dc-vault` and follow its native password instructions for this platform. Only a standalone `cua.fillFromVault()` host action can consume the reference, not a JS expression. Do not reveal, capture or read back passwords.

On macOS, use `cua.diagnostics()` to check `ready` and `supports_secure_field_v1`. Before filling, check the app, destination and focused secure field's `AXIdentifier` in `getAXState().notes`. Never substitute a screenshot click, keyboard input, clipboard or `setValue` for a missing secure field.

## Reference Guides

- Complete TypeScript API & exact return shapes: [references/api.md](references/api.md)
- Platform nuances, AX diffing, and troubleshooting: [references/guidance.md](references/guidance.md)
- High-risk action confirmation boundaries: [references/confirmations.md](references/confirmations.md)
