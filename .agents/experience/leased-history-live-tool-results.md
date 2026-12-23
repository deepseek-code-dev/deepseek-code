---
name: leased-history-live-tool-results
description: Check both light compression and local summary cooldown when a leased turn without an assistant segment loses tool exchanges on replay.
---

## Symptom
The leased-history test failed before checking tool results because it never saw a deferral. The second Anthropic request already lacked the first TaskCreate result, even though the task existed.

## Cause
The full request includes tool definitions and instructions, but local compression tiers use history against 90% of the window. A larger catalog moved the fixture below the summary tier. Light compression reloaded the shard and treated every row before the latest reminders as durable. Without an assistant segment the live exchanges had never been flushed to that shard.

## Fix
On continuations without a segment, replace only a matching rendered shard prefix, not the appended exchanges. Keep explicit host history separate. Exercise light compression and oversized required evidence independently; increasing the sample size alone would hide the dropped results.

## Verification
Before the code change, the isolated cooldown case passed while light compression returned zero results instead of one on request two. Both `compaction_history::window_summary::leased_history_keeps_unsaved_results_` cases passed after the fix with one task and one through four matching call/result pairs on requests two through five. `services::compaction::local_compaction_deferral_checks_capacity_for_three_iterations` verifies retry timing.
