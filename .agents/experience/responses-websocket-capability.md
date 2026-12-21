---
name: Responses first-event fallback
description: A successful upgrade or a rate-limit frame does not prove that this endpoint accepts this model over WebSocket.
---

## Symptom

A Responses proxy can accept a socket, then decline a specific model, send only telemetry or close before a turn begins. A client that counts the upgrade as support stalls or exposes the proxy's decline.

## Cause

The model travels in `response.create`, not in the GET. The connection, the endpoint/model capability and the delivery boundary are three different things. A continuation frame also lacks the history an HTTP server needs.

## Fix

Keep the socket session-local. Share only a bounded, expiring hint for the endpoint and model. Release a cold probe on a real Responses event, not on 101 or telemetry. Bound the upgrade and first event with one 30.5-second deadline when paired with the proxy's 30-second deadline, allowing the proxy to decline first. On an early decline, use the original full POST in the same request attempt; never use the delta or replay delivered output. Keep authentication, quota and model failures as API errors.

## Verification

`cargo test --locked -p deepseek-code-core --lib codex_websocket:: -- --nocapture` exercises real loopback sockets. Check the single GET for concurrent refusals, silence despite telemetry, a decline on a delta, the full fallback POST and the new full socket request after expiry. All 26 loopback tests passed with the 30.5-second budget; the silence-with-telemetry case fell back after 30.527 seconds. HTTP-only fixtures that count TCP accepts must select `DEEPSEEK_CODE_RESPONSES_TRANSPORT=http` explicitly.
