---
name: app-server-pending-approval
description: A shared app-server client shows a stale approval after a live mode change or a long delay, even though the worker has already stopped waiting.
---

## Symptom
The client can show a new permission mode while the running SDK child still prompts under its launch mode. A withdrawn request can remain visible until the turn ends.

## Cause
Thread settings changed only the next launch. The adapter did not forward SDK cancellation to the pending approval, and ordinary SDK approval waits expired after 300 seconds independently of the shared turn.

## Fix
Tie manual tool approvals to the app-server turn, not to one subscriber. Confirm a live mode change with the child before publishing it. Close the matching waiter on SDK withdrawal and resolve that request before publishing turn completion. A withdrawn approval is not a user decline.

## Verification
The app-server connection tests check replay, rejection and request identity. With a local mock and an existing SDK child, switching Ask to Bypass completed one append without a restart; interrupting instead wrote nothing. Both produced one matching resolution. Check the 401-second waiting branch separately with a paused Tokio clock, not a command timeout.
