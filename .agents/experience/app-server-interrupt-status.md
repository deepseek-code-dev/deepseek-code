---
name: app-server-interrupt-status
description: An approval interrupted by turn/interrupt briefly returns to active before idle, breaking the app-server JSONL transcript.
---

## Symptom

`sdk::protocol_golden::app_server_jsonl` expects `item/completed` after the interrupted request resolves, but sees an extra `thread/status/changed` with empty active flags.

## Cause

The turn waits for approval cleanup before finishing. Clearing the waiting count while the turn still exists announced a return to active work, even when cancellation had already started.

## Fix

Mark the active turn as interrupting when sending cancellation. Keep settling the pending request, but suppress intermediate active announcements while it stops. Do not suppress the normal transition for a permission mode change that continues the turn.

## Verification

On Linux the unchanged JSONL transcript and `app_server_interrupt_during_approval_records_an_interrupted_turn` passed; the latter checks that the only subsequent status is idle. `app_server_live_mode_change_withdraws_pending_approval` and `shared_approval_survives_last_client_disconnect` also passed against the loopback fixture.
