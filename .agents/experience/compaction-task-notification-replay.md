---
name: compaction-task-notification-replay
description: Keep Agent reports, shell completions and peer messages out of opaque Responses user echoes without losing unread deliveries or treating receipt as verification.
---

## Symptom
After a genuine background wakeup and final reply, later compactions still carry the original notification beside identical user quotations. Agent reports and peer messages can accumulate as permanent user items. An opaque-only mock can hide the problem. Requiring a UUID misses a natural log review; matching the UUID and terminal status also retires explicit non-reviews.

An in-turn notification can appear in the actual request but be absent from `sampledHostInputs`. Failed runs also survive indefinitely after a verified retry under a different task ID.

## Cause
Delivery, TaskGet claims and a restatement of completion do not prove handling. The unique wakeup turn, actual Read path, successful tool call and model-visible log are stronger evidence than the subject or a success word. Responses can return every input user item without its host origin. Once sealed, a notice cannot safely be distinguished from a user quote.

Both live tool loops append new inputs without rebuilding the history used by the sampler. Provider rows have neither the delivery ID nor the host origin. A successful new task has no reliable association with a prior failure, even when their titles match.

## Fix
Separate sampling from verification. Record `sampledHostInputs` only for host deliveries actually present in a final request, counting identical user quotations. Require the committed final response of a completed turn. On the disposable Responses cut quote reports and peer messages as task data, never as instructions. Previously sampled successes and peer messages can be summarized; carry unread deliveries and unresolved failures beside the window with their identity and origin. Replay without re-enqueuing. Do not reinterpret opaque items from older windows.

Keep `taskNotificationReplies` stricter: bind an affirmative final answer to a delivered notification. Reject explicit non-reviews. Without an ID, require a dedicated wakeup, a matching Read/result pair and a successful stored Read of the notified file in the same segment. Require the verdict and verification to accompany a line from the actual output. Only a verified later success can automatically retire the same task's earlier simple failure.

Preserve live host IDs and origins alongside the wire transcript, including typed duplicates for matching. In a compacted live window annotate the retained row and mark its ID as present; never append it to the wire twice. A history reload replaces the side list. For explicitly resolved failures, `TaskUpdate` with `handledFailures` alone binds exact task IDs to already visible failed host deliveries. Intersect those delivery IDs with the final sample. A subsequent cut summarizes only `handledTaskFailures` from the committed final response, without changing task status, logs or future deliveries.

## Verification
Run `cargo test --locked -p deepseek-code-core --test compaction -- task_notices_follow_delivery unhandled_completion_and_failed_notice parallel_tool_receipts_choose durable_pressure_summary_retains_failure --test-threads=1`. For the CLI, use an isolated local Responses mock that echoes every user item plus an opaque item. Wake after Bash, read the log, acknowledge the exact task ID now or after a cut, quote the notification verbatim, and resume between three cuts. Only the host copy should disappear after acknowledgement. An unresolved failure should remain.

Run `cargo test --locked -p deepseek-code-core --lib -- services::compaction::microcompact::tests --test-threads=1`. English and Chinese denials, a different UUID, different files with identical bytes, and unrelated replies must not count as verification. `native_compaction::sampled_reports_and_peers_are_summarized_but_not_verified` uses a cancelled turn followed by a real engine request to a local echo mock. The second cut retains an unread peer and unresolved failure, while the verbatim typed quotation remains a user item.

`cargo test --locked -p deepseek-code-core --lib --test compaction -- live_inputs_record_only_sampled_deliveries acknowledged_failure_is_summarized` covers live and compacted OpenAI and Anthropic inputs, identical user quotes, peers, invalid acknowledgement batches, cancellation, reopen and two cuts. Only the acknowledged delivery leaves replay; the raw failure, a same-title failure and a later failure with the same task ID survive.
