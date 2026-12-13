---
name: astra-foreign-reasoning-content
description: Diagnose input[N].content array_above_max_length when switching from DeepSeek Responses to Astra with WebSocket history.
---

## Symptom
The first full Responses request after switching from OpenCode Go DeepSeek to `gpt-6.3-astra` returns 400. The upstream error identifies `input[N].content`, maximum length zero, on a `reasoning` item, not on a chat message.

## Cause
In the affected session, DeepSeek HTTP replies supplied `summary` only. WebSocket replies also supplied identical text in `content` as `reasoning_text`. The cross-model `plaintext_only` projection removed IDs and opaque state but kept both arrays. The proxy forwarded the input unchanged. Removing foreign IDs alone cannot address this error.

## Fix
In the shared Responses input builder, restrict foreign plaintext reasoning to `summary` for OpenAI-family targets. Omit items without usable summaries rather than relabeling raw text. Apply this only when foreign plaintext is allowed, leaving other models, same-issuer items, canonical compact windows and stored output intact.

## Verification
Compare `requestBody.input` and `upstreamRequestBody.input` in the proxy record, then match each reasoning item's summary and content against earlier upstream `response.completed` items. In the failing request, 6 summary-only items matched HTTP output and 55 duplicate-content items matched WebSocket output, starting at input index 25.

`cargo test --locked -p deepseek-code-cli --test diagnostics codex_websocket::switching_to_astra_and_back_preserves_websocket_reasoning_at_its_source` passed against a local WebSocket server. Three CLI processes shared a session: Astra received just the summary, switching back restored the original DeepSeek item, and both requests retained the paired tool result. Core `--test compaction responses_cross_turn_reasoning::` also passed with a local HTTP endpoint.

Resuming the affected session with the installed Linux release and the same Astra model and effort returned 200 and `response.completed` on the first attempt. All 61 reasoning summaries matched the failed request in order; the number of reasoning items with nonempty `content` dropped from 55 to zero. Client and upstream inputs matched on both attempts.
