---
name: dc-vault
description: Find and use DeepSeek Code vault references for authorized API keys, tokens, passwords and browser sign-ins without asking for plaintext secrets.
---

## Look up a reference

In the Bash tool's default Brush shell, use the `dc-vault` builtin. Each command supports `--json`.

- `dc-vault list [name]` lists credential metadata. Narrow the lookup when you know the name.
- `dc-vault exists NAME [FIELD]` checks a credential or field.
- `dc-vault get NAME FIELD` returns only `vault://name/field`, never the secret.
- `dc-vault status` checks the vault; `dc-vault audit [name]` inspects access history.

Run the lookup as a standalone foreground Brush command, e.g. `dc-vault list cloudflare --json`. Check its result before proceeding. Locked or unavailable does not mean missing: ask the user to unlock `/vault` in this terminal, then retry the lookup. If missing, ask the user to enter the credential locally in `/vault`, never in chat. Respect denials; do not search files or environment variables for a fallback.

## Pass a reference

Only inject into a trusted program or verified destination authorized for this task. A child process receiving a secret can read and forward its real value. Output masking does not isolate malicious commands. Prefer a command-scoped environment variable; arguments may be visible in local process listings. Never print, log, persist or return secrets, even for debugging.

- **Brush:** Brush resolves references in arguments and environment values just before launching an external program. For example, `GH_TOKEN="$(dc-vault get github token)" gh auth status` and `GH_TOKEN=vault://github/token gh auth status` use the same reference. Use plain `get`, not JSON, in command substitution.
- **Other shells:** Use `dcl vault run [--env-file path] -- command ...`. For example, with `GH_TOKEN=vault://github/token` in a reference-only file, run `dcl vault run --env-file refs.env -- gh auth status`. Ordinary `curl` cannot resolve the output of `dcl vault get` by itself.
- **Browser:** For an authorized login, check whether already signed in and verify the expected HTTPS origin and fields. If enabled `username` and `password` fields exist, use them before asking for manual sign-in. Provide a short `description` and pass references only in `args`, e.g. `{"username":"vault://site/username","password":"vault://site/password"}`. Recheck the origin in the script before filling with `browserUse.args.username` and `browserUse.args.password`. Never put secrets in the description or code, or log, capture or return resolved arguments. Vault calls return status only. Verify sign-in separately using a non-secret indicator; request human input for MFA or CAPTCHA if required. With the `dsb` CLI use `--arg password=vault://site/password`.
