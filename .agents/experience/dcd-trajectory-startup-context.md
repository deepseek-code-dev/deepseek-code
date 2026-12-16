---
name: dcd-trajectory-startup-context
description: DCD Trajectory counts the initial system prompt as Turn 0 and omits the send-only user/assistant prefix, memory and Git context.
---

## Symptom

The trace shows one more numbered group than user submissions. The model sees a greeting and reminders that are absent from the message list.

## Cause

The engine adds the synthetic pair to a disposable request copy and prepends memory and Git to the real question. The persisted request header contains the system prompt and tools, not that copy. A search model request is a separate step inside its parent turn.

## Fix

Keep the transcript unchanged. Load the session’s frozen environment, scope-filtered memory receipts and original Git snapshot on demand in Trajectory, labeling the reconstruction as incomplete. Keep the initial system prompt and cached inputs outside numbered turns. An empty Git file means no snapshot; never substitute the current working tree.

## Verification

`prompt::startup_context::tests` checks absent, empty and populated caches without transcript writes. `trajectory.test.tsx` checks repeated submissions, a failed request, the auxiliary search and a late result from another conversation. Against a local model, the startup markers matched the request before and after reloading, and one real user row still produced one numbered turn.
