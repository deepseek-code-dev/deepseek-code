---
name: node-toolscript-foreground-ownership
description: A nested Node timeout must not promote a child to a managed shell task in a UUID turn.
---

## Symptom

Rejecting `Node(run_in_background:true)` alone still leaves a second way for the process to outlive its calling ToolScript: foreground timeout in a managed turn.

## Cause

`background_shell::run_foreground` treats the wait limit as a promotion deadline when its task-local context contains a session UUID. A ToolScript worker without that context, or a fixture with a non-UUID id, cannot exercise this path.

## Fix

Keep normal nested loading, policy, approval and hook handling. Mask the managed shell context with `background_shell::scope(None, body)` only while running the admitted nested Node body. Direct Node calls still use the session's task manager.

## Verification

On Linux, `cargo test --locked -p deepseek-code-core --lib -- toolscript_bridge_tests::node:: replacement_keeps_the_previous_source --test-threads=1 --nocapture` passed 5 tests. The managed-turn test starts a real Node child and grandchild under a UUID, checks PID and start time after timeout and parent cancellation, and checks removal of the temporary entry with no shell task. The separate `environment` test `node_tool_background_tasks_and_ephemeral_lifetime` passed for top-level promotion and cancellation.
