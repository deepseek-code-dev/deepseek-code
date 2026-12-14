---
name: prompt-suggestion-wire-prefix
description: A prompt suggestion loses the fixed user/assistant pair even though the main Responses WebSocket correctly continues by delta.
---

## Symptom

Removing the final reply and suggestion instruction from a suggestion POST leaves a request two messages shorter than the main request. The last tool result and tool definitions can still be present.

## Cause

`SuggestionCapture::record` recognized the fixed user/assistant pair and drained it. The capture already received the full provider body before WebSocket delta encoding; the transport had not lost history.

## Fix

Validate the expected prefix without removing it. Reject a body carrying `previous_response_id` rather than treating a continuation as a standalone template. Append the actual last reply and the suggestion instruction to the captured logical request; do not reconstruct it from session history.

## Verification

`cargo test --locked -p deepseek-code-cli --test sessions_misc sdk::prompt_suggestion` compares the raw Chat, Anthropic and Responses HTTP bodies after removing only the two additions. `http_suggestion_keeps_full_input_after_two_websocket_deltas` independently reconstructs the last logical input from the first frame, the two server outputs and their wire deltas, then compares it to the standalone suggestion POST. A local mock proves request equality, not provider cache hits.
