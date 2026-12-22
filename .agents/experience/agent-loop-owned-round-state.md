---
name: agent-loop-owned-round-state
description: An AsyncFnMut provider step fails the engine's Send check after extracting the shared agent loop.
---

## Symptom
The isolated loop tests compile, but building the full runtime reports E0275 at the executor spawn, or `implementation of Send is not general enough` for borrowed fields in the OpenAI and Anthropic callbacks.

## Cause
A lending async closure borrows mutable turn state across the model request. Proving the enclosing future is Send then involves the callback borrow lifetimes and both mutually recursive protocol-switch futures. Boxing only the outer loop does not isolate those borrows.

## Fix
Use an ordinary `FnMut(Round, S) -> F` step. Pass the executor reference and owned `TurnState` as the state, return them on `ControlFlow::Continue`, and erase the individual protocol step as a `BoxFuture` at the adapter boundary. The shared loop needs neither Tokio nor a boxed callback API.

## Verification
`cargo test --locked -p deepseek-code-core --lib` exercises the shared driver. `cargo test --locked -p deepseek-code-runtime --lib -- turn_budget_tests resumed_stream_tests parallel_tool_tests` builds the actual spawned executor and checks both protocols, including cutoff recovery and tool-result replay. `cargo test --locked -p deepseek-code-cli-lite` exercises the same driver with a local Chat Completions endpoint.
