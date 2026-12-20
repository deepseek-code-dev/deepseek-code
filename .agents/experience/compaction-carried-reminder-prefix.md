---
name: compaction-carried-reminder-prefix
description: Browser binding moves ahead of carried task notifications or disappears from the next turn after a mid-turn cut.
---

## Symptom

The post-cut request ends with a continuation cue, task notices and then a binding reminder. On resume the first changed input item is a notice, even though the task and binding are unchanged.

## Cause

The reminder reused the continuation's boundary anchor, skipping carried notices. A fresh input delivered after the cut could also invalidate the length guard without supplying a new anchor.

## Fix

Keep the cue at the boundary. Anchor subsequent reminders to the actual last delivery, scoped by the boundary so the same notice cannot import previous bindings into a later cut. Live queued and peer inputs supply their durable message IDs; do not guess anchors for transient inputs.

## Verification

CLI diagnostics `carried_notification_precedes_binding_after_compaction_and_restart` failed with `post-cut prefix changed on resume` before the change and passed after it. Core `reminder_follows_the_last_delivery_without_leaking_across_cuts` checks repeated cuts, a late input, an unrecorded input and both provider renderers. These compare request contents, not provider billing.
