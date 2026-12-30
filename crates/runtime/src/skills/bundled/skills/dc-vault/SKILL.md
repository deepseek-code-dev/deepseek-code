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

If `vault_state` is `VAULT_LOCKED`, keep the page open and ask for `/vault` followed by a new local message. `VAULT_NOT_CONFIGURED` means setup is needed, not an unlock. `VAULT_UNAUTHORIZED_CONTEXT` does not diagnose a lock; never ask for another unlock based on it. After a new direct user message recheck access; do not replay previous actions.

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

   Use a short non-secret `description`. The runtime resolves the references; do not log, capture or return the arguments, form values or page state.
   Sign in through the Browser tool, not a shell command: in a shell such as `U=vault://site/username some-command --arg "email=$U"` the shell expands `$U` before `dc-vault` sets it, so the form receives an empty value. To keep the sign-in for later, pass `profile: "NAME"` in the Browser call (next to `code`, never inside it); a profile with extensions refuses Vault values until the user trusts them (`VAULT_EXTENSIONS`). Before submitting, `browserUse.signInState()` tells which step the page asks for, in fixed words.
4. Read the result. A Vault call returns only the status, a fixed `Sign-in state:` line and, on failure, the failed step when available. For `browser_rejected`, stop. Ask the user to sign in manually in a supported regular browser without remote debugging. Do not retry credentials or change security settings. Otherwise act on the state; do not look at the same page again unless it leaves the next step open. Fix the failed line instead of probing the arguments. Do not retry an uncertain submission. At the end, confirm the signed-in account with a non-secret indicator.
5. Never solve a CAPTCHA. For phone approval, security key or personal verification, have the user finish in the browser and send a new message to continue. Never request codes in chat. For a single focused HTTPS code field the local CLI also offers `/otp` alone between turns. Do not retry a submission whose outcome is unknown.

## Read only for the current operation

- [Multi-step sign-in and verification codes](references/sign-in.md). Use only authorized mailboxes; never expose codes or login links.
- [Native password fields on macOS or Linux X11](references/native.md). Check the trusted application and focused field first.
- [Pass a reference to a trusted command](references/shell.md). Never print secrets.
- [Create a password or save a newly issued credential](references/create-and-save.md). Read before generation or saving. Use only the fixed save operation `browserUse.saveToVault()` on a verified HTTPS page or a trusted foreground producer. Never overwrite an existing field.
