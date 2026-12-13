---
name: embedded-brush-taskstop-descendants
description: Linux TaskStop reports cancelled for in-process brush while grandchildren keep running, even after their launcher exits.
---

## Symptom

The managed shell becomes `cancelled`, yet an ordinary foreground launcher’s child and grandchild continue running. A second background task shares the host, so signalling the host group would also terminate unrelated work.

## Cause

Embedded brush runs on a thread, not in a shell process. The old Linux job tracked direct PIDs only. Stopping those processes neither reached their descendants nor stopped the interpreter from executing later statements. The supervisor published cancellation immediately.

## Fix

Create a private process group for each managed external launch before exec. Bind its identity while the leader is still owned: the Linux pipe owner retains the kernel group reference even after reaping, so a reused numeric PGID cannot redirect the termination signal. Serialize spawn and stop, stop the script as well as the groups, and wait for the background runtime to acknowledge cancellation. Do not include standalone or detached commands or the persistent adb client. Descendants that deliberately leave their group are outside this mechanism.

## Verification

On Linux, `task_stop_only_stops_the_selected_embedded_brush_tree` failed before the fix: the target's second level continued after cancellation. It passed with the fix, along with `task_stop_handles_reaped_brush_leader_and_pipeline_continuation` and `early_brush_stop_skips_builtin_redirection_and_rejects_spawn` in the core library tests. The CLI `terminal_pty` test `worker_owns_pipe_input_across_turns_and_stops_the_exact_tree` and the `worker_sessions` filter `session_worker::brush_exec` also passed.
