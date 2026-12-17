---
name: Codex HTTP disconnect after a reasoning summary
description: Distinguish a Codex reasoning-only disconnect from a partial answer or a tool start when recovering HTTP and WebSocket streams.
---

## Symptom

The stream ends with `unexpected EOF during chunk size line`, `content_started=true` and `retries=0`. The only saved block is `thinking`.

## Cause

In the verified incident a local proxy restart coincided with the open response breaking. HTTP 200 only confirmed the response had started. Unlike [encrypted-only reasoning](responses-encrypted-prelude.md), `response.reasoning_summary_text.delta` had reached the engine. `stream_retry` won't replay delivered content. The OpenAI tool loop also excluded `openai-codex-responses` from its separate replacement path even over HTTP; the recorded wire format `openai-responses` alone does not identify this policy.

## Fix

Keep raw transport replay conservative. In `continue_openai`, hold the initial Codex summary while the step can be replaced. On a transient body disconnect or timeout, discard that summary and replace the step once with only the remaining connection attempts. After text, send the saved prefix with the existing continuation instruction instead of replaying the input. A tool start, argument fragment or complete call blocks both new paths. Preserve the typed WebSocket reset so it is distinguishable from a malformed frame or a provider error. When automatic recovery is unavailable, `/continue` asks for a new turn using saved progress.

## Verification

The failed attempt had a limit of eight, one POST, a summary and no text, tool or completion event. The proxy resumed listening about two seconds later. On macOS, omitting the HTTP zero chunk after a summary reproduced the original single POST and `stream_error` before the change.

`codex_websocket::print_retries_reasoning_continues_codex_text_and_protects_tools` then passed with HTTP and WebSocket disconnects, and `codex_summary_replacement_uses_only_remaining_connection_attempts` verified limits of one through three sends. Both passed with the debug and installed release binaries. An isolated terminal test verified two identical main POSTs, one displayed and stored answer, no abandoned thinking in the assistant message and a successful `/exit`. The live task was not resubmitted.
