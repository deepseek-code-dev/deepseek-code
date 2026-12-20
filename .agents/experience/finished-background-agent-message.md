---
name: finished-background-agent-message
description: A direct SendMessage to a finished background Agent returned next_resume but no worker ever read the queued task.
---

## Symptom

After the first completion notification, a parent could send a follow-up to its child but got no second notification. The message remained queued.

## Cause

The owner checked only retained in-process executors. A background child runs in a separate job and leaves no executor in that map.

## Fix

For a closed recipient, check the parent's latest owned background job and the child's binding. Resume the same session through the normal launcher only after completion or failure. The worker reads the task from the durable inbox; putting the body in its launch prompt too would deliver it twice. A starting job already covers the gap before the receiver opens.

## Verification

The CLI `worker_sessions` tests under `background_wakeup::agent_resume::` use real child processes and a local model fixture. They check history, one copy of each message, distinct completion notifications, two sends sharing one job, and no restart after cancellation or a non-owner send.
