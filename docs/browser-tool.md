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
   Closing a task preserves the session ID. A subsequent page call can reopen it.
6. POST the original code once to `/playwright/command` with `method:run_script`
   and envelope-level `responseMode:compact`. Keep results, failed-step info,
   logs, artifacts and state. Preview 4,000 characters and save longer output
   to the tool-output cache. Never resend on timeout or unknown outcome.
   Exception: on authorized local foreground calls with `vault://name/field`
   in `args` values, resolve only at dispatch to loopback dsb. Suppress diagnostics
   and page state, return status and binding only, and do not cache the payload.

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
cargo test --locked -p deepseek-code-core --lib tools::browser::tests::live_owned_blank_page -- --ignored --exact --nocapture
```

Check that the initial probe is offline, the first call sets the title on
`about:blank`, the next reads it on the same task, and the test releases only
that task. Verify that the backend survives the call. Stop only the test
backend, using the same endpoint and `dsb server stop --when-idle`.

For a CLI check, point a disposable CLI profile at the local OpenAI fixture
`crates/cli/tests/fixtures/conpty-manual-mock.py` and use another offline private
dsb port. Submit `CONPTY browser` in ConPTY. Approve the two page reads only.
Expect `ToolLoad(Browser)`, a Browser header showing the URL script, then
`Browser(Read page title,return await page.title())`, with the same task ID
for both results. Close that ID on the private endpoint before
stopping the idle test backend and fixture.
