---
name: brush-read-process-substitution
description: Linux default Bash hangs in a while-read loop fed by a process substitution, although the same script finishes under system Bash.
---

## Symptom

`echo before; while read -r v; do :; done < <(printf '1\n'); echo after` prints only `before`. A managed foreground call can be promoted to the background without making progress.

## Cause

brush-core 0.6 queues the substitution as a subshell task. The native `read` builtin in brush-builtins 0.3 synchronously reads its pipe on the same interpreter thread. The writer cannot run; conversely, a builtin writer can block the thread on a full pipe. Moving just the writer to another scheduler let the loop finish, but stopping a blocked read could still run the consumer's next statement.

## Fix

Keep the interpreter available for scheduling and cancellation. On Linux run the original pipe `read` on the blocking pool with the parent shell state, and give spawned subshells blocking-capable execution with their task lifetime still tied to the runtime. Do not convert the loop into a pipeline or switch shells.

## Verification

The baseline bounded `read_loop_consumes_process_substitution_in_parent_shell` read zero rows. The fixed core `process_substitution` cases cover both rows, parent variable state, partial-line EOF, a nested large write, and stopping the producer and consumer. On Debian, `worker_sessions session_worker::brush_exec` with `CLAUDE_SESSION_WORKER_TEST_EXE` set to the release candidate verified a default Bash call with `dpkg --compare-versions` returned `before\nafter 2\n`, exit 0, without promotion.
