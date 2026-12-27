# Native Browser (browser-use-rs) acceptance record

Plan: [browser-native-cdp-plan.md](../browser-native-cdp-plan.md). Phases A → B → C → D; E and T are out of scope.
Branch `feat/browser-use-rs`. Crate `crates/browser-use-rs` (package `deepseek-code-browser-use-rs`, lib `browser_use_rs`).

Environment for every live run below unless a row says otherwise:

- Ubuntu 24.04 container, 4 cores, 15 GB, no swap. Rust 1.100.1.
- Chrome for Testing **156.0.8078.74** (linux64, `chrome-linux64.zip` sha256 `6e7ae419155154457cb6a4df159884aa0e2faa730eae537e97af81be90fced31`), unpacked to `/opt/cft`.
- The container runs as root. Chrome refuses to start its sandbox as root and the native Browser never adds `--no-sandbox`, so every live run uses a dedicated non-root user (`chromeuser`) through `setpriv`, with a clean environment (`env -i`): see `scripts/run-as-chromeuser.sh`.
- Display: Xvfb `:99` (1280x900x24). Chrome runs **headful** (no `--headless`) on that display. This is a visible window as far as Chrome is concerned; no human looked at it. Treat "visible mode" in this record as "headful on Xvfb", not as a check on a physical screen.

## Requirement → evidence (plan §6)

`ID | 实现位置 | 命令/场景 | 实际结果与数量 | 证据路径 | 未验证/风险` — filled per phase below; the final table is at the end.

## Phase A — native driver

### Rustwright 0.3.2 (preferred driver): rejected

Probe: `rustwright = "=0.3.2"` (rustwright-core 0.3.2, MIT, `default-features = false`, so no pyo3), a release binary that launches the pinned Chrome headful with `chromium_sandbox = true`, opens a local form, fills Chinese text, clicks, evaluates with an argument and takes a screenshot. Functionally it worked (1 server submission, screenshot 21 441 bytes, launch+goto 2.7 s).

Why it fails the plan's hard conditions:

| Check | Finding | Evidence |
|---|---|---|
| Telemetry | `rustwright-core/src/telemetry.rs` POSTs an `engine_launched` event to `https://us.i.posthog.com/i/v0/e/` on every first launch per process, from its own thread, and writes `~/.cache/rustwright/telemetry_id`. The probe run made that connection (the session's egress proxy refused it: `us.i.posthog.com:443 connect_rejected`) and created the ID file. | `rustwright-core-0.3.2/src/telemetry.rs` lines 14-21, 56-110; probe run 2026-12-27 15:58 UTC |
| Turning telemetry off | Only through process environment variables (`DISABLE_TELEMETRY`, `RUSTWRIGHT_DISABLE_TELEMETRY`, `DO_NOT_TRACK`). dcl would have to set a global variable in its own multithreaded process (inherited by every shell command the user runs) or ask users to set one. The plan rules out both. | same file, `telemetry_disabled()` |
| Pipe transport | Also only through the process variable `RUSTWRIGHT_CDP_TRANSPORT=pipe`. | `rustwright-core` lib.rs `chromium_pipe_transport_requested` |
| Sandbox default | Adds `--no-sandbox` unless `chromium_sandbox = true`. Usable, but a wrong default for this host. | lib.rs `chromium_default_launch_args` |
| Page script injection | Injects an init script that deletes `navigator.webdriver` and spoofs `userAgentData`. Not requested by the plan. | lib.rs ~57590-57931 |

Decision (plan §3A decision point): switch to **chromiumoxide 0.9.1** behind the same small interface and rerun A. Only one native driver is kept; Rustwright is not a dependency of the branch.

### chromiumoxide 0.9.1 (used)

- Pinned `chromiumoxide = "=0.9.1"`, `chromiumoxide_types = "=0.9.1"`, `default-features = false` (drops the `bytes` feature; no `fetcher`, so it never downloads a browser). License MIT OR Apache-2.0. No build scripts in chromiumoxide, `_cdp`, `_types`, `_pdl`. No telemetry code. Its non-optional `reqwest` dependency is only used for `http://` discovery URLs; the native Browser always passes a `ws://127.0.0.1:…` address, so no HTTP discovery happens. Feature tree: `evidence/phase-a-cargo-tree-features.txt`. No pyo3, napi, jni, node or v8 crate in the tree.
- `HandlerConfig.ignore_https_errors` is set to **false** (chromiumoxide defaults to true).
- The library is async (Tokio), so no dedicated thread is needed for a synchronous API. Dropping a future never counts as undoing a sent command: the operation layer marks anything sent and unconfirmed as `OutcomeUnknown`.

Launch (`crates/browser-use-rs/src/chrome.rs`):

- The executable comes only from the host: `DEEPSEEK_CODE_BROWSER_CHROME` (absolute path) or fixed names on `PATH` / fixed install paths. A script cannot name a binary, an argument, a CDP address or a CDP method.
- Fresh private profile per controller (`tempfile`, mode 0700), `--remote-debugging-port=0` (Chrome picks a free port), process group of its own, `kill_on_drop`. The WebSocket address is built from the `DevToolsActivePort` file inside that profile and must be `ws://127.0.0.1:<port>/devtools/browser/<hex-id>`; no HTTP `/json/version`, no proxy, no redirects, no other Chrome.
- Sandbox kept: no `--no-sandbox`. As root the launch is refused up front with a clear message.
- Downloads are denied (`Browser.setDownloadBehavior deny`). JavaScript dialogs are answered at once by the host (alert accepted; confirm, prompt and beforeunload dismissed) and reported; a page that opens a new tab is reported and the original page stays the controlled one.
- Shutdown kills the whole process group and deletes the profile.

Operations (`src/page.rs`): `goto` (http, https, about:blank only), `title`, `url`, `evaluate(source, arg)` (function source plus a separate CDP value; never spliced into source), `click`, `fill`, `textContent`, `count`, `waitFor`, `screenshot`, `getBrowserState`. Element work runs in an isolated world the page cannot see. Click and fill re-resolve the selector on every attempt, require exactly one match, wait (default 6.5 s, as dsb) until the element is visible, enabled (and editable for fill) and actually hit at its centre (`DOM.getContentQuads` + `elementFromPoint`), then send real input (`Input.dispatchMouseEvent`, `Input.insertText`). Only observations are retried; once input is sent, any error is `OutcomeUnknown`.

| Test (real Chrome, headful on Xvfb, non-root) | Result |
|---|---|
| `live_driver_form_round_trip`: navigate to a local Rust site, read the title, fill a textarea that appears 400 ms after load with `中文 "引号"` + newline, click submit, wait for the receipt, read it via parameterised `evaluate`, screenshot, read the receipt a second time, close | pass; server counted **1** submission with the exact value; screenshot 1280 wide, saved; second read equal and still 1 submission; Chrome PID gone after close; ~0.7 s for the round trip after launch |
| `live_driver_actionability_and_failures`: two matches, no match, disabled, invalid selector, fill on a button, `file:` and `chrome:` URLs, unknown operation, covered button, button replaced every 30 ms, page exception, quote-laden argument echoed unchanged, never-settling page promise, page still answers afterwards | pass; reasons `several_matches`, `not_found`, `disabled`, `invalid_selector`, `not_editable`, `invalid_url` ×2, `unsupported`, `covered`, `page_exception`; never-settling promise → `OutcomeUnknown`; server submissions **0** |
| `live_driver_dialogs_popups_and_downloads`: alert, confirm, prompt, popup, download link, beforeunload on a following navigation | pass; notices: alert accepted, confirm/prompt/beforeunload dismissed (3), popup reported; titles prove the page kept answering; no downloaded file |

Command (3 tests, 3 passed, 0 ignored at run time):

```bash
cargo test -p deepseek-code-browser-use-rs --test live_driver --no-run
docs/browser-native/scripts/run-as-chromeuser.sh <live_driver test binary> --ignored --test-threads=1
```

Process and network proof (`strace -f -e trace=execve,connect,clone,clone3,vfork,fork`, split by process tree with `scripts/split_strace.py`; result `evidence/phase-a-process-split.txt`):

- Programs started: the test binary, Chrome (9 execs over 3 launches, including its zygotes) and `chrome_crashpad_handler`. No `node`, `java`, `python`, `dsb`.
- Controller connections: **3, all to 127.0.0.1** (one CDP WebSocket per test).
- Chrome's own connections: loopback (the test site), DNS, D-Bus, and Google hosts that Chrome contacts by itself even with `--disable-background-networking` / `--disable-component-update` (`accounts.google.com`, `clients2.google.com`, `www.google.com`, `update.googleapis.com`, `redirector.gvt1.com`, from DNS queries). These come from Chrome, not from the native controller; the same Chrome binary does this under dsb too.
- A separate Chrome started by `chromeuser` with its own profile before the run was still alive afterwards; no `dcl-browser-*` profile or Chrome process was left behind.

Unverified / risks after A: macOS and Windows launch paths are written but not run; the remaining Chrome background traffic is not removed; the proxy check of the CDP connection with `HTTPS_PROXY` set is done in D.
