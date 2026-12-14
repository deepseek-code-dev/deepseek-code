---
name: compact-context-after-steer
description: CompactContext appears twice after a live user steer because the first call sees a stale pending input and skips the cut.
---

## Symptom

Two successive main requests return different `CompactContext` calls. The second request contains the first tool's success message and a fresh reminder. There is only one compaction request, using the second `keep`.

## Cause

A typed steer is persisted with a pending marker. When the provider loop appends it in place to preserve the prompt cache, no history reload collects its ID for `acknowledge_model_inputs`. The next successful request therefore leaves the marker behind. When compaction reloads history, the unsent-input guard sees the stale marker and skips the cut. The tool batch clears the request, so the next main request gets another reminder.

## Fix

In `ToolLoopExecutor::deliver_queued_inputs`, add durable typed message IDs to `pending_inputs`. Leave acknowledgement to the existing provider success path. Do not acknowledge at dequeue, remove the unsent-input guard, or suppress reminders for ignored requests.

## Verification

`cargo test --locked -p deepseek-code-core --test compaction mid_turn_auto_compact::compact_context_repeats_at_the_live_tail_until_requested_or_automatic_cut -- --exact --test-threads=1` reproduced the repeated reminder before the fix. After the fix the same test passed in the `mid_turn_auto_compact::` run. Its `ReminderAfterSteer` case enqueues a typed instruction during the first request and checks OpenAI Chat, Anthropic and Responses: one copy of the steer per request, then the first `keep` reaches compaction, one completion, and no fresh reminder on continuation.
