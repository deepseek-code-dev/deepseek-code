---
name: Responses encrypted prelude
description: A truncated HTTP or Codex WebSocket stream reports content_started=false but stops on attempt one after encrypted reasoning.
---

## Symptom

The provider sends response.created and a completed reasoning item with only encrypted content. A clean close or incomplete body ends the print turn without retrying.

## Cause

The raw event closed the decoder's replay window, yet Responses conversion emitted nothing. The outer tool loop saw no output to recover. Its separate uncommitted-step recovery could also reopen a Codex request after a tool start.

## Fix

Recognize private reasoning metadata only in the Responses decoder. Keep raw stream consumers conservative. A fresh attempt discards decoder state and uses the existing budget and backoff. Keep started Codex tools and completed Responses calls out of the outer replacement path.

## Verification

`responses_retry_only_undelivered_output_within_budget` exercises main and subagent HTTP and WebSocket streams. `codex_websocket::print_retries` checks real dcl processes against both transports, including text, started and completed tool calls. Both failed on the original encrypted-only disconnect and passed after the fix.
