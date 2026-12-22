---
name: late-pending-tool-preview
description: A resumed Responses prefix intermittently reverts a compact Read to the original padded line numbers.
---

## Symptom

The live model sees the compact result but the same occurrence sometimes replays as an ordinary result, even with the same executable and unchanged files.

## Cause

The executor commits the result before publishing completion. A worker snapshot taken earlier can arrive later with pending output. Writing it clears the saved preview marker; the final flush restores raw output but cannot reconstruct what was visible when the model saw that result.

## Fix

Apply the stream writer's pending-after-completion check to segment snapshots, keeping request links and timing metadata independent. Pin contextual previews by occurrence to the stored sent text; never infer coverage from completed calls alone.

## Verification

`late_pending_snapshot_preserves_sent_result` exercises completion followed by pending and final snapshots. `sdk::responses_compact_outputs_survive_resume` reproduced the prefix mismatch before the fix and passed five consecutive two-process runs after it, including forced rereading and Bash recovery.
