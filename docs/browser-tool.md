# Browser: one model call, one dsb script

`Browser` sends JavaScript to dsb's `run_script` command, not to a local JS
runtime. Use the same async function body as `dsb -e`:

```js
await tools.call('Browser', {
  description: 'Read example.org title',
  code: 'await page.goto(browserUse.args.url); return await page.title()',
  args: {url: 'https://example.org'}, state: true
});
```

`code` is required (nonblank, up to 1 MiB). `args` is an object. `timeout_ms`
sets the server script budget (1..900000, default 300000); the HTTP timeout
adds five seconds. `state` requests a final state. The optional `description`
labels the CLI preview; it is not sent to dsb. The CLI shows the code and Vault
references, not arbitrary argument values. Legacy `sensitive:true` no longer
hides the script. Never put plaintext credentials in the label, code or input.
The old method/params and steps formats are not accepted. An approved script
can use the dsb registry, not just the old list of page commands. Treat Browser
as active control, including inside ToolScript. Never stop the shared service.

## Lifecycle and ownership

1. A bounded read-only health probe selects the session default: resident
   when healthy, otherwise loadable. User loading settings, agent restrictions
   and permissions still apply. The definition never contains a task ID.
   Browser results report the binding; on resume, after compaction or when
   another controller binds the task, a reminder follows the current input.
   A binding does not guarantee a live page.
2. Validate the effective input and endpoint/ID before startup. Use
   `DSB_BASE_URL`, otherwise `DSB_HOST`/`DSB_PORT`, `~/.dsb/config.json` or
   `localhost:10049`. Send `DSB_SERVER_TOKEN` only on command POSTs.
3. A connection failure at a loopback HTTP root can launch `dsb --base-url
   URL --no-record health` from PATH. The CLI resolves the backend, starts it
   and waits for readiness. Recheck the service identity before use. Never
   launch during catalog loading, on remote endpoints or after a failed POST.
   `DSB_AUTO_START=0`, `false`, `off` or `no` disables local startup.
   On Windows, if the host denies process creation with breakaway, run the
   health helper inside the host Job. The backend can then end with that Job.
4. Reuse the saved endpoint and task, host `DSB_TASK_ID` or a first-call owned
   `task_id` (decimal string for large IDs). Otherwise allocate a session ID
   atomically. `DSB_SESSION` is a recording label, not an ID. One controller
   per task. IDs do not isolate browser profiles or credentials.
5. By default check `/playwright/tasks` for that ID and `start` a visible task
   only if absent. Never forward another task's details to the model. Use
   `ensure_page:false` for `attach`, `close` or help. Code that calls
   `browserUse.start` gets no page opened before it.
   Set `profile` on ordinary page code to start a named profile or require
   that exact name on the existing task. A different or unverifiable name
   stops dispatch; never close a task to discover its profile.
   Closing a task preserves the session ID. A subsequent page call can reopen it.
6. POST the original code once to `/playwright/command` with `method:run_script`
   and envelope-level `responseMode:compact`. Keep results, failed-step info,
   logs, artifacts and state. Preview 4,000 characters and save longer output
   to the tool-output cache. Never resend on timeout or unknown outcome.
   Exception: on authorized local foreground calls with `vault://name/field`
   in `args` values, resolve only at dispatch to loopback dsb. Suppress diagnostics
   and page state, return status and binding only, and do not cache the payload.

## Screenshots and page changes

Use `{"code":"return await page.screenshot()","attach_images":true}` for a
visual check. A compatible dsb can attach the two latest PNG/JPEG captures
(4 MiB each) to a successful call. DCL validates the capture bytes and digest;
script-returned paths are not file-read permissions. Legacy servers still
return text. Sensitive and Vault calls never attach images. For a deliverable,
use `page.screenshot({path:'shots/view.png',temporary:false})`. Use relative
paths only. The updated dsb can expire unchanged, marked temporary files in
inactive tasks after 24 hours; unsupported filesystems keep them. Use the
`screenshots` cleanup scope with `dryRun:true` to preview eligible files.

If a locator read reports `PAGE_CHANGED`, inspect the new page rather than
repeating a preceding action.

## Human verification

Use `state:true` on ordinary navigation and form actions. When the returned
visible page text or a fixed sign-in check shows a human challenge, DCL
pauses Browser on that binding. A script result or log alone does not trigger
the pause. No page is closed, reopened or refreshed. Tell the user to finish
verification in the open browser and wait. Do not switch controllers.

After the user confirms, call `Browser` with only
`{"code":"browserUse.resumeAfterVerification()"}`. This is a fixed DCL
operation, not a dsb method. A new typed message permits one read-only check
on the original active task, not a retry of the submitted action. Task
notifications and automatic continuation do not count. On an unstable read
or a remaining challenge the pause persists. If the task is gone DCL reports
the loss without opening a replacement. When the prompt clears, inspect the
actual result before continuing. Clearing the challenge does not prove that
sign-in or the previous operation succeeded.

## Protected login links

DCL recognizes specific magic-link, magic-login, login-link and sign-in-link
URL paths in Bash output, including fragment credentials. A successful,
untruncated foreground stdout of a direct call, in a worker too, can yield a temporary `ref` for
an HTTPS URL instead of the URL itself. For an authorized sign-in, verify the
site and sender first. On the already bound matching origin use only:

```json
{"code":"browserUse.openLoginLink()","args":{"origin":"https://example.org","ref":"<ref from the current turn>"}}
```

This is a fixed DCL operation, not a dsb method. One ticket is good for a
single dispatch, for at most five minutes in that foreground turn. It cannot
be expanded in JavaScript or restored from history. Navigation is not proof
of login. Check the resulting account, not the URL. Do not print a login
link, copy it into a prompt or tool arguments, or fetch it in a background job.
This targeted masking is not a general secret scanner. Raw transport recordings
are still wire copies; existing records and external logs are not rewritten.

## Save a newly issued credential

On an authorized foreground turn, use this exact Browser input shape after
verifying issuance by a non-secret indicator on a trusted HTTPS page:

```json
{"code":"browserUse.saveToVault()","args":{"origin":"https://example.org","selector":"#new-token","name":"demo","field":"token"}}
```

This is a DCL operation, not a dsb method. Only `description` may be added.
It reuses an active bound loopback task without startup, navigation or retry.
The fixed script checks the top-level origin and one visible read-only text
input, read-only textarea, `code`, `pre`, or a plain element that holds nothing
but one word. It refuses a masked value (`****`, `••••`) and says which check
failed. It seals the value in the page
with an ephemeral P-256 exchange and AES-GCM before returning through dsb.
The host decrypts and inserts a new field without overwriting an existing one.
Only the reference and binding are returned. Neither the selector nor encryption
can establish that the site issued a fresh token or protect against a malicious
page. Do not capture page state, screenshots, responses or values for debugging.

## Live verification

Use a configured local dsb installation, an unused test port and a visible
desktop. Do not use an inherited task or interrupt another service. Set
`DSB_BASE_URL` to the private loopback endpoint for the test process only.

```sh
cargo test --locked -p deepseek-code-runtime --lib tools::browser::tests::live_owned_blank_page -- --ignored --exact --nocapture
cargo test --locked -p deepseek-code-runtime --lib tools::browser::tests::live_owned_screenshot_attachment -- --ignored --exact --nocapture
cargo test --locked -p deepseek-code-runtime --lib tools::browser::tests::live_owned_human_handoff -- --ignored --exact --nocapture
```

Check that the initial probe is offline, the first call sets the title on
`about:blank`, the next reads it on the same task, and the test releases only
that task. With the updated server already running, the second test checks
that a local fixture returns a PNG in the image channel, not in the text.
The third simulates a prompt and completion on `about:blank`: submit, close
and automatic checks are blocked, early confirmation cannot clear it, and
the same document, draft and single submission survive the final recheck.
Each test releases its own task. Stop only the test
backend, using the same endpoint and `dsb server stop --when-idle`.

For a CLI check, point a disposable CLI profile at the local OpenAI fixture
`crates/cli/tests/fixtures/conpty-manual-mock.py` and use another offline private
dsb port. Submit `CONPTY browser` in ConPTY. Approve the two page reads only.
Expect `ToolLoad(Browser)`, a Browser header showing the URL script, then
`Browser(Read page title,return await page.title())`, with the same task ID
for both results. Close that ID on the private endpoint before
stopping the idle test backend and fixture.

## Native backend (browser-use-rs)

The same `Browser` tool can run without dsb, Java or Node: the model's
JavaScript runs in a restricted QuickJS realm inside `dcl`
(`crates/browser-use-rs`), and Rust drives Chrome over CDP
(`crates/browser-cdp`, chromiumoxide). Acceptance record:
[browser-native/acceptance.md](browser-native/acceptance.md).

**Enable it** from the host only, before starting `dcl`:

```sh
DEEPSEEK_CODE_BROWSER_BACKEND=native dcl
```

Unset, empty or `dsb` keeps dsb; any other value is refused. The model,
pages and project scripts cannot change it, and a native failure never falls
back to dsb. In native mode nothing reads `~/.dsb`, probes dsb or exports
`DSB_TASK_ID` to shells.

Chrome comes from `DEEPSEEK_CODE_BROWSER_CHROME` or PATH (`google-chrome`,
`chromium`, …). It must not run as root: the native backend never passes
`--no-sandbox`. It is headful, so it needs `DISPLAY` or `WAYLAND_DISPLAY`.
To use another browser instead (Chrome, Edge or WebView2 started with
`--remote-debugging-port`, local or on a remote Windows or Linux machine):

```sh
DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT=http://127.0.0.1:9222 \
DEEPSEEK_CODE_BROWSER_BACKEND=native dcl
```

A non-loopback endpoint also needs `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1`;
CDP has no authentication, so prefer an SSH tunnel
(`ssh -N -L 9222:127.0.0.1:9222 user@host`). `https://` and `wss://`
endpoints are accepted; the server's certificate is checked against the
public web roots. Each session then opens and closes its own tab; the browser
keeps running.

**Example** (one call):

```js
await page.goto(browserUse.args.url);
await page.fill('#name', browserUse.args.name);
await page.click('#submit');
await page.locator('#receipt').waitFor();
return {title: await page.title(), receipt: await page.locator('#receipt').textContent()};
```

**Supported:** navigation (`goto` to http, https or about:blank, `goBack`,
`goForward`, `reload`, `waitForURL`, `waitForLoadState`), locators
(`locator(css)`, `getByRole/Text/Label/Placeholder/TestId/AltText/Title`,
chained, `nth/first/last`, `page.frameLocator(css)` for iframes of the same
site), actions (`fill`, `clear`, `click`, `dblclick`, `hover`, `press` and
`page.keyboard.press` with combinations such as `Control+A` or `Shift+Tab`,
`type`, `check`, `uncheck`, `selectOption`, `setInputFiles`, `dragTo`),
reads (`textContent`, `innerText`, `innerHTML`, `getAttribute`,
`inputValue`, `is*`, `boundingBox`, `count`, `locator.evaluate`,
`page.content`), `expect` assertions with `.not`, screenshots of the
viewport, the full page or one element, `page.pdf()`, `evaluate`, waits
started before the action (`waitForResponse` with `json()`/`text()`,
`waitForRequest`, `waitForDownload` into the session's folder),
`waitForPopup()` (switches to the new tab), `handleDialogs`/`dialogs`,
`browserUse.args`, `help()`, `getBrowserState`, `close`,
`resumeAfterVerification`, and with an endpoint `targets()` and
`attach({targetId})`. Uploads take any local file except keys, credentials,
shell history, browser profiles and DeepSeek Code's own data directory; a
browser on another machine gets the bytes through the page. Vault
references in `args` work as with dsb: the value reaches the page, and the
result, logs, messages and dialogs of that call are withheld.
`browserUse.saveToVault()` and `browserUse.openLoginLink()` use the same
fixed scripts and checks as dsb (HTTPS only). The full list: [browser-use-cli.md](browser-native/browser-use-cli.md#script-api).
`console.log` output is returned. Limits: 1 MiB source, 200 page steps,
64 MiB VM memory, 6.5 s per action, `timeout_ms` 1..900000.

**Not supported (fail with a clear error):** index clicks, `page.on` and
`waitForEvent` (use the waits above), cross-origin iframes that run in
their own process, uploading sensitive files, profiles, `attach_images`,
`sensitive:true`, and Browser calls from a ToolScript worker process.
`page.route` and `context.cookies/addCookies/clearCookies` work only when
the host sets `DEEPSEEK_CODE_BROWSER_ALLOW_ROUTES=1` or
`DEEPSEEK_CODE_BROWSER_ALLOW_COOKIES=1`. Vault references are checked
before any page opens: without the turn's Vault access nothing is read.

**Human verification:** the native Browser never clicks or solves a human
check. `goto` fails with reason `human_verification` when a page asks a
person to prove they are human; the person completes it in the visible
Chrome window, and `browserUse.resumeAfterVerification({timeout})` (a new
call) waits without sending input until the check is gone.

**Failures:** an action that may have reached the page and whose result is
unknown (crash, disconnect, timeout after dispatch, any `evaluate`) is
reported as outcome unknown; the same batch's next calls and an exact
replay are blocked. Check with
`{"code":"return await page.evaluate(() => location.origin)","ensure_page":false}`
and the business receipt, never by running it again.

**Data lifecycle:** per session, under the data directory:
`state/browser-native/<sha256>.json` (binding), `<sha256>.lock`
(cross-process owner lock, released by the OS), `<sha256>-profile` (Chrome
profile, replaced on the next launch, removed by `browserUse.close`),
`<sha256>-downloads` (files from `page.waitForDownload()`, only in a Chrome
this session launched), and screenshots and PDFs under `cache/tool-outputs/browser-native/`. The dsb binding
`state/browser-bindings` is not read, changed or migrated. Chrome ends with
`dcl`, including on SIGKILL. An attached browser keeps its own profile and
pages.

**Switching back:** leave the native session, then start a new session with
`DEEPSEEK_CODE_BROWSER_BACKEND` unset (or `dsb`). Nothing is migrated and no
earlier action is replayed; the native files can be deleted when no `dcl`
uses them.

Other agents can use the same native Browser through the standalone
`browser-use` command: see [browser-native/browser-use-cli.md](browser-native/browser-use-cli.md).

**Live verification** (needs Chrome as a non-root user and a display):

```sh
cargo test --locked -p deepseek-code-browser-cdp -- --include-ignored
cargo test --locked -p deepseek-code-browser-use-rs -- --include-ignored
cargo test --locked -p deepseek-code-runtime --lib tools::browser::tests::live_native_owned_page -- --ignored --exact --nocapture
cargo test --locked -p deepseek-code-runtime --lib tools::browser::tests::live_native_vault_args_are_withheld -- --ignored --exact --nocapture
cargo test --locked -p deepseek-code-cli --test sessions_misc sdk::native_browser::live_native_browser_without_dsb -- --ignored --exact --nocapture
```

Each must run its tests (not 0 filtered). The CLI test runs the built `dcl`
with the backend set on that process, a dsb sentinel and failing `dsb`,
`java`, `node`, `npx` and `python` stubs on PATH; it checks that the
sentinel gets no request. Set `DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT` (and
`…_ALLOW_REMOTE=1`) to run the same test against another browser.
