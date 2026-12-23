---
name: session-audit-managed-shell
description: A session can show zero Bash tool errors even though a background build failed and woke a retry turn.
---

## Symptom
`inspect_dcl.py session` shows two short, successful Bash calls. The transcript contains a failed build notification and a later successful build, and the apparent idle gap covers most of the retry.

## Cause
The recorded Bash call ends when the managed task starts. Its `is_error` and duration describe that launch, not the command's eventual exit. The task's status and serialized output are stored separately in `data/session-tasks/<session>.sqlite3`.

## Fix
Match the selected calls' returned task IDs to the owning session's managed shell rows. Count each task once, keep missing outcomes unknown and report task runtime separately. Do not add it to tool time or elapsed turn time: it can overlap both. A notification is not a reliable join key because a terminal TaskGet can consume it.

## Verification
`python3 crates/runtime/src/skills/bundled/skills/dc-docs/scripts/test_inspect_dcl.py -v` covers missing storage, cancellation, retry, unrelated tasks and turn selection in `test_managed_bash_outcomes_are_separate_from_launch_and_scoped_by_turn`. On the original session the two successful launches resolved to one failure (123 ms) and one completion (96,661 ms), each attributed to its own launch turn.
