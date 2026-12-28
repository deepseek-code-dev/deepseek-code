---
name: session-shell-identity
description: A nested CLI can report its parent's DC_SESSION_ID, or Brush and a child process can disagree on the owning session.
---

## Symptom

Start a CLI with `DC_SESSION_ID=stale-parent`. Its `! echo $DC_SESSION_ID` can disagree with `/copy-session-id`. Listing other sessions and guessing from the title or recency cannot reliably recover the caller's ID.

## Cause

Shell commands inherit process variables, while a single runtime may serve several sessions. In-process Brush builds its own variable table on another thread; the separate Brush process and PTY receive their environment from the command builder instead. A host-side `!` or skill expansion also needs the invoking session's scope.

## Fix

Use the stored caller for `ListSessions` with `scope=current`. Bind the task-local owner before dispatch, export the ID in embedded Brush and on the child command, and discard stale inherited IDs when there is no owner. Do not change the host environment or clear a separate Brush child's explicitly supplied ID.

## Verification

`node scripts/regression.mjs` on Linux ran `current_scope_returns_only_the_caller_and_keeps_peer_search_separate`, all three `brush_shell::worker_env_tests`, `approved_skill_shell_receives_the_invoking_session_id` and `pty_worker::current_session_matches_the_worker_shell_and_pty_after_resume` successfully. They compare the stored session, foreground/background shells, child processes and the resumed worker PTY.
