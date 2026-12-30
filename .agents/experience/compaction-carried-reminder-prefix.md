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

The original diagnostic failed with `post-cut prefix changed on resume`. Its successor `carried_notification_survives_without_binding_after_compaction_and_restart` checks that the notice remains in the same position without a routine Browser reminder. Core `reminder_follows_the_last_delivery_without_leaking_across_cuts` checks repeated cuts, a late input, an unrecorded input and both provider renderers. These compare request contents, not provider billing.
