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
