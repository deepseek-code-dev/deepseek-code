---
name: protocol-eof-before-turn-registration
description: An embedded ACP or app-server connection can read EOF before dispatch registers its last turn for cancellation.
---

## Symptom
The host closes input after a prompt, but the server can keep waiting for a turn that needs client input. This is easy to miss with interactive stdio and easy to exercise with a buffered reader.

## Cause
The reader spawns dispatch tasks. It can consume the last frame and reach EOF before a task acquires the session lock, especially when loading history. A one-time walk of active turns misses a control channel registered later. The output stream stays open while that task owns the server.

## Fix
Mark the connection disconnected before walking its active controls. Check the flag under the same lock used to install each control and queue cancellation if EOF already occurred. Drain the final replies; do not rely on a runtime shutting down to abort tasks.

## Verification
`cargo test --locked -p deepseek-code-acp -p deepseek-code-app-server eof_interrupts` selects `eof_interrupts_a_buffered_prompt_and_flushes_the_response` and `eof_interrupts_a_resumed_turn_even_if_dispatch_is_still_queued`. Both passed in the crate suites with in-memory streams and fake engines.
