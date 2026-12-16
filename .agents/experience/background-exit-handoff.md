---
name: background-exit-handoff
description: A final /background notice can appear twice or vanish from a real terminal even though stderr contains it.
---

## Symptom
The saved-session command is followed by another resume hint, or a standalone exit notice is absent when the shell returns.

## Cause
An ordinary REPL exit prints its own hint for nonempty history. A submitted slash command also leaves an editor handoff whose later cleanup clears the terminal from its saved row down.

## Fix
Carry the saved-session result to teardown, release the editor handoff before restoring the terminal, and print this result instead of the generic hint. Keep the normal exit and observer shutdown paths intact.

## Verification
In tmux at 60, 80 and 160 columns run `/fork`, a prompted background task and `/background`. Check the final displayed pane, not only raw output. The shell follows one saved-session result and the complete resume UUID. Also tested a non-default path containing a space and apostrophe with a run-only key and Full Access.
