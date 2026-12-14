---
name: native-pruning-input-boundaries
description: Count genuine inputs across Responses compactions without treating host users or the parts of one message as independent pruning candidates.
---

## Symptom
Repeated Responses compactions can echo obsolete user inputs indefinitely. Counting user roles or input_text blocks also starts an unnecessary pruning request for a single multi-part prompt. Replacing the saved native items loses the gateway original and attributes its reported usage to a different window.

## Cause
The provider echo lacks local origins. The main request also contains fixed and dynamic host messages. A single user item can represent either one multi-part input or several coalesced inputs from a previous boundary.

## Fix
Capture eligible typed inputs before rendering, exclude protected rows and require unchanged content and a complete ordered echo. Keep the block counts per genuine input beside the boundary, never inside provider items. Validate each removal against a later retained index, operate on the model copy only and seal that copy with the usual result projections. Keep the original items, native usage and auxiliary request metrics separate. Missing provenance is not permission to infer input boundaries.

## Verification
Run `cargo test --locked -p deepseek-code-core --lib -- services::compaction::native::pruning:: --test-threads=1` and `cargo test --locked -p deepseek-code-core --test compaction -- native_compaction::pruning:: --test-threads=1`. Echo all user items plus an opaque item. Check zero auxiliary POSTs for one multi-part input before and after reopen, separate request sequences, the original gateway window and the exact projected blocks on subsequent requests.
