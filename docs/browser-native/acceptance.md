# Native Browser (browser-use-rs) acceptance record

Plan: [browser-native-cdp-plan.md](../browser-native-cdp-plan.md). Phases A → B → C → D; E and T are out of scope.
Branch `feat/browser-use-rs`. Crates `crates/browser-cdp` (package `deepseek-code-browser-cdp`, lib `browser_cdp`: Chrome launch, remote endpoint, CDP page operations) and `crates/browser-use-rs` (package `deepseek-code-browser-use-rs`, lib `browser_use_rs`: QuickJS script layer and session ownership). Phases A–C were written as one crate and split afterwards; the paths in those sections are the pre-split ones.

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

## Phase B — restricted QuickJS

ToolScript (`crates/toolscript`) was not split into a new crate. It gained one public entry, `ToolScriptEngine::with_prelude(CustomPrelude)`. With a custom prelude the engine installs only the host-call, log, sleep, args and config bridges, skips `runtime.js` and every Node compatibility primitive (crypto, base64, read-only `fs`), evaluates the caller's trusted prelude separately from the user body, and refuses to run the body if any `__toolscript_*` bridge is still reachable. The ordinary ToolScript path is unchanged.

| Test | Result |
|---|---|
| `cargo test -p deepseek-code-toolscript --lib` | 51 passed (48 existing + 3 new): `custom_prelude_exposes_no_toolscript_or_node_api`, `custom_prelude_that_leaves_a_bridge_is_refused`, `custom_prelude_keeps_function_source_for_page_code` |
| `Function.prototype.toString` on the vendored rquickjs-sys build | keeps the exact source of plain, arrow, async arrow and async named functions (last test above) |

Browser realm (`crates/browser-use-rs/src/prelude.js`, `src/script.rs`):

- Globals: `page`, `browserUse`, `console`, `log`; `context` and `expect` exist only to fail with "not supported". `page`, locators and `browserUse` are frozen proxies: an unknown member (`getByRole`, `clickElementByIndex`, …) throws `BrowserError` with reason `unsupported` and the list of supported members, instead of returning `undefined`.
- Limits (dsb values where dsb has one): source 1 MiB, 200 dispatched steps per script, QuickJS heap 64 MiB, one page action at a time, total time `timeout_ms` (default 300 000, 1..900 000) shared by every step, page calls without a time limit of their own → unknown after 90 s, action default 6.5 s.
- QuickJS runs on a dedicated 16 MiB-stack thread with a current-thread Tokio runtime; nothing QuickJS owns crosses threads. Steps go through a bounded channel (capacity 1) to an executor that runs them in order on the page.
- `page.evaluate(fn, arg)`: the function's source and a separate JSON argument; non-JSON arguments (functions, `undefined`, symbols) and built-in functions are rejected before anything is sent. Closures are not available (the page sees `ReferenceError`).
- The executor keeps its own ledger. After a step ends `OutcomeUnknown`, later steps are not sent (`blocked_after_unknown`), and the run is `OutcomeUnknown` whatever the script returns or catches. A page-changing step that finishes after the script stopped waiting (it returned, threw, timed out or was cancelled) also makes the run unknown. Queued steps are never sent.

| Test | Result |
|---|---|
| `cargo test -p deepseek-code-browser-use-rs --lib` (no Chrome) | 10 passed: help/args/logs, realm has no `tools`/`require`/`fs`/`process`/`Buffer`/`setTimeout`/`fetch`/bridges, 7 unsupported calls fail loudly, actions without a page are not sent, non-JSON `evaluate` arguments rejected, `while(true)` stopped by the 300 ms limit, heap growth stopped by the 64 MiB limit, never-settling promise cancelled in ~200 ms, next script runs normally, 1 MiB source limit (a 300 KiB script runs) |
| live `live_script_acceptance_and_second_read` | the plan's acceptance script verbatim with a `textarea` value containing Chinese, double and single quotes, a backtick, `${x}` and a newline: title and receipt correct, server count **1**, body byte-identical, 6 steps; second call reads URL, receipt and a screenshot from the same page with no reload, count still **1**; `getBrowserState({includeElements:true})` lists `#submit` (button "提交") and `#name` (textbox), and a selector taken from it drives the next call |
| live `live_script_failures_are_bounded_and_not_replayed` | caught reasons `several_matches`, `not_found`, `disabled`, `page_exception`, closure `ReferenceError`; a script that swallows an unknown `evaluate` and returns `{ok:true}` is still `OutcomeUnknown` and its following click was not sent (count **0**); `while(true)` stopped; a 20 s wait cancelled after 300 ms; page answers afterwards; an unawaited click either never ran or turns the run unknown (this run: returned early, count 0) |
| live `live_script_close_releases_only_this_page` | `browserUse.close({})` ends the owned Chrome (PID gone); later page calls fail `no_page` without sending anything; `closeBrowser:true` is rejected (unit test) |

Live command: `docs/browser-native/scripts/run-as-chromeuser.sh <live_script test binary> --ignored --test-threads=1` → 3 passed, 0 ignored at run time. Screenshot: `evidence/phase-b-acceptance.png`.

## Phase C — real `Browser`, sessions and permissions

Backend choice (`crates/runtime/src/tools/browser/native.rs`): `DEEPSEEK_CODE_BROWSER_BACKEND` read from the host process environment. Unset, empty or `dsb` keep the existing dsb path unchanged; `native` selects the native path; anything else is refused (`must be "native" or "dsb"; no script sent`). Model arguments, pages and project scripts cannot change it. In native mode nothing calls `Backend::discover`/`probe`, reads `~/.dsb/config.json`, probes a port or writes a dsb binding; a native failure never falls back.

| Integration point | Native behaviour |
|---|---|
| Session default / resident (`engine_core.rs`) | bounded local check only (`chrome::availability`: executable found, not root); result stored in the session's `browser_resident` like dsb's probe; executor flag `native_browser` makes the catalog offer Browser |
| Tool definition (`tools/mod.rs` → `browser::definition`) | native definition: lists exactly the supported API, says what fails (`expect`, `getByRole`, index clicks, popups, profiles, `attach_images`, Vault…); no `dsb -e`; schema has no `profile`/`attach_images`; fixed per process, so the cached prefix is stable |
| Dispatch (`tool_loop/builtins.rs`) | `native::execute` inside the same `recovery.run_browser`, approval, hooks and Vault scope path as dsb |
| Recovery (`tool_loop/recovery.rs`) | `run_browser` takes any `CheckOrigin`; native targets are `{base:"native", session, id}`; the fixed check reads `location.origin` of this session's live page only, never opens a page, `Closed` when the page or controller is gone |
| Binding hint (`rendering.rs` → `binding_hint`) | from the native binding file only; "bound" never claims an open page |
| Shell (`shell_env`) | exports no `DSB_TASK_ID` in native mode; `DSB_TASK_ID`/`DCL_SHELL_DSB_TASK_ID` are ignored by the native backend (they name dsb tasks) |
| ToolScript worker process (`toolscript_job.rs`) | Browser is exposed but every native call is refused before any lock, binding or Chrome (`cannot be used from a ToolScript job`); in-process `tools.call('Browser')` of the same executor shares the one controller |

Refused before any lock, binding or Chrome (unit test checks the data folder stays empty): Vault references in args values or keys or in code, `saveToVault`, `openLoginLink`, `resumeAfterVerification`, `browserUse.start`, `profile`, `attach_images:true`, `sensitive:true`, bad `timeout_ms`, unknown keys, foreign `task_id`, nested ToolScript worker.

Ownership (`crates/browser-use-rs/src/session.rs`): native binding `<data>/state/browser-native/<sha256(session)>.json` `{backend:"native",id}`, created atomically with `persist_noclobber`, separate from dsb's `browser-bindings` and never migrated. One controller per session per process (registry); one script at a time (`Busy`); across processes an exclusive `File::try_lock` on `<sha>.lock` held for the controller's life, released by the OS when the holder dies (no stale owner, lock files never deleted). Chrome is spawned from a process-lifetime launcher thread with `PR_SET_PDEATHSIG=SIGKILL`, so it ends with dcl even on SIGKILL; its profile `<sha>-profile` belongs to the session and is replaced on the next launch by the new owner. A page that died is reported once and only replaced when `ensure_page` allows it.

| Test | Result |
|---|---|
| `cargo test -p deepseek-code-runtime --lib -- tools::browser:: tool_loop::recovery:: browser_branch_and_denied_call_share_normal_dispatch` | 49 passed, 4 ignored (3 dsb live + `live_native_owned_page`); new: `only_native_or_dsb_is_accepted_and_unset_keeps_dsb`, `refusals_happen_before_any_lock_binding_or_chrome`, `help_and_close_run_without_a_page_and_bind_only_natively`, `recovery_check_never_opens_a_page`, `native_definition_lists_only_what_it_supports` |
| `cargo test -p deepseek-code-browser-use-rs --lib` | 13 passed (adds binding never overwritten, one owner per process, Busy on a lock held elsewhere) |
| live `tools::browser::tests::live_native_owned_page` (`-p deepseek-code-runtime`, `--ignored --exact`) | 1 passed: form submit with `state:true` (URL and title), reuse without reload (count 1), concurrent call Busy with nothing sent, unknown outcome carries a native target and the fixed check returns Checked, Chrome killed → Closed, `ensure_page:false` → `no_page`, binding kept, reopen gives a fresh `about:blank` with no replay (count 1), close |
| live `live_session` (`-p deepseek-code-browser-use-rs`) | 2 passed: a second process gets Busy, the lock is released when the owner is killed; a host killed with SIGKILL takes its Chrome with it, and a new owner starts with a replaced profile; close removes the profile |
| live `sdk::native_browser::live_native_browser_without_dsb` (`-p deepseek-code-cli --test sessions_misc`, real `dcl`, scripted local model, `DEEPSEEK_CODE_BROWSER_BACKEND=native` passed to the dcl process) | 1 passed: Browser resident with the native definition and the same tool list on every request; submit (count **1**), read-back reuse, Vault reference refused before running, unknown `evaluate` → origin checked, sibling click in the same batch not executed, exact replay of the uncertain script not executed, read-only origin check, close in the next turn; a second dcl with `--disallowed-tools Browser` created no native state; dsb sentinel at `DSB_BASE_URL` received **0** requests; stub `dsb`/`java`/`npx` never ran; `node --version` and `python3 --version` ran once per dcl process from the system prompt's environment probe (`crates/runtime/src/prompt/mod.rs`), outside the Browser chain |
| existing CLI checks: `sdk::responses_offline_browser_loads_with_binding_hint`, `sdk::responses_browser_exposes_binding_and_sends_code`, `sdk::toolscript_approval::sdk_resident_browser_reaches_toolscript_worker`; `--test diagnostics -- stable_prefix::`; `--bin dcl -- browser_shows_description_references_and_code_without_argument_values`; `cargo check -p deepseek-code-cli --all-targets`; `git diff --check` | 3 + 9 + 1 passed, check finished, diff clean (dsb default unchanged) |

## After C — crate split, remote CDP endpoint, `dc-browser-use-docs`

Requested on Dec 27 after phase C was pushed.

**Split.** `crates/browser-cdp` holds everything that talks to Chrome (`chrome.rs` launch and process tree, `connect.rs` endpoint, `cdp.rs` driver, `page.rs` operations, `helpers.js`) and has no QuickJS or runtime dependency. `crates/browser-use-rs` keeps the script layer (`prelude.js`, `script.rs`) and ownership (`session.rs`) and re-exports `browser_cdp`. The runtime depends only on `browser-use-rs`. `OwnedPage` is now `ControlledPage`, because an attached page is not owned.

**Remote / existing browser.** Set by the host only, never by the model:

- `DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT` — `http://host:port` or `ws://host:port/devtools/browser/<id>` of any Chrome, Edge or WebView2 started with `--remote-debugging-port`. No `https`/`wss` yet (use an SSH tunnel). An explicit port is required; userinfo is refused.
- A non-loopback host is refused unless `DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1` (CDP has no authentication; anyone who reaches the port controls that browser).
- `/json/version` is fetched with a plain HTTP/1.1 GET (no proxy, no redirects, status 200 only, 64 KiB cap). The WebSocket address it returns must point back to the configured host; a loopback name is rewritten to the endpoint's authority (what a relayed or tunnelled browser reports), any other host is refused.
- With an endpoint set, the native Browser launches no Chrome and needs no display. Each session opens **its own new tab** and closes only that tab; the browser keeps running. `browserUse.targets()` lists page and WebView targets (id, type, title, redacted URL, current flag); `browserUse.attach({targetId})` switches to an existing page in a separate call, and closing then only disconnects. Download behaviour is not changed on a browser we did not launch.

| Test | Result |
|---|---|
| live `live_remote` (`-p deepseek-code-browser-cdp`): headless Chrome on loopback, reached through a TCP relay on the container's LAN address `192.0.2.2` | 2 passed: loopback endpoint without opt-in refused; with opt-in a new tab is opened, `targets()` shows the existing page, `attach` drives it and close leaves it open and the browser alive; an endpoint whose `/json/version` names a different host is refused before any WebSocket |
| live CLI `sdk::native_browser::live_native_browser_without_dsb` with `DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT=http://192.0.2.2:9444` and `…_ALLOW_REMOTE=1` (`scripts/tcp_relay.py` → headless Chrome on `127.0.0.1:9333`) | 1 passed with the same assertions as the launch run; relay log shows **2** connections (HTTP `/json/version` + WebSocket); afterwards the remote Chrome still has its **1** original page |
| live `live_driver` 3, `live_script` 3, `live_session` 2, `live_native_owned_page` 1, CLI launch-mode e2e 1, after the split | all passed |
| `browser-cdp --lib` 6, `browser-use-rs --lib` 10, runtime browser set 49 (4 ignored), `skills::` 82, toolscript 51, CLI regressions 3 + 9 + 1 | all passed |

Not verified: a real Windows machine and Tauri/WebView2 (no Windows host here; WebView2 speaks the same CDP over `--remote-debugging-port`, but its target list and `about:blank` tab creation were not tried). Chrome 156 binds its debugging port to loopback and ignores `--remote-debugging-address`, so a "remote" browser in practice sits behind an SSH tunnel or relay, as in the test. macOS WKWebView and Linux WebKitGTK webviews have no CDP and are not supported.

**Skill.** `crates/runtime/src/skills/bundled/skills/dc-browser-use-docs/SKILL.md`, registered in `bundled_manifest.rs` and `states.rs` as a tool guide (on by default, like `dc-toolscript-docs`). When the Browser tool is the native one and the skill is visible, the catalog adds one line pointing to it. The CLI e2e asserts the skill is listed. `git diff --check` flags the one added manifest line only because that file uses CRLF line endings.

## Phase D — zero-Node trace (N1)

`strace -f -e trace=execve,execveat,connect,clone,clone3,vfork,fork` around the whole CLI test `sdk::native_browser::live_native_browser_without_dsb`, from before the test harness starts until it exits. The test runs the built `dcl` twice (Browser allowed: resident Browser, submit, reuse, Vault refusal, unknown outcome, sibling and replay blocked, read-only check, close; Browser disallowed: denied path) with failing `dsb`/`java`/`node`/`npx`/`python`/`python3` stubs first on PATH and a counting dsb sentinel as `DSB_BASE_URL`. Summary in `evidence/phase-d-zero-node-trace.txt` (made with `scripts/split_strace.py` and `scripts/tree_connects.py`).

| Run | Programs the dcl tree executed | dcl-tree connections | Result |
|---|---|---|---|
| launch mode | `git` ×5, `which zsh/fish/pwsh` ×6, `uname -sr` ×2, stub `node --version` ×2, stub `python3 --version` ×2 (system prompt environment probe, once per dcl), Chrome from `/opt/cft` (3 chrome + 2 crashpad + 1 network-service re-exec) | loopback only: model fixture per dcl and Chrome's DevTools port; sentinel **0** requests | passed |
| attach mode, `HTTP(S)_PROXY`/`ALL_PROXY=http://127.0.0.1:9`, `NO_PROXY=127.0.0.1,localhost` | same probe programs; **no** Chrome started | model fixture on loopback; CDP **directly** to `192.0.2.2:9444` (2: `/json/version` + WebSocket), none to the proxy port | passed |

No `java`, `dsb`, `npx` or real `node`/`python` ran anywhere in either trace. Chrome's own process tree contacted Google hosts (and DNS) as recorded in phase A; that is Chrome's background traffic, not the controller. Not traced separately: compaction/resume and on-demand (`ToolLoad`) paths; the in-process ToolScript path is covered by unit tests, not by this trace.
