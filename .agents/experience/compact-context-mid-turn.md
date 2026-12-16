---
name: compact-context-mid-turn
description: CompactContext reported a queued request and waited for another user message instead of continuing the current turn from a summary.
---

## Symptom
The terminal finished the turn with `Compaction queued.`. The first summary request only appeared when the user submitted another prompt.

## Cause
Tool dispatch persisted `keep` for the next turn's admission path. The active tool loop checked only the automatic threshold, so it did not act on the explicit request.

## Fix
Validate the minimum usage and retain `keep` for the current tool batch. After all sibling results are recorded, use the mid-turn compaction path before admitting more input. Include `keep` in the summary instructions, rebuild the active history and continue without writing a next-turn request. Leave the old queue reader available for existing sessions.

## Verification
`cargo test --locked -p deepseek-code-core --test compaction mid_turn_auto_compact::compact_context_` covers Chat, Anthropic and Responses with auto-compaction off, including a sibling Read on Chat, and tests failure and cancellation on Chat. A macOS PTY with a loopback Chat provider showed one boundary, one saved continuation and zero queued requests before the next prompt. The follow-up sent one ordinary request with the summary and continuation.
