---
name: Responses encrypted prelude
description: A truncated HTTP or Codex WebSocket stream reports content_started=false but stops on attempt one after encrypted reasoning.
---

## Symptom

The provider sends response.created and a reasoning item with only encrypted content. A clean close, incomplete body or wrapped 502 websocket_error ends the print turn without retrying. Codex-prefixed metadata can also make the failure report content_started=true.

## Cause

The raw event closed the decoder's replay window, yet Responses conversion emitted nothing. Wrapped errors lost their status when reduced to a nested code, while the socket adapter assumed delivery. The outer tool loop saw no output to recover. Its separate uncommitted-step recovery could also reopen a Codex request after a tool start.

## Fix

Recognize private reasoning and codex.response.metadata only in the Responses decoder. Classify the entire error event before it can count as content. Keep raw stream consumers conservative. A fresh attempt discards decoder state and uses the existing budget and backoff. Encrypted-only reasoning needs no outer replacement. A [Codex reasoning summary](codex-http-summary-disconnect.md) is handled separately by the tool loop. Do not park failed sockets; a second loss on the session endpoint selects HTTP.

## Verification

`responses_retry_only_undelivered_output_within_budget` exercises main and subagent HTTP and WebSocket streams. `codex_websocket::print_retries` checks real dcl processes against both transports, including text, started and completed tool calls. Both failed on the original encrypted-only disconnect and passed after the fix.

`proxy_loss_delivery_matrix` covers wrapped errors, close frames and TCP loss before and after delivery on initial and incremental sends. `proxy_loss_exhaustion_and_session_http_fallback` checks exhaustion and session isolation; `print_proxy_loss_retries_only_before_delivery` checks the real print path.
