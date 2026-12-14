---
name: compaction-task-notification-replay
description: A handled shell completion persists across Responses cuts, or a pending completion loses its delivery identity after the first cut.
---

## Symptom
After a genuine background wakeup and final reply, later compactions still carry the original notification beside identical user quotations. An opaque-only mock can hide the problem. Requiring a UUID misses a natural log review; matching the UUID and terminal status also retires explicit non-reviews.

## Cause
Delivery, TaskGet claims and a restatement of completion do not prove handling. The unique wakeup turn, actual Read path, successful tool call and model-visible log are stronger evidence than the subject or a success word. Responses can return every input user item without its host origin. Once sealed, a notice cannot safely be distinguished from a user quote.

## Fix
Bind an affirmative final answer to a delivered notification in the main request trajectory and check the completed turn. Reject explicit non-reviews. Without an ID, require a dedicated wakeup, a matching Read/result pair and a successful stored Read of the notified file in the same segment. Require the verdict and verification to accompany a line from the actual output. If the association is ambiguous, keep the notice. Consolidate by delivery order before encoding the cut. Keep mutable task state as quoted data in the native summary input and store its delivery ID and text beside the boundary. Replay without re-enqueuing. Preserve failures until an answered later success for that same task.

## Verification
Run `cargo test --locked -p deepseek-code-core --test compaction -- task_notices_follow_delivery unhandled_completion_and_failed_notice parallel_tool_receipts_choose durable_pressure_summary_retains_failure --test-threads=1`. For the CLI, use an isolated local Responses mock that echoes every user item plus an opaque item. Wake after Bash, read the log, acknowledge the exact task ID now or after a cut, quote the notification verbatim, and resume between three cuts. Only the host copy should disappear after acknowledgement. An unresolved failure should remain.

Run `cargo test --locked -p deepseek-code-core --lib -- services::compaction::microcompact::tests --test-threads=1`. Also exercise `--print` with a per-run log marker. The reviewed marker plus a successful verdict needs no UUID. English and Chinese denials, a different UUID, different files with identical bytes, and unrelated replies must retain the host notice and the user quote separately.
