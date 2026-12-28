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

## Two ways to keep a page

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
PATH` or `--file -` (stdin); `--arg KEY=VALUE` adds strings, `--args JSON`
an object. Exit status: 0 ok, 1 failed or not run, 3 outcome unknown, 2 bad
usage or endpoint. `targets` lists pages and webviews from `/json/list`
without attaching to them.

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
- Vault references, uploads, popups, iframes, `expect` and role locators are
  not supported (see `browser-use api`).

## Live tests

```sh
cargo test -p deepseek-code-browser-use-rs --test live_cli -- --include-ignored
```

`live_cli_serve_keeps_one_page_and_blocks_replay` (launch mode, headful when
`DISPLAY` is set) and `live_cli_run_attaches_and_leaves_its_tab` (a headless
Chrome started by the test). Run as a non-root user with
`DEEPSEEK_CODE_BROWSER_CHROME` set.
