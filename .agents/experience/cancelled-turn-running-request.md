---
name: cancelled-turn-running-request
description: A CLI turn ends as cancelled but the interrupted model request is still running without an end time.
---

## Symptom

A cancelled execution turn has a model request with status `running` and no `ended_at_ms`. This can happen before a WebSocket reply or after HTTP text and usage have arrived.

## Cause

Stopping the executor can prevent its final trace from being emitted. In the SDK event loop, both the interrupt and the closed event stream may be ready when the turn is polled again. Checking the interrupt only in the outer turn finalizer leaves the request snapshot persisted with a different outcome.

## Fix

Join the executor and drain pending events. Consult the SDK interrupt flag as well as the turn error before saving the segment. For cancellation, mark only still-running snapshots `interrupted` with the observed end time. Preserve terminal traces and measured usage; leave unreported tokens unknown.

## Verification

`cargo test --locked -p deepseek-code-cli --test sessions_misc -- sdk::interrupt_usage:: sdk::recovery_interrupt::` passed on Linux. The HTTP fixture failed before the SDK flag check. Both HTTP formats cover known and unknown usage before and after a follow-up; the WebSocket fixture verifies the preceding completed requests are unchanged. The recovery fixture checks interruption on either side of the compaction commit.
