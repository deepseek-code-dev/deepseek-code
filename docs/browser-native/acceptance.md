# Native Browser (browser-use-rs) acceptance record

> **Historical record (v1, Dec 28, 2026).** Since 2026-12-29 the dsb backend is removed and the
> native Browser is the default: `DEEPSEEK_CODE_BROWSER_BACKEND` is no longer needed. Current
> behaviour: [browser-tool.md](../browser-tool.md); v2 work: [v2-progress.md](v2-progress.md).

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

- `DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT` — `http://host:port` or `ws://host:port/devtools/browser/<id>` of any Chrome, Edge or WebView2 started with `--remote-debugging-port`. `https://` and `wss://` are accepted too, with the certificate checked against the public web roots (port 443 when none is given). For plain `http`/`ws` an explicit port is required; userinfo is refused.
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

## Phase D — native latency and memory (N8)

**No dsb baseline.** On Dec 28 the user chose not to build dsb in this environment, so the numbers below are native absolute values only. They are not a comparison: no speed-up or memory saving is claimed.

Harness: `tools::browser::tests::bench_native_latency_and_memory` (`-p deepseek-code-runtime`, ignored), built with `cargo test --release`. It calls `native::execute`, the same entry an approved Browser call reaches in `builtins.rs`, so model generation and approval are excluded. Local Rust page (the `native_site` fixture), Chrome for Testing 156 **headful on Xvfb**, non-root, 4 vCPU Xeon 2.1 GHz. Nothing is pre-warmed: each call creates its QuickJS realm; Chrome starts on the first call of a session. Three full runs; raw samples in `evidence/phase-d-native-bench-headful*.json`.

- Cold: a new session each time, from dispatch to the returned title (launch Chrome with a fresh profile, connect, `goto` local page, `title`), then `browserUse.close`. 7 per run.
- Warm: one session, 3 warm-up rounds, then 40 rounds of the four operations in turn: empty call (`return 1`), title, form (goto + fill + click + wait for the server receipt + read it), screenshot.

| Operation | Samples (ok / n) | p50 ms (run 1 / 2 / 3) | p95 ms (run 1 / 2 / 3) |
|---|---|---|---|
| cold start to first title | 21 / 21 | 413 / 419 / 412 | 1067 / 442 / 420 (run 1's first launch: 1067; the other 20 cold starts 396–442) |
| empty call | 120 / 120 | 1.2 / 1.2 / 1.2 | 1.5 / 1.6 / 1.6 |
| title | 120 / 120 | 2.1 / 2.2 / 2.3 | 2.5 / 2.8 / 2.7 |
| form submit + receipt | 120 / 120, server count exactly 40 per run | 159.9 / 159.5 / 159.4 | 162.6 / 163.0 / 161.9 |
| screenshot (1280×900 PNG to file) | 120 / 120 | 37.7 / 38.7 / 37.5 | 66.0 / 71.0 / 65.1 |

Memory, PSS from `/proc/<pid>/smaps_rollup` (KiB; swap 0 in every sample, the machine has no swap). Peaks are sampled every 100 ms during the warm rounds, so a shorter spike can be missed.

| Part | Run 1 | Run 2 | Run 3 |
|---|---|---|---|
| ① controller in-process, before any Browser use | 25 610 | 25 262 | 25 467 |
| ① with a live page, idle (increment) | 36 626 (+11 016) | 36 404 (+11 142) | 36 336 (+10 869) |
| ① peak during warm rounds | 37 242 | 37 492 | 37 076 |
| ② external controller process (JVM, Node…) | none | none | none |
| ③ Chrome process group, idle (14 processes) | 496 387 | 501 859 | 499 275 |
| ③ Chrome peak | 563 211 | 582 701 | 579 653 |
| ④ total idle (① with page + ③) | ≈533 000 | ≈538 300 | ≈535 600 |

① is the test process that hosts the runtime library, not a full `dcl`: the increment (~11 MiB) is what opening one native page adds to the host process (QuickJS realm thread, Tokio tasks, chromiumoxide handler, buffers). It was not measured as "`dcl` with Browser vs the same `dcl` build without Browser". The Chrome group is headful Chrome on Xvfb with its GPU, network, storage and renderer processes; the same Chrome would run under dsb, so it is not a native-only cost.

Observation: the form round trip (~160 ms) is dominated by navigation to a page served with `Connection: close` and the receipt wait's polling, not by the controller (an empty call is ~1.2 ms, a CDP-backed title ~2 ms).

Not measured: dsb (no baseline), headless mode, Windows/macOS, a remote endpoint's latency, and memory of a full release `dcl`.

## Final requirement table (N1–N8)

| ID | 实现位置 | 命令/场景 | 实际结果与数量 | 证据路径 | 未验证/风险 |
|---|---|---|---|---|---|
| N1 全链路不依赖 Java/Node/dsb | `crates/browser-cdp`（chromiumoxide 0.9.1）、`crates/browser-use-rs`、`runtime/src/tools/browser/native.rs` | A 依赖审计；D strace 真实 dcl 端到端（启动模式、带代理的远程端点模式）；dsb 哨兵 + 失败桩 | 依赖树无 node/v8/napi/jni/pyo3；dcl 进程树没有运行 java、dsb、npx 或真正的 node/python；哨兵 **0** 次请求；控制端连接只到本机（或配置的端点），设了代理仍直连；无回退 | `evidence/phase-a-cargo-tree-features.txt`、`phase-a-process-split.txt`、`phase-d-zero-node-trace.txt` | dcl 自身的系统提示环境探测会跑 `node --version`/`python3 --version`（不属于 Browser 链路）；Chrome 自身仍访问 Google 后台；压缩/恢复和按需加载路径未单独跟踪 |
| N2 一次 JS 脚本完成业务 | `prelude.js`、`script.rs`、`page.rs` | `live_script_acceptance_and_second_read`；CLI e2e | 方案验收脚本原样跑通，带中文/引号/换行的输入字节一致，服务端计数 **1**，6 步；第二次调用同页读回，计数仍 1；截图可读 | `evidence/phase-b-acceptance.png`、`phase-a-form.png` | — |
| N3 受限 VM | `toolscript` `with_prelude`、`prelude.js`、`script.rs` | `browser-use-rs --lib`（10）、toolscript（51）、`live_script_failures_are_bounded_and_not_replayed` | 无 tools/require/fs/process/fetch/桥接；7 个不支持接口明确报错；死循环、永不完成的 Promise、64 MiB 内存上限、1 MiB 源码、取消、未等待动作均受控，下一次脚本正常 | 本文件 Phase B | 未做模糊测试 |
| N4 所有权与生命周期 | `session.rs`（绑定文件、`File::try_lock`、进程内注册表）、`chrome.rs`（PDEATHSIG、进程组） | `live_session`（2）、`live_native_owned_page`、`live_remote`（2）、单元测试 | 跨进程只有一个所有者，另一个 Busy；宿主被 SIGKILL 时 Chrome 一起退出；崩溃后 `ensure_page:false` 不开页、绑定保留、重开为全新空白页且不重放；拒绝/仅加载不建状态；远程模式只关自己开的标签、接管页面只断开 | 本文件 Phase C 与拆分后一节 | Windows/macOS 启动路径未实测；远程端点的浏览器归用户所有，接管页面后的状态由用户负责 |
| N5 不重放 | `script.rs` 执行台账、`page.rs` OutcomeUnknown、`recovery.rs` `CheckOrigin` | `live_native_owned_page`、`live_script_failures…`、CLI e2e | 吞掉未知结果并返回 ok 的脚本仍判为未知，后续点击未发送（计数 **0**）；同批兄弟调用和精确重放被拦；固定只读检查只读本会话活页；崩溃后为 Closed；服务端始终计数 **1** | 本文件 Phase B、C | — |
| N6 权限与凭据 | `native.rs` `validate`、`builtins.rs` 原有审批/Hook/Vault 路径 | 单元测试（数据目录保持为空）、CLI e2e（批准、`--disallowed-tools` 拒绝、假 Vault 引用） | Vault 引用、saveToVault、openLoginLink、profile、attach_images、sensitive、嵌套 ToolScript 进程均在加锁、绑定或启动 Chrome 前拒绝；拒绝的 dcl 不建任何原生状态 | 本文件 Phase C | 原生凭据能力属 E，未实现；未逐项检查历史与缓存文件中无原值（预拒绝在读取原值之前） |
| N7 兼容与回退 | `browser/mod.rs`、`engine_core.rs`、`toolscript_job.rs`（未设或 `dsb` 时走原路径） | runtime Browser 测试 49 过 4 忽略；CLI 3；`stable_prefix` 9；`dcl` bin 1；`cargo check --all-targets`；skills 82 | 默认 dsb 行为与工具定义不变，前缀稳定；dsb 绑定不读不改不迁移；切回只需新会话不设开关 | 本文件 Phase C；`docs/browser-tool.md` | dsb 真机用例需独立 dsb 服务，本环境未跑；显式切回只做了配置层测试 |
| N8 内存与延迟 | `bench_native_latency_and_memory` | Release，三轮：冷启动 7×3、热调用 4 种各 40×3 | 成功率 100%；冷启动 p50 ≈ 410 ms；空调用 1.2 ms、标题 ≈ 2 ms、表单 ≈ 160 ms、截图 ≈ 38 ms（p50）；控制端进程增量 ≈ 11 MiB PSS，无外部控制进程；Chrome 进程组空闲 ≈ 490 MiB | `evidence/phase-d-native-bench-headful*.json` | **没有 dsb 基线**（用户选择不构建），不声称提速或省内存；未测完整 release dcl 的增量、无头模式、远程延迟、Windows/macOS |

## After D — standalone `browser-use` command

Requested on Dec 28 after phase D. `crates/browser-use-rs/src/bin/browser-use.rs`, usage in [browser-use-cli.md](browser-use-cli.md). `serve` keeps one page across JSON-line requests (own Chrome, or own tab at an endpoint); `run` executes one script at an endpoint and leaves its tab for the next call (`--target`); `targets` reads `/json/list` without attaching. New in `browser-cdp`: `ControlledPage::target_id`, `ControlledPage::detach` (keep a tab this host opened), `Endpoint::pages`.

| Test | Result |
|---|---|
| `cargo test -p deepseek-code-browser-use-rs --bins` | 3 passed: arguments are strings or a JSON object only and no Chrome flag can be passed; timeout range; non-loopback endpoint needs `--allow-remote`, `https` refused |
| live `live_cli_serve_keeps_one_page_and_blocks_replay` (headful on Xvfb) | passed: form submit with Chinese, quotes, backtick, `${}` and newline: receipt correct, server count **1**; second request same `targetId`, logs and a screenshot file; unsupported call `failed`, bad args and a non-object line `not_run`; a click then a hanging `evaluate` → `outcome_unknown` (count 2); the exact same request → `replay_blocked`, count still **2**; read-only origin check ok; EOF → exit 0 and no `browser-use` Chrome left |
| live `live_cli_run_attaches_and_leaves_its_tab` (headless Chrome started by the test) | passed: `targets` lists 1 page; `run` opens a tab (title correct) and leaves it (2 pages); `--target` reuses it and submits (count 1); hanging `evaluate` exits **3**; page still there; `--target` with `--close-tab` refused (exit 2); `--close-tab` on a new tab leaves 2 pages; failed click exit 1; unknown target exit 1; non-loopback endpoint without `--allow-remote` exit 2; the browser keeps running |
| manual `serve --endpoint` against a running headless Chrome | its own tab opened (2 targets), reused by the next request, closed at EOF (1 target left) |
| after the change: live_driver 3, live_remote 2, live_script 3, live_session 2; runtime browser set 49 (5 ignored), CLI 3, stable_prefix 9, dcl bin 1, toolscript 51, skills 82, `browser-cdp --lib` 6, `browser-use-rs --lib` 10 | all passed |

Not verified: Windows and macOS builds of the command, Tauri/WebView2 through `run`.


## browser-use: managed browser, more controls, human-verification handoff, merge

Requested on Dec 28: `start`/`stop` and endpoint-free heredoc calls like dsb, then task tests with the command, fixes, and a merge to main.

**Managed browser.** `browser-use start` launches Chrome detached (`setsid`, persistent profile, sandbox kept, never as root) and records `{pid, endpoint, profile, targetId, uncertain}` in the session state file. Calls without `--endpoint` (`browser-use <<'JS' … JS`, `browser-use -e …`) attach to it, reuse the start page and then the same tab, hold a per-session lock (`busy` for a concurrent call), refuse downloads while connected, and keep the "do not replay an uncertain script" guard across processes. `stop` sends `Browser.close` first and only then signals the process group, after checking that the pid is still that Chrome.

**Task tests and what they found.** Real sites through the sandbox's proxy: github.com repository page read and a link click to Issues worked (its asset host is not allowed in this sandbox, so pages render without CSS/JS); pypi.org answered with a bot-check page. Local scenario site (forms, `<select>`, checkbox, radio, contenteditable, SPA with `pushState` and delayed content, slow navigation, button far below the fold, `target=_blank`, Enter/Escape handlers, concurrent calls, Chrome killed from outside, stop/start):

| Found | Fix |
|---|---|
| No way to press a key (Enter to submit a search) | `page.press(css, key)` / `locator.press(key)`: named keys or one character, real `Input.dispatchKeyEvent` after focusing; unknown keys refused before sending |
| `<select>` could not be set; `fill` waited the full 6.5 s before `not_editable` | `selectOption(valueOrLabel)` (value, then label; reports available values; disabled options refused); `fill` on a `<select>` fails at once with a hint |
| `locator.first()/nth()` missing, so lists needed `evaluate` | `nth(i)` (negative from the end), `first()`, `last()` on every locator operation |
| Cookies and localStorage lost after `stop`/`start` (process group was signalled) | clean `Browser.close` before any signal |
| A Chrome started by `start` saved downloads (the browser-wide setting does not survive the setting connection) | every managed call refuses downloads on its own connection; verified no file lands |
| `targets` opened a tab to list tabs | reads `/json/list` without attaching |
| Bot-check pages looked like ordinary pages to the script | human-verification handoff below |

**Human verification.** A trusted helper recognises only strong signals: interstitial titles ("Just a moment", "Attention Required", "Client Challenge", "Verify you are human", …) or a visible Cloudflare/Turnstile, hCaptcha, reCAPTCHA (anchor/bframe), PerimeterX, DataDome or Arkose widget. `goto` then fails with reason `human_verification`; `getBrowserState()` carries `humanVerification`; the command's reply has `kind: human_verification`, a `handoff` note and exit 4. `browserUse.resumeAfterVerification({timeout})` polls every 500 ms without sending any input and returns `{cleared, url, title}` or fails with the same reason. Nothing clicks, bypasses or solves a check. dcl's native Browser now accepts `resumeAfterVerification` too (it only waits); its tool description tells the model to hand the check to the user.

| Test | Result |
|---|---|
| live `live_cli_managed_session_controls_and_human_check` (headful on Xvfb) | passed: `start` twice reuses the browser; heredoc call on the start page (1 page total); same `targetId` next call; `selectOption` by label → `size m`, disabled option → `disabled`, missing → `no_option`, `fill` on select → `not_editable`; `fill` + `press('Enter')` → `searched 查询`; `first`/`nth(1)`/`last`/`nth(7).count()` = one/two/three/0; bad key refused; challenge page → exit 4, `resumeAfterVerification` → cleared after the page's own 2 s; widget page → exit 4, state shows `cloudflare`, resume with 800 ms → exit 4; server submissions 0; concurrent call → `busy`; `status`; `stop --delete-profile` → no Chrome left, profile removed |
| live `live_cli_serve_…`, `live_cli_run_…` | passed |
| pypi.org search page (real) | `goto` → `human_verification` (title "Client Challenge"); the check did not clear by itself in this sandbox, and nothing was clicked |


## browser-use vs dsb: what was added for parity, and what is still missing

Requested on Dec 28 ("哪些功能是 deepseek-browser-use 有的,但是目前的 browser-use 没有的 … 如果需要请支持"). Compared against dsb's server-script surface (`docs/server-script.md`) and its registry method list.

| Area | dsb | browser-use now |
|---|---|---|
| Locators | full Playwright locators | CSS, `getByRole` (implicit roles and accessible names, `{name, exact}`, RegExp), `getByText`, `getByLabel`, `getByPlaceholder`, `getByTestId`, `getByAltText`, `getByTitle`, chaining, `nth/first/last`; trusted helpers in an isolated world |
| Actions | click, fill, type, press, check, hover, dblclick, select, drag, upload, mouse/keyboard | click, fill, clear, dblclick, hover, press and keyboard.press with combinations, type, check/uncheck/setChecked, selectOption, setInputFiles, dragTo/dragAndDrop, keyboard.type, scrollIntoViewIfNeeded. Not: raw mouse coordinates |
| Reads | text, html, value, attribute, state, box, listeners | textContent, innerText, innerHTML (200 000 chars), getAttribute, inputValue, isVisible/Hidden/Enabled/Disabled/Checked, boundingBox, count, locator.evaluate, page.content (500 000 chars). Not: listeners |
| Navigation and waits | goto, back, forward, reload, waitForURL/LoadState/Function/Response | goto, goBack, goForward, reload, waitForURL (exact, glob, RegExp), waitForLoadState (load, domcontentloaded), waitForTimeout, locator.waitFor, waitForResponse/Request (started before the action), waitForDownload. Not: networkidle, waitForFunction |
| Assertions | 17 locator + 2 page matchers, `.not` | the same 17 + 2, `.not`, retrying observations only (default 5 s); failure reports the actual value |
| Screenshots | page, element, full page, PDF | page, full page, element, PDF |
| Tabs and frames | popups, newPage, frames | `page.waitForPopup()` switches to a tab the page opened; `targets()/attach`; `frameLocator` for iframes in the same process. Not: cross-origin iframes in their own process, `context.newPage` |
| Network, cookies, storage, emulation | route, requests log, cookies, storage, viewport, geolocation, offline, headers, credentials | response and request waits with bodies; `page.route` (abort, fulfill, continue with headers) and context cookies only when the host allows them (`--allow-routes`, `--allow-cookies`, or the `DEEPSEEK_CODE_BROWSER_ALLOW_*` settings in dcl). Not: emulation, HTTP credentials |
| Credentials | Vault, saveToVault, openLoginLink | dcl's native backend: Vault references in args (result, logs, messages and dialogs withheld), saveToVault (same fixed script and ECDH ciphertext as dsb), openLoginLink (same one-use ticket and origin check). Not in the standalone command |
| Human checks | handoff and resume | handoff and `resumeAfterVerification` (only waits; never solves) |
| Profiles | named, cloned, user profile | one persistent profile per managed session (`--session NAME`); no cloning, no user's own profile |
| Android / WebView | adb forward | not added; any Chrome/Edge/WebView2 with a CDP port works through `--endpoint` |

Dec 28, second step ("能支持的全部支持,除去敏感文件不能上传,其他都可以上传"): uploads of any non-sensitive file (also through the page for a browser on another machine) and a staging area like dsb's upload endpoint, key combinations, popups, dialogs the script answers, request and response waits, routes and cookies behind host switches, same-process iframes, drag and drop, downloads, PDF, TLS endpoints, and the Vault features in dcl's native backend. Live: `live_cli_frames_popups_network_downloads_and_more` and `live_native_vault_args_are_withheld` passed with the 18 earlier live tests (20 in all). Not verified here: a real `https`/`wss` endpoint (no trusted TLS endpoint in the sandbox), saveToVault and openLoginLink end to end (both require an HTTPS page), Windows/WebView2.

Findings while testing the additions on the local scenario page: `getByText` picked a visible container when the matching text sat in a hidden child (fixed: innermost match first, as Playwright); a `<section>` with `aria-label` had no `region` role (fixed). `goBack` to a page restored from the back/forward cache keeps the state the script left (correct browser behaviour, noted in the test).

| Test | Result |
|---|---|
| live `live_cli_locators_expect_keyboard_and_history` (headful on Xvfb) | passed: label/placeholder/role/test-id/alt/title/text locators, chained region → button, strict failure `several_matches`, 6 assertions passing and one failing with `assertion_failed`, hover reveals a menu, dblclick, `type` fires 3 keydowns, `keyboard.press('Enter')`, check/uncheck, clear + `toBeEmpty`, `locator.evaluate`, `content`, full-page and element screenshots, link click + `waitForURL('**/form')`, back/forward/reload, `waitForURL` timeout; no form submitted |
| `browser-use-rs --lib` 10 (unsupported list updated), `browser-cdp --lib` 7, `--bins` 3 | passed |
| all live suites after the change: live_cli 4, live_driver 3, live_remote 2, live_script 3, live_session 2, runtime `live_native_owned_page` 1, CLI `live_native_browser_without_dsb` 1 | passed |
| regressions: runtime browser set 49 (5 ignored), CLI 3, stable_prefix 9, dcl bin 1, toolscript 51, skills 82, `cargo check -p deepseek-code-cli --all-targets` | passed |
