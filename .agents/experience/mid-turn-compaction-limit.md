---
name: mid-turn-compaction-limit
description: A long tool loop stops with Automatic compaction is in cooldown after six successful CompactContext calls and no failed model request.
---

## Symptom
The last main request completed, but the next input no longer fits. No seventh compact request is recorded for that turn. A later automatic cut without a turn ID can succeed without resuming the task.

## Cause
The shared gate counted every successful mid-turn boundary against a fixed limit of six. The same check suppressed reminders, rejected CompactContext and stopped the automatic path. The capacity check then reported a cooldown before sending another request. Transport retries cannot resolve a local admission failure.

## Fix
Compare the main input before and after both requested and threshold cuts. Pause after two cuts that each leave at least 90% of the window occupied and save less than 5%. If the next input exceeds capacity, allow one emergency cut per turn during that pause or the short pause after a successful cut. Never waive a failed generation, local evidence limit, rejected hook or stale commit. Check the turn ID and source of each cut, not the session-wide total.

## Verification
`cargo test --locked -p deepseek-code-runtime --test compaction -- mid_turn_auto_compact::` passed 24 tests. Before the change the long Responses fixture recorded only six cuts. Afterward it persisted seven requested cuts and one threshold cut and received a final answer. Separate fixtures checked continuation after one emergency cut and a stop before the next oversized request if another emergency would be needed.
