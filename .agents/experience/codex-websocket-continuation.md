---
name: Codex WebSocket expiry during a response
description: Recover an expired socket or missing previous response without replaying delivered output or charging a proxy loss.
---

## Symptom

A long-running turn stops as a permanent invalid request after metadata, response creation and private reasoning, or after the first visible delta.

## Cause

`websocket_connection_limit_reached` and `previous_response_not_found` describe the connection, not invalid user input. The socket opener stopped looking for these codes before the decoder considered content delivered. The generic error type and HTTP 400 then hid the actual code. An idle timeout alone cannot retire a busy socket.

## Fix

Use the decoder's private-event boundary when buffering the prelude. Before delivery discard that prelude and send full input on a fresh socket once in the same attempt. Give the two codes precedence over status and type, separate from proxy loss accounting. After delivery continue from visible text with a new step and no uncommitted calls; never replay the same step. Check absolute socket age on checkout, independently of idle time.

## Verification

Run core `--lib codex_websocket` (especially `proxy_loss_delivery_matrix`, `planned_resets_do_not_contribute_to_http_fallback` and `connection_age_rotates_even_when_the_socket_stays_active`) and `--lib performance`. CLI `--test diagnostics print_continues_after_incremental_connection_expiry_without_replaying_output` checks real process output and the next request on the wire.
