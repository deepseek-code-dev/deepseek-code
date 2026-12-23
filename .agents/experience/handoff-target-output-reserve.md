---
name: handoff-target-output-reserve
description: Check the prepared target output cap and the full request prefix when a cross-model handoff reports insufficient summary space.
---

## Symptom
Switching away from a native Responses window can reject a handoff or unnecessarily shorten the summary when the host asks for more output than the target supports.

## Cause
The planner preferred the host's raw max_tokens over the model limit, while normal turn preparation clamps the request. A separate fixture assumption masked the discrepancy: a 32,000-token window with a 4,096-token reserve, 1,024-token margin and 512-token minimum can fit at most 26,368 prefix tokens including the new input. The full Chat and Responses prefixes in the failing runs both exceeded that limit.

## Fix
Take the output limit and prefix estimate from the same prepared target replay. Keep the 4,096 reserve ceiling, margin and minimum. Test the exact cutoff independently of the installed tool catalog. For the full gateway tests, use a window that fits the prefix but still constrains the source and forces long fallback history into fragments.

## Verification
`cross_model_native_compaction::target_window_reserves_only_the_output_the_target_can_generate` checks the captured target request with a 4,096-token host request and a 1,024-token model limit. Removing only the mock summary leaves a prefix that, with the source budget, actual output allowance and margin, exactly fills the window. The companion Chat and Responses tests check unpersisted input and bounded fallback requests respectively.
