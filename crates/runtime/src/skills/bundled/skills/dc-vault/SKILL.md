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
   if (!(await page.url()).startsWith("https://example.com/")) throw Error("wrong site");
   await page.locator("#username").fill(browserUse.args.username);
   await page.locator("#password").fill(browserUse.args.password);
   await page.locator("button[type=submit]").click();
   ```

   `page.url()` is asynchronous. Keep the slash after the host and check again after navigation. Fill every field that is usable now in one script. A trailing `:visible` filters hidden elements, not covered ones. When a dialog is open, search inside it: the page behind it often has a button with the same name.

   When the password comes after the account, still pass both references and write one script that stops if the site asks for a code instead:

   ```js
   const checkOrigin = async () => {
     if (!(await page.url()).startsWith("https://example.com/")) throw Error("wrong site");
   };
   await checkOrigin();
   await page.locator("input[autocomplete~=username]:visible").fill(browserUse.args.username);
   await page.getByRole("button", {name: "Continue", exact: true}).click();
   const {matched} = await page.waitForAny([
     {type: "human-verification"}, {type: "error"}, {type: "verification-code"}, {type: "password"}
   ], {timeout: 15000});
   if (matched === "password") {
     await checkOrigin();
     const box = page.locator("[role=dialog]:visible");
     await box.locator("input[type=password]:visible").fill(browserUse.args.password);
     await box.getByRole("button", {name: "Continue", exact: true}).click();
   }
   ```

   Use a short non-secret `description`. The runtime resolves the references; do not log, capture or return the arguments, form values or page state.
   Sign in through the Browser tool, not a shell command: in a shell such as `U=vault://site/username some-command --arg "email=$U"` the shell expands `$U` before `dc-vault` sets it, so the form receives an empty value. To keep the sign-in for later, pass `profile: "NAME"` in the Browser call (next to `code`, never inside it); a profile with extensions refuses Vault values until the user trusts them (`VAULT_EXTENSIONS`). Before submitting, `browserUse.signInState()` tells which step the page asks for, in fixed words.
4. Read the result. A Vault call returns only the status, a fixed `Sign-in state:` line and, on failure, the failed step when available. For `browser_rejected`, stop. Ask the user to sign in manually in a supported regular browser without remote debugging. Do not retry credentials or change security settings. Otherwise act on the state; do not look at the same page again unless it leaves the next step open. Fix the failed line instead of probing the arguments. Do not retry an uncertain submission. At the end, confirm the signed-in account with a non-secret indicator.
5. Handle a verification code yourself where you can:
   - **By email:** if the user let you use that mailbox, or it is already signed in in this browser, get the code there. Do not switch to another method such as a password while the site waits for an emailed code: that can trigger a further check you cannot pass. Open the mailbox with `browserUse.newTab(url)` so the sign-in page stays as it is (`browserUse.targets()` and `browserUse.attach({targetId})` go back to it), open the newest message, check that the sender, the site and the time match this attempt, then enter the code or click the link. If it has expired, request one new message.
   - **By text message, authenticator app or security key:** ask the user once. For a code, ask them to send it here in the chat.
   - **A code the user sends you is meant to be used.** A one-time code is not a stored password: enter it at once in the waiting page through `args`. Do not ask them to type it themselves, send it again or save it in the Vault.
   - A code field often submits itself after the last digit. Fill it, wait, and press Enter only if the field is still there.

   Otherwise ask the user only for a CAPTCHA or a confirmed login failure. An empty form is not a reason to ask.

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
2. Check with `readlink /proc/PID/exe` that the program is the trusted installation. In one `cua_js` call use `cua.listWindows(app)` to verify title and PID, bind the window, focus the password field if needed and confirm it is empty, masked and focused using AX or a pre-fill screenshot. Stop on ambiguity.
3. When the user requested sign-in and the password field is focused, prefer `submit:true`. Call `cua_js` directly in a foreground turn with only these keys (replace example data):

   ```json
   {"code":"cua.fillFromVault()","vault":"vault://demo/password","submit":true,"target":{"app":"Fixture","pid":123,"window_id":":77/123/0x1e0000d","exe":"/opt/fixture/app"}}
   ```

   Omit `submit` for fill only (default). The host types once and, if requested, presses Enter once only after rechecking the same program, window and focused password field. An unconfirmed field may be filled but not submitted. It refuses another program, a recognized visible text field, Caps Lock and unsupported characters. Check both outcomes. Never replay uncertain input or capture a screenshot while a password may be visible. Verify sign-in separately. Submission is unsupported on macOS.

## Pass a reference

Only inject into a trusted program or verified destination authorized for this task. A child process receiving a secret can read and forward its real value. Output masking does not isolate malicious commands. Prefer a command-scoped environment variable; arguments may be visible in local process listings. Never print, log, persist or return secrets, even for debugging.

- **Brush:** Brush resolves references in arguments and environment values just before launching an external program. For example, `GH_TOKEN="$(dc-vault get github token)" gh auth status` and `GH_TOKEN=vault://github/token gh auth status` use the same reference. Use plain `get`, not JSON, in command substitution.
- **SSH:** Use the `SSH` tool, not `sshpass`, `ssh` or `sftp` in a shell. Save the references once, then run commands by name: `{"action":"save","name":"router","host":"192.0.2.1","username":"vault://router/username","password":"vault://router/password"}`. It stores only the references, reads them at each call and shares one login between calls.
- **Other shells:** The `dc-vault` command also works in Bash, Zsh and PowerShell (not WSL), in the foreground. References resolve only through it: `GH_TOKEN=vault://github/token dc-vault run -- gh auth status`. The command must name the entry and field.
- **Other shells:** Use `dcl vault run [--env-file path] -- command ...`. For example, with `GH_TOKEN=vault://github/token` in a reference-only file, run `dcl vault run --env-file refs.env -- gh auth status`. Ordinary `curl` cannot resolve the output of `dcl vault get` by itself.

## Create a password for the user

When a task needs a new password, such as one for an encrypted archive, do not generate it with `openssl` or print it: command output and replies stay in the session history.

1. In foreground Brush run `dc-vault generate NAME FIELD`, optionally with `--length N` (12 to 128, default 24). It saves a random password in a new field and prints only `vault://NAME/FIELD`. If the Vault is locked, ask the user to unlock `/vault`, then retry.
2. Pass the reference inside the argument or variable that needs it, for example `7z a -t7z -mhe=on -pvault://NAME/FIELD out.7z file`. Check the result the same way, for example `7z t -pvault://NAME/FIELD out.7z`. Run commands that use the reference in the foreground.
3. Tell the user that the password is in the Vault under that name, and that `/vault`, the entry and `C` copy it. If the file is shared by link, say to send the password another way than the link.

Only when the user does not want to use the Vault, show the password in your reply and say that it stays in the session history.

## Save a newly issued credential

Only save credentials the user authorized. Check the destination first with `dc-vault exists NAME FIELD`. Both paths add one field, never overwrite. For replacements use the `/vault` panel. Confirm only the saved reference, not its value.

- **Brush:** `trusted-producer | dc-vault set NAME FIELD --stdin` in the foreground. Replace the producer with a trusted command that emits only the new value and no secret diagnostics. Never put plaintext in tool input, arguments, variables, `echo`, `printf`, here-docs, `tee`, trace logs or temporary files. No background jobs. This is a Brush builtin, not `dcl vault set`.
- **Browser tool:** On the already bound trusted HTTPS page, verify issuance by a non-secret success indicator. Do not return the token, take a screenshot, request state or dump the DOM. Use the fixed DCL operation `{"code":"browserUse.saveToVault()","description":"Save the new API token","args":{"origin":"https://example.com","selector":"#new-token","name":"site","field":"token"}}`. Replace the example with the exact origin (no path) and a unique CSS selector for the visible new value (read-only text input, read-only textarea, code block, or a plain element that contains only the value). Reveal a masked value (`****`) on the page first; a masked one is refused. Never use it on a login form. Do not add other script code or options. It is not available in the standalone browser-use command. If saving fails, the error names the check that refused it (origin, selector, hidden, masked, editable or extra text). Keep the page open and check field metadata before taking further action; do not regenerate or expose the value.
