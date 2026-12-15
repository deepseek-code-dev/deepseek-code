---
name: native-pruning-input-boundaries
description: Count genuine inputs across Responses compactions without treating host users or the parts of one message as independent pruning candidates.
---

## Symptom
Repeated Responses compactions can echo obsolete user inputs indefinitely. Counting user roles or input_text blocks also starts an unnecessary pruning request for a single multi-part prompt. Even small unchanged candidate sets can repeatedly consume the full auxiliary timeout. Replacing the saved native items loses the gateway original and attributes its reported usage to a different window.

## Cause
The provider echo lacks local origins. The main request also contains fixed and dynamic host messages. A single user item can represent either one multi-part input or several coalesced inputs from a previous boundary. Inheriting high main-turn reasoning can exhaust the local pruning deadline before a JSON answer arrives. A client disconnect on the auxiliary request need not mean native compaction failed.

## Fix
Capture eligible typed inputs before rendering, exclude protected rows and require unchanged content and a complete ordered echo. Keep the block counts per genuine input beside the boundary, never inside provider items. Validate each removal against a later retained index, operate on the model copy only and seal that copy with the usual result projections. Keep the original items, native usage and auxiliary request metrics separate. Missing provenance is not permission to infer input boundaries.

Skip auxiliary requests below two inputs or 2,000 estimated text tokens without discarding span metadata. Use independent medium reasoning where supported and a 45-second deadline. Bind a validated empty result or a five-minute timeout cooldown to the exact ordered candidates and pruning configuration on the committed boundary. Never reuse a deletion plan.

## Verification
Run `cargo test --locked -p deepseek-code-core --lib -- services::compaction::native::pruning:: --test-threads=1` and `cargo test --locked -p deepseek-code-core --test compaction -- native_compaction::pruning:: --test-threads=1`. Echo all user items plus an opaque item. Check zero auxiliary POSTs for one multi-part input before and after reopen, separate request sequences, the original gateway window and the exact projected blocks on subsequent requests.

`short_inputs_skip_pruning_and_identical_noop_survives_reopen` verifies the text-only threshold, reuse across two reopens and invalidation by a changed candidate. `timeout_keeps_both_inputs_and_commits_only_the_native_result` checks that the old deadline no longer ends the pass, the new deadline preserves both inputs and the next identical cut skips the auxiliary POST.

For an installed CLI, two back-to-back `/compact` commands without intervening activity fail with `Not enough messages to compact` before the second POST. Adding a typed prompt instead changes the cache key. The `recut` fixture in `../dev-support/deepseek-code/compaction-20261215/verify_native_install.py` adds only an assistant update to a disposable session, then requires one new native POST and no new pruning POST. The macOS release retained both inputs after a stalled auxiliary request, stored a 300-second cooldown and skipped the immediate retry.
