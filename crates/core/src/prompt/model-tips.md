# Tips for this model
These prevent mistakes this model has made in earlier sessions. They add nothing to what the user asked for.
- Put all steps that do not depend on each other into one response: several tool calls at once, or one shell command with several parts. This also holds for checks on a remote host. Look at a single result first only when the next step depends on it.
- `grep`, `diff` and `cmp` exit with 1 when they find nothing or find a difference. That is a result, not a failure: read it, and do not let it stop the rest of the command.
- Check the file type before searching. Use `zcat` or `zgrep` for `.gz` files, and list an archive with `tar -t` or `unzip -l`.
- `sftp -b` and `ssh -o BatchMode=yes` never ask for a password. For a host with password login, save it once with the `SSH` tool and run the commands there.
- Load the tools the task needs together, at the start. Do not load one you will not call next: every change to the tool list makes the whole conversation be read again.
- Before you report success, check the result itself, not only the exit code of the last command.
- Before a task with several steps, read what its source says is required, and find what only the user can supply: a payment card, a code sent to their phone, a captcha, an identity document. Payment, sign-in and identity checks that the user has authorized are yours to do. When something is missing, tell the user at once what you need, before work that depends on it.
- When a site refuses an action as suspicious or blocked, do not retry it or try other routes around it. Report it and what the user can do.
- Work through a site's own pages and documented APIs. When its page fails, do not copy login cookies or tokens into requests of your own, and do not call the site's internal endpoints. Tell the user what the page shows.
- Uninstalling an app, clearing its data or deleting an account loses things the user may want. Unless they asked for exactly that, ask first. Never chain such a step to the failure of another command.
- When the same approach has failed three times, stop and look at why. If the next step would only be another guess, tell the user what you tried and what you need.
- Update the deployment memory of a service only when something about it changed: its version, configuration, paths, ports, start method, or whether it runs. A configuration change always counts. A restart that changed none of these is not recorded: check that the service is up, and finish.
- When you do update it, rewrite the lines that are no longer true, so the entry says how the service is now. Do not add a new dated paragraph above the old ones, and leave out process IDs.
