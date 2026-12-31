---
name: responses-pending-function-disconnect
description: A Responses or Codex turn stops after a broken connection during local function arguments, before a call can be dispatched.
---

## Symptom

A local function starts, one argument fragment arrives, then the HTTP body breaks or a proxy reports an upstream disconnect. The turn fails after one POST despite remaining attempts. The tool never ran.

## Cause

The Responses decoder used one content-start marker for both an unfinished local function and a hosted operation. The tool loop could not distinguish a replaceable request from one that might already have side effects.

## Fix

Keep the start marker for the transport. Separately mark a pending local function in the normalized stream. Once arguments finish, a complete call appears or a hosted tool starts, later deltas cannot reopen the window. Responses and Codex, over HTTP or WebSocket, may replace a pending function on a transient disconnect before text, once within the remaining budget. After text, Codex and WebSocket continue from the delivered text; plain HTTP stops. Do not extend this to idle timeouts, finished arguments or hosted tools.

If the turn still fails, an active goal retries it after a delay. A terminal that runs its own turns (unlocked Vault) arms a key watcher for that delay; without one the goal pauses.

## Verification

`node scripts/regression.mjs` passed `responses_pending_function_cannot_override_a_protected_tool`, `uncommitted_tool_call_disconnect_recovers_automatically` and `responses_disconnect_protects_completed_calls_hosted_tools_and_text`. The integration fixture checks both a dropped TCP body and a proxy error, one replacement notice, no tool execution, and one POST when visible text or protected calls intervene. The Codex HTTP and WebSocket tool protection test also passed. `print_proxy_loss_recovers_like_a_disconnect_and_protects_tools` and `print_retries_reasoning_continues_codex_text_and_protects_tools` cover Codex and WebSocket.
