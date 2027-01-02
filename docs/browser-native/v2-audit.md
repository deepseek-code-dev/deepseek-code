# Native Browser v2: baseline audit

Task 1 of the v2 plan (native Browser as the only built-in Browser, dsb
removed). This page records where things stood before any v2 change, so each
later task can be compared with the same pages, inputs and machine.

## Test site

`crates/browser-test-site` is a dependency-free local site (test use only,
`publish = false`). One listener answers as two sites, `http://127.0.0.1:PORT`
and `http://localhost:PORT`; Chrome isolates them, so a page of one framed by
the other is an out-of-process iframe (OOPIF). The driver's own refusal
("runs in its own process") on `/xlogin` confirms that the frame really is
out of process, not just another port. Every `POST /api/NAME` is counted, so a
test can prove that an order or a sign-in step was sent once.

| Page | Covers |
|---|---|
| `/form` | Basic form, validation error with `role=alert` and `aria-invalid` |
| `/login` | Multi-step sign-in: account, password, 6-box or single code (`?otp=single`), wrong password, rate limit after 3 failures, `?delay=MS` |
| `/xlogin` + `/auth` | Cross-site identity frame (OOPIF); `?fail=1` makes the outer callback answer HTTP 541 while the identity step succeeds |
| `/checkout` + `/terms` | Modal dialog with readonly price, period and plan, disabled coupon, checkbox, select; three buttons named Continue; readonly API key; open shadow DOM; cross-site terms frame |
| `/shadow` | Open shadow DOM, nested shadow roots, a frame inside a shadow root, a closed shadow root |
| `/nested` + `/frame-a` + `/frame-b` | Same-site frame holding a cross-site frame; a frame added later and replaced on click |
| `/spa` | Hash routes (`#/settings/proxy`), views rebuilt on every render, deleted items |
| `/sensitive` | Credentials in query and fragment next to business parameters; an action that fails |
| `/large` | 600 controls and links |
| `/random-login` | Moves after `?after=MS` to `?to=password|code|failed|done|navfail` |
| `/popup` + `/oauth` | Cross-site authorization popup that reports back with `postMessage`, a plain new tab |
| `/dialogs` | alert, confirm, prompt, beforeunload, a cookie-choice modal |
| `/files`, `/report.txt` | Single and multiple file inputs, a download |
| `/profile`, `/cookie/set`, `/cookie/get` | Local storage and a cookie that should survive a restart |
| `/disconnect` | The server takes an order and drops the connection |
| `/challenge` | A human-verification page that clears itself after `?after=MS` |
| `/slow?ms=`, `/hang`, `/api/items?ms=` | Slow and hanging responses |

## Baseline measurements

`tools::browser::scenarios::scenarios_baseline` (runtime, ignored; needs
Chrome and a display) runs five scenarios through `native::execute`, the same
entry the model's Browser calls use, written the way a careful model uses the
API as it stands: learn the page with `getBrowserState`, act, look again.
Raw numbers: [evidence/v2-baseline.json](evidence/v2-baseline.json).
Chrome for Testing 156, Linux, Xvfb, one run on Dec 29.

| Scenario | Browser calls | Result bytes | Time (ms) |
|---|---:|---:|---:|
| A sign-in, account and password | 3 | 1690 | 4845 (3667 of it the first Chrome start) |
| B multi-step sign-in through a 6-digit code | 4 | 1873 | 2718 |
| C contact form with a validation error | 3 | 1066 | 1317 |
| D checkout facts and the confirm button | 3 | 2049 | 570 |
| E list, detail and back, 21 pages | 21 | 3179 | 1240 |

A successful call that returns `'ok'` is 145 bytes, nearly all of it the
`run_script OK` line and the repeated task binding sentence. Fixed waits
(`waitForTimeout(1000)`) account for about 2 s of scenario B, because there is
no wait for "whichever comes first".

## Capability probes (before v2)

| Probe | Result |
|---|---|
| Fill a field in a cross-site sign-in frame | Fails: `cross_origin_frame` |
| Click a button inside open shadow DOM by role | Fails: `not_found` after 6.5 s |
| Page state shows readonly price `$99.00` | No: only interactive elements, no values |
| Page state hides the readonly API key | Yes (no values at all) |
| Page state keeps business query (`q=rust&page=2`) | No: the query becomes `?…` |
| Page state and failures hide credentials in the URL | Yes |
| Missing element is a plain failure, not an unknown outcome | Yes |
| Three buttons named Continue: failure names the candidates | No: only `several_matches` |

Source findings:

- `helpers.js` `nameOf` falls back to an element's `value` when it has no
  label, placeholder, title or text, so a typed value can become its name.
- `redact_url` removes every query and fragment, which loses search terms,
  page numbers, SPA hash routes and error codes.
- Page state lists only the first 120 interactive elements in DOM order,
  with index numbers that are not accepted by any action.
- Only frames in the page's own process can be entered; there is no list of
  frames.
- Results always repeat `run_script OK` and the binding sentence.
- Vault calls report one fixed look at the page (`getBrowserState`'s human
  check only); there is no sign-in state such as "password required".

## dsb coupling in deepseek-code (to remove in Task 9)

- `crates/runtime/src/tools/browser/`: `http.rs` (dsb HTTP client,
  discovery, auto start), `binding.rs` (dsb task bindings and the shell
  task), `images.rs` (dsb screenshot attachments), `login.rs` and
  `handoff.rs` (dsb login links and human handoff), `sign_in.js`, the dsb
  tool definition and the `DEEPSEEK_CODE_BROWSER_BACKEND` switch in `mod.rs`
  and `native.rs`.
- Tool loop: `engine_core.rs` (dsb probe for availability),
  `builtins.rs` (dsb dispatch), `catalog.rs`, `rendering.rs` (binding hint
  from dsb), `toolscript_job.rs` and `toolscript_approval.rs` (dsb backend
  handed to ToolScript), `setup.rs`/`tool_loop.rs` (`Backend` field).
- Shell: `DSB_TASK_ID` and `DCL_SHELL_DSB_TASK_ID` exported by
  `tools/mod.rs` and `brush_shell.rs`.
- Recovery: `recovery.rs` guards against stopping a shared dsb service from
  Bash (`dsb server stop/restart`), with tests.
- Vault: `crates/vault/src/references.rs` restricts `dc-vault run -- dsb`.
- Tests that use a dsb mock: runtime browser tests, recovery tests,
  ToolScript bridge and parallel tool tests, CLI `stable_prefix`,
  `sessions_misc` SDK browser tests, `tools_cli` remote development.
- Skills and docs: `dc-browser-use-docs`, `dc-vault`, `docs/browser-tool.md`,
  CLI and desktop manual checks, several planning documents.

What native lacked compared with dsb at the start: screenshot attachments
(`attach_images`), named profiles, `page.on` events, Browser calls from a
ToolScript worker, index clicks (replaced by references in v2).

## Tests before v2

- browser-cdp: 12 unit tests, live `live_driver` (3) and `live_remote` (2).
- browser-use-rs: 10 unit tests, live `live_cli` (6), `live_script` (3),
  `live_session` (2).
- runtime: native unit tests in `native.rs`, live `live_native_owned_page`
  and `live_native_vault_args_are_withheld`, a benchmark.
- CLI: `sdk::native_browser::live_native_browser_without_dsb`.
- Gaps: no OOPIF, shadow DOM, multi-step sign-in, checkout or URL privacy
  cases; no measure of result size.
