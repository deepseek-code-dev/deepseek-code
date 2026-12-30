## Pass a reference

Only inject into a trusted program or verified destination authorized for this task. A child process receiving a secret can read and forward its real value. Output masking does not isolate malicious commands. Prefer a command-scoped environment variable; arguments may be visible in local process listings. Never print, log, persist or return secrets, even for debugging.

- **Brush:** Brush resolves references in arguments and environment values just before launching an external program. For example, `GH_TOKEN="$(dc-vault get github token)" gh auth status` and `GH_TOKEN=vault://github/token gh auth status` use the same reference. Use plain `get`, not JSON, in command substitution.
- **SSH:** Use the `SSH` tool, not `sshpass`, `ssh` or `sftp` in a shell. Save the references once, then run commands by name: `{"action":"save","name":"router","host":"192.0.2.1","username":"vault://router/username","password":"vault://router/password"}`. It stores only the references, reads them at each call and shares one login between calls.
- **Other shells:** The `dc-vault` command also works in Bash, Zsh and PowerShell (not WSL), in the foreground. References resolve only through it: `GH_TOKEN=vault://github/token dc-vault run -- gh auth status`. The command must name the entry and field.
- **Other shells:** Use `dcl vault run [--env-file path] -- command ...`. For example, with `GH_TOKEN=vault://github/token` in a reference-only file, run `dcl vault run --env-file refs.env -- gh auth status`. Ordinary `curl` cannot resolve the output of `dcl vault get` by itself.
