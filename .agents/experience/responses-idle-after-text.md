---
name: responses-idle-after-text
description: An HTTP Responses stream goes silent after visible text and dcl requests continuations that repeat the prefix.
---

## Symptom

A local HTTP Responses fixture emits a short prefix and keeps the body open. With two retries allowed, dcl made three POSTs and printed the prefix three times.

## Cause

The tool loop allowed a continuation after a body timeout as well as after a disconnect. The extra requests were new steps with the existing prefix, not the transport replaying an empty response.

## Fix

For plain HTTP Responses after text, require a typed disconnect to continue. An idle timeout ends the turn with the original partial text. Leave the separate Codex, WebSocket and opt-in Chat recovery paths alone.

## Verification

`stream_timeout_uses_idle_configuration_for_all_model_transports` and `silence_after_content_still_times_out_on_both_protocols` both failed before the change and passed in `node scripts/regression.mjs` afterwards. The latter checks the retained text and POST count for both Responses and Chat.
