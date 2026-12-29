# Native Browser v2: measured progress

Same fixture pages, inputs and machine as the Task 1 baseline
(`docs/browser-native/v2-audit.md`). Calls / bytes of tool result the model
reads / wall time. Raw numbers: `evidence/v2-task5.json`.

| Scenario | Before v2 | Old calls, v2 output | v2 calls (snapshot, refs, waitForAny, clickAndObserve) |
|---|---|---|---|
| A sign-in (account, password) | 3 / 1690 B / 4845 ms | 3 / 1382 B / 1791 ms | 2 / 593 B / 1191 ms |
| B multi-step sign-in through a 6-digit code | 4 / 1873 B / 2718 ms | 4 / 1422 B / 2893 ms | 2 / 439 B / 1347 ms |
| C contact form with a validation error | 3 / 1066 B / 1317 ms | 3 / 760 B / 1342 ms | 3 / 600 B / 1810 ms |
| D checkout facts and the confirm button | 3 / 2049 B / 570 ms | 3 / 1741 B / 555 ms | 1 / 584 B / 564 ms |
| E list, detail and back, 21 pages | 21 / 3179 B / 1240 ms | 21 / 297 B / 1334 ms | 21 / 297 B / 1289 ms |
| Total | 34 / 9857 B / 10.7 s | 34 / 5602 B / 7.9 s | 29 / 2513 B / 6.2 s |

- Bytes fell 75% overall: compact results (no repeated binding, no
  `run_script OK`, no step counts) and diffs instead of whole page states.
- A and B no longer sleep a fixed second: `page.waitForAny` returns when the
  next step shows. C's v2 run spends its time on two real submissions; the
  browser's own form check is reported at once ("The browser's form check
  stopped the submission: ...") instead of a 5 s wait.
- Probes that failed in the baseline and pass now: filling a cross-site
  frame, clicking inside open shadow roots, AMBIGUOUS listing candidates,
  readonly business values (in `browserUse.snapshot()`), plain success in
  2 bytes (`OK`).

Diagnostics for a session: `dcl browser stats` (or `--json`); counts and
durations only, never page content, input or addresses.

## Task 7: native capabilities

Live tests (real Chrome for Testing 156, non-root, sandbox on):
`browser-use-rs/tests/live_tabs.rs`, `live_extensions.rs`,
`live_cli.rs::live_cli_output_modes_doctor_and_extension_restart`, runtime
`live_v2_attachments_and_events`, `live_v2_extensions_through_the_tool`, and
the real `dcl` in `sessions_misc::sdk::native_browser::live_native_browser_in_toolscript`.

- **Page events**: `browserUse.events({types, since, limit})` returns console
  messages, uncaught errors, requests, responses, failed requests, dialogs
  and downloads, oldest first, bounded (200 console entries, 50 returned by
  default) and masked (no headers, bodies or cookies). `page.on` and
  `page.waitForEvent` fail with a pointer to `events` and the waits.
- **Tabs and popups**: `browserUse.newTab(url)` in the task's own browser.
  `page.waitForPopup()` starts when awaited, so `const p = page.waitForPopup();
  await page.click(...); await p` works (OAuth popups). When the controlled
  tab closes (a popup that closes itself, `window.close()`), the next read
  continues in the remaining tab with a notice; an action is not sent
  (`tab_closed`, "Nothing was done; check this page").
- **Screenshots**: `attach_images: true` on a Browser call attaches the last
  two screenshots that call took (PNG/JPEG, 4 MiB each), only paths the host
  itself wrote; refused with Vault values. Element screenshots inside a
  cross-site frame are clipped at the frame's place in the page, and no
  longer resize the viewport (which blanked out-of-process frames).
- **ToolScript**: a script's Browser calls go to the session's own host,
  which owns the page; the Vault and login links stay with direct turns
  (`VAULT_CONTEXT_UNAVAILABLE` from a script).
- **Chrome extensions** (per persistent profile; temporary profiles never
  run extensions; the sandbox stays on):
  - `dcl browser extensions add|remove|enable|disable|trust|untrust|on|off
    --profile NAME` and `list`. The person's settings file sits beside the
    profile; changes apply when the profile's Chrome starts. Unpacked
    folders are loaded again at each start, so extensions and their
    settings survive restarts; `remove` uninstalls (settings included);
    `on` lets the profile keep extensions the person installs from the Chrome
    Web Store (Chrome's own confirmation; nothing is installed by a script).
  - Scripts: `browserUse.extensions()` and `browserUse.openExtensionPage({id,
    page: 'options' | 'popup'})`; then ordinary locators work on the page.
  - Vault: a call with Vault values (or saveToVault) is refused
    (`VAULT_EXTENSIONS`) while an enabled extension is not trusted by the
    person (`dcl browser extensions trust`).
  - `browser-use start --extension DIR` remembers the folders: a later
    `start` loads them again (`--no-extensions` starts without them).
  - Verified with two fixture extensions: a proxy switcher that sets
    `chrome.proxy` (pages really load through the fixture HTTP proxy after
    saving the options page) and a notes extension; settings kept after a
    restart; profiles isolated; disable and remove applied.
  - Not verified here: ZeroOmega itself. Its options UI needs a bower build
    whose registry this sandbox cannot reach, and building third-party code
    here was not allowed. Loading a built ZeroOmega folder uses the same
    path as the fixture proxy extension.
- **browser-use CLI**: `run --output json` (default, unchanged) | `compact`
  | `debug` (`--compact`, `--json` short forms); `snapshot`, `profiles`,
  `extensions`, `doctor` (Chrome, user, display, endpoint, session, tab and
  page title with masked address; exit 1 on a problem). `serve` is unchanged.
- **Remote projects (`dcl --ssh`)**: `host:"remote"` runs the Browser tool
  on the project's host; Vault references, saveToVault and login links are
  refused there; no debugging port is opened beyond Chrome's own loopback
  one, and remote CDP endpoints still need the host's explicit opt-in.

## Task 8: native by default

- With `DEEPSEEK_CODE_BROWSER_BACKEND` unset, empty or `native`, `dcl`
  uses the native Browser; no configuration is needed.
- `DEEPSEEK_CODE_BROWSER_BACKEND=dsb` fails before any script runs, with a
  message saying dsb is no longer supported and to unset the variable or set
  it to `native`. Nothing falls back to dsb.

## Task 9: dsb removed

- The dsb backend (HTTP client, binding, handoff, login helper, image
  fetch, the `sign_in.js` helper) is gone from the runtime. The shell no
  longer receives dsb variables. The Browser tool, its help and the system
  prompt describe the native Browser only.
- Unit tests that used a dsb server now use an in-process fake browser
  (`tests.rs` `Fake`) or a fake CDP endpoint; dsb-only tests were removed.
- Recovery texts name "a shared browser service" generally; the shell guard
  that keeps scripts from starting a dsb server stays.
- Skills (`dc-browser-use-docs`, the ZeroOmega case, `dc-vault`) and
  `docs/browser-tool.md` rewritten for the native Browser.

## Task 10: regression, release and install

- Docs: `browser-use-cli.md` (output modes, snapshot/profiles/extensions/
  doctor, events, tabs, extensions); v1 records marked historical.
- Full regression (`node scripts/regression.mjs --skip
  deepseek-code-desktop`), all live suites against real Chrome, the real
  `dcl` through ToolScript, release build and install: see the final report
  in the task thread. Failures that also fail on main in this sandbox (no
  bubblewrap, no ssh server) are listed there.
