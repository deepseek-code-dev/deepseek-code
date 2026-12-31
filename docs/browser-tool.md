# Browser: the built-in native browser

`Browser` is built into `dcl`. The model's JavaScript runs in a restricted
QuickJS realm inside `dcl` (`crates/browser-use-rs`), and Rust drives Chrome
over CDP (`crates/browser-cdp`, chromiumoxide). No dsb, Java, Node.js,
Python, MCP browser service or Desktop Bridge takes part, and nothing has to
be started first. The old dsb backend was removed on 2026-12-29; an
installed `dsb` command is left alone and simply no longer used by `dcl`.

```js
await tools.call('Browser', {
  description: 'Read example.org title',
  code: 'await page.goto(browserUse.args.url); return await page.title()',
  args: {url: 'https://example.org'}
});
```

`code` is required (nonblank, up to 1 MiB), `args` is an object read as
`browserUse.args`. `timeout_ms` sets the script budget (1..900000, default
300000). `state` adds the final title and masked address. `output` is
`compact` (default), `normal` or `debug`. `profile` picks a persistent
profile, `attach_images` attaches the call's own screenshots. The optional
`description` labels the CLI preview. Never put plaintext credentials in the
label, code or input.

## Setup

- `DEEPSEEK_CODE_BROWSER_BACKEND` unset or `native`: the Browser. The old
  value `dsb` is refused with a migration message; any other value with an
  error. The model, pages and project scripts cannot change it.
- Chrome comes from `DEEPSEEK_CODE_BROWSER_CHROME` or PATH (`google-chrome`,
  `chromium`, …). It never runs as root and never gets `--no-sandbox` or
  `--disable-web-security`. A visible Chrome needs `DISPLAY` or
  `WAYLAND_DISPLAY`. On Linux, if the user has confirmed a local X11
  desktop, pass `display: ":N"` (replace N with its number) on the first
  plain call. Only the new Chrome child gets that display. Never guess it.
- `DEEPSEEK_CODE_BROWSER_ACCESSIBILITY=auto` (default) adds
  `--force-renderer-accessibility` to new visible Linux browsers so desktop
  accessibility tools can read pages. `on` forces it on all launches; `off`
  leaves detection to Chrome. Existing and attached browsers are unchanged.
  For visible Linux launches with this flag, the browser child also gets
  `ACCESSIBILITY_ENABLED=1` unless the host already sets `ACCESSIBILITY_ENABLED`
  or `NO_AT_BRIDGE`. This lets Chromium register with AT-SPI without turning
  on desktop-wide accessibility or a screen reader. Linux CUA still needs a
  shared AT-SPI bus and an accessible X11 window.
- Another browser instead (Chrome, Edge or WebView2 started with
  `--remote-debugging-port`, local or remote):
  `DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT=http://127.0.0.1:9222`. A non-loopback
  address also needs `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1`; CDP has no
  authentication, so prefer an SSH tunnel. Each session then opens and
  closes only its own tab.
- `DEEPSEEK_CODE_BROWSER_ALLOW_ROUTES=1` / `…_ALLOW_COOKIES=1` let scripts
  use `page.route` and the `context` cookie calls.
- `DEEPSEEK_CODE_BROWSER_OUTPUT=normal|debug` changes the default output.

## CLI session handoff

In interactive `dcl`, the terminal owns the page. A foreground worker sends
approved Browser calls back to that terminal, without inheriting Vault access.
Worker expiry and switching to a direct turn after `/vault` leave the page open.
`/browser status` checks the local controller and shows the saved task ID, if any.
`BROWSER_BUSY` means a call is running. `BROWSER_OWNED_ELSEWHERE` means another
process holds the lock: page state is unknown here. Use the owning terminal.

`/browser connect work` takes control of the running CLI session named `work`;
`/browser disconnect` returns it to the CLI. To launch a new Chrome on a
confirmed Linux desktop instead, use `/browser display :N`. `/browser close`
ends a browser launched by this task. No dcl restart is needed.

On Unix, attach to a local `browser-use start --session work` **without**
starting a second browser or inheriting `DISPLAY`:

```json
{"session":"work","code":"return await browserUse.status()"}
```

Use only a session the user authorized. `session` picks the live CLI tab,
not a saved profile choice. Do not combine it with `display` or `profile`.
Close your own page or detach from a borrowed one before switching. A task
ID alone is not a connection. Missing or mismatched sessions do not launch
Chrome. The CLI and Browser must see the same local state and profile roots.

Check the page and HTTPS origin before using Vault values in a **separate**
foreground call with `ensure_page: false`. Leave out `session` to reuse the
page. Normal Vault and extension trust checks still apply; CLI upload,
cookie and route permissions do not carry over. No arbitrary CDP address
is accepted. Finish with `await browserUse.detach()` and `ensure_page: false`
to return control to the CLI without closing the tab.

## Pages, snapshots and references

`browserUse.snapshot()` returns the page as text: title and masked address,
an open dialog first, then controls as `@N role "name" = value [states]`,
headings and short texts, frames (other sites marked) and open shadow roots.
`@N` works as a selector (`page.click('@3')`); a reference keeps its number
while its element lives and fails with `STALE_REF` (nothing done) after it
was replaced. `snapshot({mode: 'diff'})` and `browserUse.observe()` return
only what changed; `page.clickAndObserve(target)` clicks once and returns
the change. `page.waitForAny([...])` returns the first of several outcomes
(password, verification code, error, navigation, text, role, URL…).

Frames of other sites in their own process, nested frames and open shadow
roots work like the page itself (`page.frameLocator(css)`, references,
`browserUse.frames()`); a frame behind a modal dialog is reported as
covered.

## Lifecycle and ownership

- The first call opens a Chrome with a temporary profile; the same session
  keeps using that page. `ensure_page:false` never opens one.
- `profile: "NAME"` uses a persistent profile (sign-ins, cookies, storage)
  that stays after the browser closes. When another task has the profile open,
  this one gets a window of its own in that Chrome: the tasks do not see each
  other's tabs, and Chrome ends with the last of them. A joined window has no
  downloads. A Chrome of a `browser-use` session, Computer Use or the user is
  `PROFILE_BUSY`. A page with another profile must be closed first
  (`PROFILE_MISMATCH`). `dcl browser profiles` lists them,
  `dcl browser delete-profile NAME --yes` deletes one.
- `browserUse.status()` names the profile, browser and tab.
  `browserUse.close({})` ends the browser this task started (a persistent
  profile stays), `closeTab()` closes a tab this task may close, `detach()`
  leaves a tab of another browser open, `newTab(url)` opens a tab in the
  task's own browser, `targets()`/`attach({targetId})` switch tabs.
- When the controlled tab closes (a sign-in popup that closes itself), the
  next read continues in the remaining tab with a notice; an action is not
  sent then (`tab_closed`).
- One `dcl` process owns a session's page at a time; another gets `Busy`.
  Chrome ends with `dcl`, including on SIGKILL.

## Chrome extensions

Extensions belong to persistent profiles and are set up by the person:

```sh
dcl browser extensions add --profile work ~/BrowserTools/ZeroOmega/3.5.2
dcl browser extensions list
dcl browser extensions disable|enable|remove|trust|untrust --profile work ID
dcl browser extensions on|off --profile work
```

Changes apply when the profile's Chrome next starts. Unpacked folders are
loaded at every start, so extensions and their settings survive restarts;
`remove` uninstalls (settings included); `on` lets the profile keep
extensions the person installs from the Chrome Web Store (Chrome's own
confirmation). Temporary profiles never run extensions, and the sandbox
stays on. Scripts use `browserUse.extensions()` and
`browserUse.openExtensionPage({id, page: 'options' | 'popup'})`; they never
install anything. A call with Vault values is refused (`VAULT_EXTENSIONS`)
while an enabled extension is not trusted.

## Screenshots, events and files

- `page.screenshot({fullPage})` and `locator.screenshot()` save PNGs under
  the data directory and return the path. `attach_images:true` attaches the
  last two screenshots the call took (never with Vault values).
- `browserUse.events({types, since, limit})` returns console messages,
  page errors, requests, responses, failed requests, dialogs and downloads,
  bounded and masked. `page.on` is not supported.
- Uploads take any local file except keys, credentials, shell history,
  browser profiles and dcl's own data directory. Downloads go to the
  session's own folder in a Chrome this session launched.

## Addresses

Results mask secret query and fragment parameters (tokens, codes, state,
signatures, passwords) and keep ordinary ones and `#/routes`. A masked value
shows as `{browser.env.NAME}`; passing it back to `page.goto()` uses the
real value, which never enters the conversation.

## Human verification

The Browser never clicks or solves a human check. `goto` fails with reason
`human_verification`; the person completes it in the visible Chrome window,
and `browserUse.resumeAfterVerification({timeout})` (a new call) waits
without sending input until the check is gone.

## Failures and unknown outcomes

Validation errors stop a call before anything is sent (`NOT_RUN`,
`NOT_DISPATCHED`). An action that may have reached the page and whose result
is unknown (crash, disconnect, timeout after dispatch, any `evaluate`) is
reported as `OUTCOME_UNKNOWN`; the same batch's next calls and an exact
replay are blocked. Check with
`{"code":"return await page.evaluate(() => location.origin)","ensure_page":false}`
and the business receipt, never by running it again.

## Vault

`vault://name/field` values in `args` reach the page only; that call's
result, logs, messages and dialogs are withheld, and a fixed `Sign-in state:`
line says what the page asks for next. `browserUse.signInState()` returns
one fixed word for the sign-in step. Vault values need the user's own
foreground turn: ToolScript, subagents, background jobs and
`host:"remote"` never get them.

`page.waitForAny([{type:'account'}, {type:'password'}, {type:'verification-code'}, {type:'error'}], {frames:'all', timeout:10000})` includes nested identity frames (up to 30, six levels). The result adds the `frame` path and, when available, a page-level `ref`. Otherwise waits stay in the selected document. Inspect a field without its value via `await page.inspect('@2')` or `await locator.inspect()`. `visible` is not `actionable`: check `aria_hidden`, `inert`, `covered`, `offscreen`, `enabled` and `readonly`. A negative `tab_index` alone is not a blocker. Live frame locators support `await frame.url()`, `await frame.title()` and `await frame.name()`. Check both HTTPS origins before entering credentials.

Protected failures include a fixed diagnostic with the one-based `failed_step`, `method`, `reason`, `completed_steps`, `action_dispatched` for that step, `outcome` and `sign_in_state` when known. Earlier actions may already have succeeded. Never repeat an uncertain submission. For personal verification use the open browser, or focus an empty single HTTPS code field and type `/otp` alone at the idle local CLI. Verify both origins, then enter 4–10 digits in the private panel; Esc cancels. The site may auto-submit. Complete verification and send a new message to continue, never a code in chat.

Check `(await page.url()).startsWith('https://example.com/')` with the trusted
origin before filling, including after a redirect. A trailing `:visible` in a
CSS locator filters hidden matches before strict resolution or `nth()`. It
does not test whether another element covers the target. Use `waitForAny`
for password, verification and error branches. `browser_rejected` means the
provider refused this browser. Stop trying credentials and have the user
sign in manually in a supported browser without remote debugging.

### Protected login links

DCL recognizes magic-link, magic-login, login-link and sign-in-link URL
paths in Bash output. A successful, untruncated foreground stdout of a
direct call can yield a temporary `ref` for an HTTPS URL instead of the URL.
On the matching origin use only:

```json
{"code":"browserUse.openLoginLink()","args":{"origin":"https://example.org","ref":"<ref from the current turn>"}}
```

One ticket is good for a single dispatch within five minutes of that
foreground turn. Navigation is not proof of login; check the account.

### Save a newly issued credential

On an authorized foreground turn, after verifying issuance by a non-secret
indicator on a trusted HTTPS page:

```json
{"code":"browserUse.saveToVault()","args":{"origin":"https://example.org","selector":"#new-token","name":"demo","field":"token"}}
```

Only `description` may be added. The fixed script checks the top-level
origin and one visible read-only element that holds only the value, refuses
masked values, and seals the value in the page (P-256 + AES-GCM) before it
reaches the host, which adds a new field without overwriting one. Only the
reference is returned.

## ToolScript and remote projects

- A ToolScript's `tools.call('Browser', …)` runs in the session's own host
  on the same page, without the Vault or login links.
- In a remote project (`dcl --ssh`) the Browser runs on the user's
  computer; `host:"remote"` runs it on the project's host (Chrome needed
  there). Vault references, saveToVault and login links stay local, and no
  debugging port is opened beyond Chrome's own loopback one.

## Data

Per session under the data directory: `state/browser-native/<sha256>.json`
(binding), `.lock` (owner lock), `-profile` (temporary profile, removed on
close), `-downloads`, `-stats.json` (counts and durations only, see
`dcl browser stats`); screenshots and PDFs under `cache/tool-outputs/browser-native/`.

Persistent profiles live outside the dcl data directory at
`~/.local/state/browsers/profiles/NAME` (`$XDG_STATE_HOME/browsers/profiles/NAME`
or, with higher priority, `$BROWSER_USE_HOME/profiles/NAME`). `NAME.extensions.json`
and `NAME.lock` sit beside the profile. Close the browser before switching
between `profile: "NAME"` and `browser-use start --session NAME`. They share
site data, not tabs. Deleting a profile from either host removes it for both.
For older installations, move `state/browser-native/profiles/NAME` and its
extension settings while browsers are stopped. Never merge same-name folders.

## Standalone command

Other agents and programs use the same engine through `browser-use`:
see [browser-native/browser-use-cli.md](browser-native/browser-use-cli.md).

## Live verification

Needs Chrome as a non-root user and a display (Xvfb counts):

```sh
cargo test --locked -p deepseek-code-browser-cdp -- --include-ignored
cargo test --locked -p deepseek-code-browser-use-rs -- --include-ignored
cargo build --locked -p deepseek-code-browser-use-rs --bin browser-use
BROWSER_USE_TEST_BIN="$PWD/target/debug/browser-use" BROWSER_TEST_DISPLAY="$DISPLAY" \
  cargo test --locked -p deepseek-code-runtime --lib tools::browser::tests::live_ -- --ignored --nocapture
cargo test --locked -p deepseek-code-cli --test sessions_misc sdk::native_browser:: -- --ignored --nocapture
```

Each must run its tests (not 0 filtered). The CLI tests run the built `dcl`
with failing `dsb`, `java`, `node`, `npx` and `python` stubs on PATH and a
sentinel at the old dsb address; nothing may reach them.
