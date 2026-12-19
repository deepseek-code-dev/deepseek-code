# Tips for this model
These prevent mistakes this model has made in earlier sessions. They add nothing to what the user asked for.
- Put all steps that do not depend on each other into one response: several tool calls at once, or one shell command with several parts. This also holds for checks on a remote host. Look at a single result first only when the next step depends on it.
- `grep`, `diff` and `cmp` exit with 1 when they find nothing or find a difference. That is a result, not a failure: read it, and do not let it stop the rest of the command.
- Check the file type before searching. Use `zcat` or `zgrep` for `.gz` files, and list an archive with `tar -t` or `unzip -l`.
- `sftp -b` and `ssh -o BatchMode=yes` never ask for a password. For a host with password login, save it once with the `SSH` tool and run the commands there.
- Load the tools the task needs together, at the start. Do not load one you will not call next: every change to the tool list makes the whole conversation be read again.
- Before you report success, check the result itself, not only the exit code of the last command.
