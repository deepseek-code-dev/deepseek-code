---
name: responses-first-event-fallback-timing
description: Diagnose five-second delays with zero model retries by checking WebSocket sends and the proxy's first_event_timeout before HTTP success.
---

## Symptom

Responses calls finish with HTTP 200, a high cache hit rate and zero retries, yet some have an extra delay before the HTTP request starts: five seconds with the former deadlines, or approximately 30 seconds with the current 30-second proxy and 30.5-second DCL budgets. The final transport alone makes them look like ordinary HTTP calls.

## Cause

A proxy can decline a WebSocket before the first accepted Responses event. `codex_websocket::open` handles `websocket_not_supported` and forwards the fallback ID on the HTTP request within the same attempt. The proxy records the completed HTTP exchange with `fallbackReason=first_event_timeout`. Neither the model retry counter nor the final transport counts both sends.

## Fix

For diagnosis, join completed main `*.meta.json` records to `deepseek_code_model_requests.id` by `model_request_id`. Inspect `sends` rather than `transport` alone. Match the local proxy record by session, time and usage. Check its fallback reason and compare the proxy HTTP start timestamp with `started_at_ms` on the same host. Do not subtract first-byte time from first-token time to estimate the wait: a WebSocket can return metadata before any model tokens. Do not count a declined send as a second completed generation.

## Verification

In a two-turn recording, 29 main requests matched the proxy on input, cached, output and reasoning tokens, each with one completed response and no model retries. Six had WebSocket then HTTP in `sends`, all six with `first_event_timeout`. The HTTP start gaps were 5,098–5,228 ms (30,880 ms total), versus a median of 15 ms for the other 23 calls. The 14 successful incremental requests matched the exact suffix after the preceding input and response output.
