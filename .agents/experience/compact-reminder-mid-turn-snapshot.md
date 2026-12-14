---
name: compact-reminder-mid-turn-snapshot
description: Diagnose missing CompactContext reminders when a long tool loop crosses the reminder and auto-compact thresholds within one turn.
---

## Symptom

The model has CompactContext available but reaches mid-turn auto-compaction without a reminder. Searching the request recordings for the reminder text can still report many matches.

## Cause

The CLI seeded `context_usage` when preparing the turn. Only `message_additions` checked it when rendering history, whereas ordinary tool iterations appended to the live window. `record_request_usage` updated separate counters used by `maybe_compact_mid_turn`. Automatic compaction does not require prior reminders. A Grep result containing the Rust format string can replay in every subsequent full request snapshot.

## Fix

Refresh the host-enabled usage snapshot from reported input including cache before tool dispatch. For continuations, use the same input plus estimated message growth as auto-compaction, even when auto-compaction is disabled. Append the reminder at the live user tail of each eligible main request, not during history rendering. Keep earlier reminders in the live prefix but out of durable replay and summary inputs.

For diagnosis, match a numeric `Estimated context-window usage is now N%` in a host-supplied user block, not a tool definition or `function_call_output`. Join main requests to reported input by `model_request_id` and group by execution turn. Compare the last main input plus growth against the auto threshold, not the compact POST's own input count.

## Verification

Through the second native cut in a 258,000-token session, the recorded requests and both sides of the local proxy showed zero real reminders in 62 main requests. Twenty main inputs were between 60% inclusive and 80% exclusive. All template matches came from a single Grep result. The first cut followed 211,755 reported tokens; the second followed 202,801 plus 11,636 bytes of new tool results, sufficient at roughly three bytes per token to cross 206,400.

`cargo test --locked -p deepseek-code-core --test compaction mid_turn_auto_compact::compact_context_repeats_at_the_live_tail_until_requested_or_automatic_cut -- --exact --test-threads=1` failed before the fix (tail role `tool` instead of `user`) and passed after it. The local Chat, Anthropic and Responses fixtures each verify two consecutive reminders, stable prior content apart from the moving Anthropic cache marker, one requested or automatic cut, and no stale reminder in the summary or continuation.
