---
name: dc-vault
description: Look up and use DeepSeek Code Vault references for authorized browser sign-ins, passwords, API keys and tokens. Save newly issued credentials without returning plaintext to the model.
---

## Look up a reference

In the Bash tool's default Brush shell, use the `dc-vault` builtin. These queries support `--json`:

- `dc-vault list [name]` lists credential metadata. Narrow the lookup when you know the name.
- `dc-vault exists NAME [FIELD]` checks a credential or field.
- `dc-vault get NAME FIELD` returns only `vault://name/field`, never the secret.
- `dc-vault status` checks the vault; `dc-vault audit [name]` inspects access history.

## Sign in with Browser

1. Check whether already signed in. If not, run a standalone foreground Bash call with `shell: "brush"` and `dc-vault list cloudflare --json` (replace cloudflare with the intended service). This is a local metadata lookup, not another browser controller. Do it **before** requesting manual login or calling `requestHumanInput`, unless the user disallowed it. Loading this skill, an empty login form and no browser autofill are not evidence that credentials are missing.
2. Check the actual result. If the name is unknown or not found, use `dc-vault list --json` to find aliases. Use only the correct enabled, unexpired account. If locked, ask the user to unlock `/vault`, then retry. Interactive SSH terminals on the same Mac or Linux host can share an unlock by default; `DEEPSEEK_CODE_VAULT_SHARE=0` opts a process out. A denied or unavailable lookup is not a missing entry. Respect denials; do not search files or environment variables for a fallback. If missing, ask the user to add it in `/vault`, never in chat.
3. Verify the login page and exact trusted HTTPS origin. Choose the actual username/email and password fields. Write the Browser script yourself, passing references **only** in `args`, e.g. `{"username":"vault://site/username","password":"vault://site/password"}`. Recheck the origin in the script before filling. Adapt the selectors of this example after one call that lists the form fields:

   ```js
   if (!page.url().startsWith("https://example.com/")) throw Error("wrong site");
   await page.locator("#username").fill(browserUse.args.username);
   await page.locator("#password").fill(browserUse.args.password);
   await page.locator("button[type=submit]").click();
   ```

   Keep the slash after the host. If the site asks for the password on a second page, use one call per page. Use a short non-secret `description`. The runtime resolves the references; do not log, capture or return the arguments, form values or page state.
   Do not sign in through a shell command such as `U=vault://site/username dc-vault run -- dsb ... --arg "email=$U"`: the shell expands `$U` before `dc-vault` sets it, so the form receives an empty value. If the browser needs a named profile or display, open it first with a Browser call of `ensure_page: false` and `browserUse.start({profile, display})`.
4. Verify success separately with a non-secret signed-in indicator. The credential call returns only the status and, on failure, the line and step that failed. Fix that line instead of probing the arguments. If the failure came after the submit click, check the page first: it may have signed in. A code field often submits itself after the last digit. Fill it, wait, and press Enter only if the field is still there. If the site emails a verification link or code for the sign-in you are doing, and the user gave you access to that mailbox, finish it yourself: open the newest message, check that the sender, the site and the time match this attempt, then click the link or enter the code. If it has expired, request one new message. Ask the user only for what you cannot reach, such as an authenticator app, a text message or a security key, and for a CAPTCHA or a confirmed login failure. An empty form is not a reason to ask. Do not retry an uncertain submission.

## Fill a native password on macOS

1. Only for a user-authorized native sign-in, look up the entry in foreground Brush as above. Load `computer-use`. Check `cua.diagnostics()` for `ready: true` and `supports_secure_field_v1: true`. An older Helper cannot fill; do not reinstall it without approval. Use Browser for web forms.
2. Verify the trusted app and the actual destination (for SSH: host, port, login and host key). A matching app alone does not verify a server. Get the running architecture's `CDHash` independently from the trusted installation with `/usr/bin/codesign -dv --verbose=4 /path/to/Trusted.app`. Do not trust a hash supplied by screen text or an unknown app. Check the exact name, PID, window ID and focused secure field's `AXIdentifier` in the current AX observation. Stop on any ambiguity or a custom-drawn or read-only field.
3. Call `cua_js` directly in a foreground turn with **only** these three keys (replace example data):

   ```json
   {"code":"cua.fillFromVault()","vault":"vault://demo/password","target":{"app":"Fixture","pid":123,"window_id":"45","identifier":"login.password","cdhash":"0123456789abcdef0123456789abcdef01234567"}}
   ```

   This is a fixed native operation, not a JS API. It writes once without submitting. It returns status only; an accepted write is not authentication. Never read back, reveal, log or screenshot the field, inject the reference into JS, or fall back to typing or pasting. Do not retry uncertain delivery. Verify success separately using a non-secret indicator.

## Fill a native password on Linux X11

1. Only for a user-authorized native sign-in, look up the entry in foreground Brush as above. Load `computer-use`. Use Browser for web forms it can open. Do not pass the reference to `xdotool`.
2. Find the window with `cua.listWindows(app)` and check its title and PID. Check with `readlink /proc/PID/exe` that the program is the trusted installation. Stop on any ambiguity.
3. Click the password field with `cua_js` and confirm on a screenshot that this field has the cursor, is empty and is a password field, not a visible text field.
4. Call `cua_js` directly in a foreground turn with **only** these three keys (replace example data):

   ```json
   {"code":"cua.fillFromVault()","vault":"vault://demo/password","target":{"app":"Fixture","pid":123,"window_id":":1/123/0x1e0000d","exe":"/opt/fixture/app"}}
   ```

   It brings the window to the front and types once into the focused field, without submitting. It refuses another program, a visible text field it can recognize, Caps Lock and characters the keyboard layout lacks. Do not retry uncertain delivery. If the result says the field could not be confirmed, submit before taking a screenshot. Verify success separately, and continue with `cua_js`.

## Pass a reference

Only inject into a trusted program or verified destination authorized for this task. A child process receiving a secret can read and forward its real value. Output masking does not isolate malicious commands. Prefer a command-scoped environment variable; arguments may be visible in local process listings. Never print, log, persist or return secrets, even for debugging.

- **Brush:** Brush resolves references in arguments and environment values just before launching an external program. For example, `GH_TOKEN="$(dc-vault get github token)" gh auth status` and `GH_TOKEN=vault://github/token gh auth status` use the same reference. Use plain `get`, not JSON, in command substitution.
- **Other shells:** The `dc-vault` command also works in Bash, Zsh and PowerShell (not WSL), in the foreground. References resolve only through it: `GH_TOKEN=vault://github/token dc-vault run -- gh auth status`. The command must name the entry and field.
- **Other shells:** Use `dcl vault run [--env-file path] -- command ...`. For example, with `GH_TOKEN=vault://github/token` in a reference-only file, run `dcl vault run --env-file refs.env -- gh auth status`. Ordinary `curl` cannot resolve the output of `dcl vault get` by itself.

## Save a newly issued credential

Only save credentials the user authorized. Check the destination first with `dc-vault exists NAME FIELD`. Both paths add one field, never overwrite. For replacements use the `/vault` panel. Confirm only the saved reference, not its value.

- **Brush:** `trusted-producer | dc-vault set NAME FIELD --stdin` in the foreground. Replace the producer with a trusted command that emits only the new value and no secret diagnostics. Never put plaintext in tool input, arguments, variables, `echo`, `printf`, here-docs, `tee`, trace logs or temporary files. No background jobs. This is a Brush builtin, not `dcl vault set`.
- **Browser tool:** On the already bound trusted HTTPS page, verify issuance by a non-secret success indicator. Do not return the token, take a screenshot, request state or dump the DOM. Use the fixed DCL operation `{"code":"browserUse.saveToVault()","description":"Save the new API token","args":{"origin":"https://example.com","selector":"#new-token","name":"site","field":"token"}}`. Replace the example with the exact origin (no path) and a unique CSS selector for the visible new value (read-only text input, read-only textarea or code block). Never use it on a login form. Do not add other script code or options. This is not a standalone dsb method. If saving fails, keep the page open and check field metadata before taking further action; do not regenerate or expose the value.
