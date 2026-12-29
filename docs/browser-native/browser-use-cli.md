# `browser-use`: the native Browser for other agents

`browser-use` is the native Browser (`crates/browser-use-rs`) as one
standalone executable. An agent sends Browser JavaScript; QuickJS inside the
process runs it, and Rust drives Chrome over CDP. No Node.js, Java, Python,
dsb or MCP service is involved. The script API is the same as the
built-in Browser tool in `dcl` (`browser-use api` prints it).

```sh
cargo build --release -p deepseek-code-browser-use-rs --bin browser-use
# target/release/browser-use
```

On Linux x86-64 the release binary is about 10 MB and links only libc,
libm and libgcc_s; it needs Chrome, nothing else.

## Quick start

```sh
browser-use start                    # a visible Chrome that keeps running (--headless for none)
browser-use --arg url=https://example.org <<'JS'
await page.goto(browserUse.args.url);
return await page.title();
JS
browser-use -e 'return await page.url()'   # same tab as the call before
browser-use stop                     # clean quit; --delete-profile also removes cookies
```

`start` launches a Chrome that outlives the command. `--session NAME` (default
`default`) uses the same persistent profile as dcl Browser's `profile: "NAME"`:
`~/.local/state/browsers/profiles/NAME`. If set, `$XDG_STATE_HOME` replaces
`~/.local/state`; `$BROWSER_USE_HOME` takes priority and puts profiles in
`$BROWSER_USE_HOME/profiles/NAME`. CLI session files remain in `browser-use`
under the state directory or directly under `$BROWSER_USE_HOME`. Before upgrading,
stop Chrome and move each old `NAME-profile` folder to the new `profiles/NAME`
without overwriting existing data. On Linux, if a profile used the system keyring,
keep that store by placing an empty `.use-system-keyring` file in the profile root.

Close one browser before launching another Chrome on that profile. To use the
**existing tab** instead, pass `session: "NAME"` to the built-in Browser on
Unix with `code: "return await browserUse.status()"`. Use the same state home.
If no tab was selected, only a unique blank tab can be taken over. Otherwise
select one with `browser-use run --session NAME --target ID -e 'return await page.title()'`.
CLI `run` reports `BUSY` until `browserUse.detach()` releases the session;
the tab and Chrome stay open. See [Browser](../browser-tool.md#cli-session-handoff).
`--delete-profile`
removes the data for both. Every later call without `--endpoint` runs in that browser on the
same tab (`--new-tab` for another), one call at a time per session (a second
concurrent call gets `kind: "busy"`). Downloads go to
`<home>/<session>-downloads`. `status` shows the session. `stop` asks Chrome to quit cleanly, so
cookies and storage stay in the profile for the next `start`.

The script is not Node.js: it runs in QuickJS with `page`, locators,
`browserUse`, `console` and `log`, and has no `require`, `fs` or `fetch`.

## Output, diagnostics and listings

- `run` (also implicit with `-e` or stdin) defaults to `compact`: the result
  or `OK`, followed by logs and notices. Failures show `KIND: message`;
  `OUTCOME_UNKNOWN` adds "Do not retry". **Programs parsing the full reply
  must now pass `--json`** (one line, including `targetId` and optional
  `--state`). `--debug` indents it. `--output compact|json|debug` and
  `--compact` also work. `browser-use COMMAND --help` shows usage. Exit codes:
  0 success, 1 failure, 3 outcome unknown, 4 human verification.
- `browser-use snapshot [--session NAME]` prints the managed page as
  `browserUse.snapshot()` sees it.
- `browser-use profiles` lists shared profile directories even after `stop`.
  `running` means the CLI controls Chrome; `in_use` includes other owners
  such as dcl. `browser-use extensions [--session
  NAME]` lists the managed browser's extensions and their options/popup
  pages.
- `browser-use doctor [--session NAME]` checks Chrome (path and version),
  the user (never root), the display, a configured endpoint, and reports
  the session: profile, owner, tab, page title and masked address. Exit 1
  when something blocks use. On Linux the keyring check reports `basic` or,
  for `.use-system-keyring`, the default Secret Service collection's lock
  state via `busctl`. `locked` or `unknown` means to check the desktop bus
  and keyring before launching. This neither reads secrets nor checks site
  login. A profile move cannot restore an expired or revoked session.
- `serve` keeps its JSON-lines protocol.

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
browser-use run --json --endpoint http://127.0.0.1:9222 -e 'await page.goto(browserUse.args.url); return await page.title()' --arg url=https://example.org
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
  `page.keyboard.press/type` (to the focused element), `setInputFiles`,
  `dragTo`. `press` takes one key or a combination such as `Control+A`.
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
- **Screenshots and PDF:** `page.screenshot()`, `page.screenshot({fullPage: true})`,
  `locator.screenshot()`, `page.pdf()`; the host picks the file.
- **Keys:** `press` and `keyboard.press` take one key or a combination:
  `Control+A`, `Shift+Tab`, `Alt+F4`, `Meta+K`, `ControlOrMeta+C`; F1-F12
  and Insert too.
- **Snapshots and references:** `browserUse.snapshot({limit, scope, mode:
  'full' | 'diff'})`, `@N` references as selectors, `browserUse.observe()`,
  `page.clickAndObserve(target)`, `page.waitForAny([...])`.
- **Frames:** `page.frameLocator('#child')` (and `locator.contentFrame()`,
  chained `frameLocator`) reaches iframes of the same or another site,
  including frames Chrome runs in their own process; `browserUse.frames()`
  lists them. Open shadow roots are searched by CSS and `getBy*`.
- **Events:** `browserUse.events({types, since, limit})` returns console
  messages, page errors, requests, responses, failed requests, dialogs and
  downloads (bounded, masked). `page.on` is not supported.
- **Tabs:** `browserUse.newTab(url)`, `targets()`, `attach({targetId})`,
  `closeTab()`, `detach()`, `status()`. If the current tab closes, the next
  read continues in the remaining tab; an action is not sent then.
- **Extensions:** `browserUse.extensions()`,
  `browserUse.openExtensionPage({id, page: 'options' | 'popup'})`.
- **Waits that start before the action:** `const r =
  page.waitForResponse('**/api/*'); await page.click('#load'); const res =
  await r;` then `res.status()`, `ok()`, `json()`, `text()`;
  `waitForRequest` likewise; `page.waitForDownload()` returns `{path,
  suggestedFilename, bytes}`.
- **Popups and dialogs:** `page.waitForPopup()` takes the next tab the page
  opened and switches to it (`{attach: false}` only reports it).
  `page.handleDialogs({confirm: 'accept', prompt: 'accept', promptText,
  beforeunload})` decides how later dialogs are answered (alerts are
  always accepted; the rest are dismissed by default); `page.dialogs()`
  lists the recent ones.
- **Drag and drop:** `locator.dragTo(other)`, `page.dragAndDrop(a, b)`
  (HTML5 drag and drop and mouse-driven dragging).
- **Uploads:** `locator.setInputFiles(name | [names])`,
  `page.setInputFiles(css, …)`; see below.
- **Routes and cookies (host only):** with `--allow-routes`,
  `page.route(pattern, {abort: true} | {fulfill: {status, body, json,
  contentType, headers}} | {continue: {headers}})` and `page.unroute()`;
  with `--allow-cookies`, `context.cookies(urls?)`,
  `context.addCookies([...])`, `context.clearCookies({name, domain,
  path})`. Route handlers are objects, not functions.

## Extensions and uploads (host only)

Both are off unless the host turns them on; a script cannot.

- `browser-use start --extension DIR` (repeatable) starts Chrome with
  extension loading allowed, loads each unpacked extension over CDP
  (`Extensions.loadUnpacked`, which also works where branded Chrome ignores
  `--load-extension`) and prints their IDs as `extensions`. Scripts may then
  open `chrome-extension://ID/...` pages of those IDs only. For a browser
  someone else runs, pass `--allow-extension ID` to `run` or `serve`;
  browser-use does not install extensions there. A running session refuses
  new extensions or a new upload folder. A later `start` of the same
  session loads the same extension folders again, so the profile keeps the
  extensions and their settings; `start --no-extensions` starts without them.
- Uploads: `setInputFiles` takes any local file (absolute, or relative to
  the staging area, then to the current directory) except sensitive ones:
  SSH and GPG keys, `.pem/.key/.p12/...`, `.env`, `.netrc`, cloud and
  registry credentials, shell history, password stores and browser
  profiles, including the managed sessions' own; those fail with
  `sensitive_file`. `--upload-dir DIR` (`start`, `run`, `serve`) narrows
  uploads to that folder and the staging area (`outside_upload_dir`
  otherwise). At most 32 files of 50 MB each; a single-file input takes
  one. A browser `start` launched gets the paths; any other browser (an
  endpoint, possibly on another machine) gets the bytes through the page,
  as a person's file chooser would.
- Staging: `browser-use upload FILE... [--name
  NAME]`, `browser-use upload --stdin --name NAME`, `browser-use uploads`,
  `browser-use upload --delete NAME`; `serve` takes
  `{"op":"upload","filename":…,"contentBase64":…}` (or `"content"`),
  `{"op":"uploads"}` and `{"op":"deleteUpload","name":…}`. Each receipt has
  `path`, `relativePath`, `bytes` and `sha256`; `setInputFiles('relativePath')`
  finds the file. The files live in `<home>/<session>-uploads`.
- Downloads: a browser `start` launched (and `serve`'s own Chrome) saves
  downloads in `<home>/<session>-downloads` under the name the site gave;
  `--download-dir DIR` chooses another folder, and is the only way to allow
  downloads in a browser reached through `--endpoint`.
- The dc-browser-use-docs skill has a worked case (ZeroOmega proxy setup).

## Endpoints and safety

- `http://host:port`, `ws://host:port/devtools/browser/<id>`, and their TLS
  forms `https://host[:port]` and `wss://…` (certificate checked against the
  public web roots). A non-loopback host needs `--allow-remote` (or
  `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1`): CDP has no authentication.
  Prefer an SSH tunnel to a remote machine.
- The discovered WebSocket must point back to the endpoint's host. No proxy
  and no redirects are followed.
- Scripts cannot name a Chrome binary, launch arguments, an endpoint or a raw
  CDP method; those come only from this command line and environment.
- Screenshots go to `--screenshots DIR` (default
  `$TMPDIR/browser-use-<pid>`), which is kept after exit so the caller can
  read them.
- Vault references are a dcl feature and are not taken by this command.
  Index clicks, `page.on`/`waitForEvent` and cross-origin iframes in
  their own process are not supported (see `browser-use api`).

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
extension's own page, `setInputFiles` and the refused escapes) and
`live_cli_frames_popups_network_downloads_and_more` (key combinations,
dialogs, `waitForRequest/Response`, routes, cookies, an iframe, HTML5 drag
and drop, uploads by path, through the page and from the staging area, a
refused `.env`, a download, a PDF and a popup). Run as a non-root user with
`DEEPSEEK_CODE_BROWSER_CHROME` set.
