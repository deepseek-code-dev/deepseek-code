---
name: mid-turn-growth-fixed-prefix
description: Mid-turn auto-compaction misses the threshold after a new tool result when the send copy includes a fixed session prefix.
---

## Symptom
The next main request runs without the expected compact step after a large Read result. The same missed step occurs after a native boundary despite a valid provider input count.

## Cause
The estimate saved by `record_request_usage` included the fixed session prefix on the sent copy. The post-tool estimate used the live history without that prefix. Subtracting the larger baseline hid some or all of the new result. The provider's input count already included the prefix.

## Fix
Calculate both local estimates on the prefix-free window. Keep the full reported input, including cached tokens, and sample notifications and handled failures on the original sent rows.

## Verification
`measured_growth_uses_the_same_prefix_free_window_as_tool_replay` checks a long fixed prefix and cache-inclusive input. All 16 previously failing mid-turn and native-boundary scenarios passed when rerun, as did the input sampling and reminder checks.
