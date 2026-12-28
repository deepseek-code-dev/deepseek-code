# `browser-use`: the native Browser for other agents

`browser-use` is the native Browser (`crates/browser-use-rs`) as one
standalone executable. An agent sends Browser JavaScript; QuickJS inside the
process runs it, and Rust drives Chrome over CDP. No Node.js, Java, Python,
dsb or MCP service is involved. The script API is the same as the
`DEEPSEEK_CODE_BROWSER_BACKEND=native` Browser tool in `dcl`
(`browser-use api` prints it).

```sh
cargo build --release -p deepseek-code-browser-use-rs --bin browser-use
# target/release/browser-use
```

On Linux x86-64 the release binary is about 10 MB and links only libc,
libm and libgcc_s; it needs Chrome, nothing else.

## Quick start (like dsb)

```sh
browser-use start                    # a visible Chrome that keeps running (--headless for none)
browser-use --arg url=https://example.org <<'JS'
await page.goto(browserUse.args.url);
return await page.title();
JS
browser-use -e 'return await page.url()'   # same tab as the call before
browser-use stop                     # clean quit; --delete-profile also removes cookies
```

`start` launches a Chrome that outlives the command (its own session, a
persistent profile under `$BROWSER_USE_HOME`, `$XDG_STATE_HOME/browser-use`
or `~/.local/state/browser-use`, named by `--session NAME`, default
`default`). Every later call without `--endpoint` runs in that browser on the
same tab (`--new-tab` for another), one call at a time per session (a second
concurrent call gets `kind: "busy"`). Downloads are refused while a call is
connected. `status` shows the session. `stop` asks Chrome to quit cleanly, so
cookies and storage stay in the profile for the next `start`.

The script is not Node.js: it runs in QuickJS with `page`, locators,
`browserUse`, `console` and `log`, and has no `require`, `fs` or `fetch`.

## Two other ways to keep a page

Chrome belongs to the process that launched it and ends with it, so a page
survives between calls only in one of these two shapes.

### `serve`: one process, many scripts

```sh
browser-use serve [--headless] [--chrome PATH] [--screenshots DIR]
browser-use serve --endpoint http://127.0.0.1:9222 [--target ID]
```

Reads one JSON request per line on stdin and answers one JSON line per
request on stdout, in order. The first line is `{"event":"ready",...}`.

```json
{"id":1,"code":"await page.goto(browserUse.args.url); return await page.title()","args":{"url":"https://example.org"}}
{"id":1,"ok":true,"result":"Example Domain","steps":2,"targetId":"…"}
```

Request fields: `code` (required, up to 1 MiB), `args` (object), `timeout_ms`
(1..900000, default 300000), `ensure_page` (default true; false never opens a
page), `state` (adds URL, title and interactive elements). `{"op":"close"}`
or end of input closes what the process owns.

Reply fields: `ok`, `result`, `steps`, `logs`, `notices` (dialogs the host
answered, popups), `note` (a page that ended), `targetId`, and on failure
`kind` and `error`:

| `kind` | Meaning |
|---|---|
| `not_run` | Invalid request, no page, or Chrome could not start; nothing was sent |
| `failed` | The script ran and failed with a known outcome (`failedStep` says which step) |
| `outcome_unknown` | Something that may have changed the page was sent and not confirmed. Do not run it again; check the page and the business receipt first |
| `replay_blocked` | The request repeats the exact script and arguments that just had an unknown outcome; nothing was sent |
| `human_verification` | The page asks a person to prove they are human; nothing was clicked or solved (see below) |
| `busy` | Another call of the same managed session is running (`run` only); nothing was sent |

Without `--endpoint`, `serve` launches its own Chrome on the first request
that needs a page: `DEEPSEEK_CODE_BROWSER_CHROME`, `--chrome` or PATH, a
fresh private profile removed on exit, never as root and never with
`--no-sandbox`. Visible by default (needs `DISPLAY` or `WAYLAND_DISPLAY`);
`--headless` for none. Chrome ends with the process, also on SIGKILL. With
`--endpoint` it opens its own tab in that browser (or controls `--target`)
and closes only its own tab.

### `run`: one script against a running browser

```sh
browser-use run --endpoint http://127.0.0.1:9222 -e 'await page.goto(browserUse.args.url); return await page.title()' --arg url=https://example.org
browser-use run --endpoint http://127.0.0.1:9222 --target <targetId> -e 'return await page.url()'
browser-use targets --endpoint http://127.0.0.1:9222
```

`run` needs a browser that is already running (`--endpoint` or
`DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT`). Without `--target` it opens a new tab
and leaves it open; the reply's `targetId` names it for the next call.
`--close-tab` closes a tab this call opened. Code comes from `-e`, `--file
PATH` or stdin (`--file -` or a heredoc); `--arg KEY=VALUE` adds strings,
`--args JSON` an object. Exit status: 0 ok, 1 failed, not run or busy, 3
outcome unknown, 4 human verification needed, 2 bad usage or endpoint. `targets` lists pages and webviews from `/json/list`
without attaching to them.

## Human verification

browser-use never clicks, bypasses or solves a human check. When a page asks
a person to prove they are human (a challenge interstitial such as "Just a
moment...", or a visible Cloudflare, reCAPTCHA, hCaptcha, PerimeterX,
DataDome or Arkose widget), `goto` fails with reason `human_verification`,
the reply's `kind` is `human_verification` (exit 4) with a `handoff` note,
and `getBrowserState()` carries `humanVerification`. A person completes the
check in the visible browser window (a headless browser has none: restart
without `--headless`, or use your own Chrome through `--endpoint`). Then
`return await browserUse.resumeAfterVerification({timeout})` waits, sending
no input, until the check is gone (default 120 s) and returns
`{cleared, url, title}`.

## Script API

`browser-use api` prints the list. In short:

- **Locators:** `page.locator(css)`, `getByRole(role, {name, exact})`,
  `getByText`, `getByLabel`, `getByPlaceholder`, `getByTestId`,
  `getByAltText`, `getByTitle`; all chain (`page.getByRole('region', {name:
  'Cart'}).getByRole('button', {name: 'Remove'})`) and narrow with `nth(i)`,
  `first()`, `last()`. Texts and names match case-insensitively as
  substrings unless `{exact: true}`, or take a RegExp. A locator must match
  exactly one element when it acts.
- **Actions:** `fill`, `clear`, `click`, `dblclick`, `hover`, `press(key)`,
  `type(text)` (key by key), `check`, `uncheck`, `setChecked`,
  `selectOption(valueOrLabel)`, `scrollIntoViewIfNeeded`,
  `page.keyboard.press/type` (to the focused element). One key at a time: no
  key combinations.
- **Reads:** `textContent`, `innerText`, `innerHTML`, `getAttribute`,
  `inputValue`, `isVisible`, `isHidden`, `isEnabled`, `isDisabled`,
  `isChecked`, `boundingBox`, `count`, `locator.evaluate(fn(el, arg))` (in an
  isolated world: the DOM, not the page's scripts), `page.content()`.
- **Navigation and waits:** `goto`, `goBack`, `goForward`, `reload`,
  `waitForURL(url | glob | RegExp)`, `waitForLoadState('load' |
  'domcontentloaded')`, `waitForTimeout(ms)`, `locator.waitFor({state})`.
- **Assertions:** `expect(locator)` with `toBeVisible`, `toBeHidden`,
  `toBeEnabled`, `toBeDisabled`, `toBeChecked`, `toBeFocused`,
  `toBeEditable`, `toBeEmpty`, `toBeAttached`, `toHaveText`,
  `toContainText`, `toHaveValue`, `toHaveCount`, `toHaveAttribute`,
  `toHaveClass`; `expect(page)` with `toHaveURL`, `toHaveTitle`; all with
  `.not`. They retry observations for up to 5 s (`{timeout}`) and never act.
- **Screenshots:** `page.screenshot()`, `page.screenshot({fullPage: true})`,
  `locator.screenshot()`; the host picks the file.

## Extensions and uploads (host only)

Both are off unless the host turns them on; a script cannot.

- `browser-use start --extension DIR` (repeatable) starts Chrome with
  extension loading allowed, loads each unpacked extension over CDP
  (`Extensions.loadUnpacked`, which also works where branded Chrome ignores
  `--load-extension`) and prints their IDs as `extensions`. Scripts may then
  open `chrome-extension://ID/...` pages of those IDs only. For a browser
  someone else runs, pass `--allow-extension ID` to `run` or `serve`;
  browser-use does not install extensions there. The grant lasts until
  `stop`; a running session refuses new extensions or a new upload folder.
- `--upload-dir DIR` (`start`, `run`, `serve`) lets
  `locator.setInputFiles(name | [names])` and `page.setInputFiles(css, …)`
  put files from that folder into an `<input type=file>`. Names are relative
  to the folder; `..`, absolute paths outside it and links that lead out of
  it fail with `outside_upload_dir`, and without a folder the reason is
  `uploads_off`. At most 32 files; a single-file input takes one. Uploads
  need a browser on this machine, so a remote endpoint refuses the flag.
- The dc-browser-use-docs skill has a worked case (ZeroOmega proxy setup).

## Endpoints and safety

- `http://host:port` or `ws://host:port/devtools/browser/<id>`; no `https` or
  `wss` yet. A non-loopback host needs `--allow-remote` (or
  `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1`): CDP has no authentication.
  Prefer an SSH tunnel to a remote machine.
- The discovered WebSocket must point back to the endpoint's host. No proxy
  and no redirects are followed.
- Scripts cannot name a Chrome binary, launch arguments, an endpoint or a raw
  CDP method; those come only from this command line and environment.
- Screenshots go to `--screenshots DIR` (default
  `$TMPDIR/browser-use-<pid>`), which is kept after exit so the caller can
  read them.
- Vault references, popups, iframes and key combinations are not
  supported, and uploads only come from the host's `--upload-dir` (see
  `browser-use api`).

## Live tests

```sh
cargo test -p deepseek-code-browser-use-rs --test live_cli -- --include-ignored
```

`live_cli_serve_keeps_one_page_and_blocks_replay` (launch mode, headful when
`DISPLAY` is set), `live_cli_run_attaches_and_leaves_its_tab` (a headless
Chrome started by the test) and `live_cli_managed_session_controls_and_human_check`
(`start`, heredoc calls on one tab, `press`, `selectOption`, `nth`, the
human-verification handoff, `busy`, `stop`) and
`live_cli_extension_pages_and_uploads` (`start --extension --upload-dir`, an
extension's own page, `setInputFiles` and the refused escapes). Run as a non-root user with
`DEEPSEEK_CODE_BROWSER_CHROME` set.
