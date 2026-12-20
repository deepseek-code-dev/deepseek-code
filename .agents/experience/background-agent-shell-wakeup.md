---
name: background-agent-shell-wakeup
description: A background Agent reports completion after an interim reply, leaving managed Bash tasks cancelled with empty logs and no notification turn.
---

## Symptom

The child job exits successfully while its managed shells are still running. Their owner PID matches the child, and both task rows switch to cancelled just after the child's only turn finishes. The parent receives the interim reply as the final report.

## Cause

A supervised Agent runs a one-shot CLI. Its own job remains active across turns. The occupancy check treated that job as another frontend, so the one-shot wait loop returned before collecting shell completions. The same check guards notification wake-up and queued input dispatch.

## Fix

Exclude only the current non-foreground child job when the PID, validated session control directory and job ID match and the parent is a different session. Still check the execution lease. Reuse the managed-work loop and watch supervisor cancellation while idle; detached processes do not count as managed work.

## Verification

On Linux, `cargo test --locked -p deepseek-code-cli --test worker_sessions -- background_wakeup:: session_worker::brush_exec:: session_worker::turns_submitted_right_after_completion_are_admitted --test-threads=1` passed 15 tests. The new local-model fixture holds two commands until the real child emits its first result. Before the fix the parent received only `SHELLS_STARTED`; after it, each command wrote its log, the child received each task ID once, and the parent received only the final report. Cancelling the waiting child exited cooperatively without a notification turn.
