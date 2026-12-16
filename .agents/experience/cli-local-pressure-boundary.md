---
name: CLI hard overflow after pre-turn admission
description: Diagnose a resumed Chat request asking the provider for a summary instead of locally compacting the prefix after an index edit or a large new prompt.
---

## Symptom

A small-window memory test may fail before its first POST. Even after bounding startup overhead, the resumed request may unexpectedly ask the provider for a summary.

## Cause

Tool definitions and instructions count against the window. The CLI checks previous usage before adding the new input, then checks the rendered request against the hard limit. Returning immediately on both success and failure skipped the durable local summary on overflow. Keeping an extra exchange based on suffix size alone omitted the cost of restoring the current index and request overhead.

## Fix

Bound unrelated fixture overhead, not the index or the window assertion. Keep calibrated admission for fitting requests. For eligible non-native hard overflows, summarize up to the protected input, rebuild with the boundary's index, and check the whole request again before sending. Keep the existing recovery error if there is no local cut.

## Verification

`cargo test --locked -p deepseek-code-cli --test tools_cli -- memory_compaction::` uses real CLI processes and a local Chat endpoint. Check edited and unchanged large indexes, the short edited index, no model-summary call, a single current index and prompt, and the full request plus the output reserve. The two provider-overflow cases exercise the separate retry path.
