---
name: brush-subprocess-cwd
description: A foreground cd succeeds but a subsequent CLI call starts at the workspace root when Brush runs as a subprocess.
---

## Symptom
The in-process Brush directory tests pass, but a real CLI session cannot read a relative file after a successful `cd`.

## Cause
Sandboxed Brush launches a separate process. The external shell capture filter excluded Brush, so the parent never received the final directory.

## Fix
Pass the per-call capture path to the Brush role and report its working directory on normal completion. Do not append shell commands that would overwrite the no-match status. Explicit one-off `cwd` calls do not receive a capture path.

## Verification
`cargo test --locked -p deepseek-code-cli --test sessions_misc responses_scoped_bash_and_turn_writes` failed before the fix and passed after it: `cd frontend`, a backend-only lookup, then an unscoped lookup returning `frontend`.
