---
name: model-effort-by-provider
description: Switching models leaves the previous effort in the TUI and sends an unsupported value such as xhigh on the first MiMo request.
---

## Symptom

A session set to `xhigh` switches to OpenCode Go `mimo-v2.6-pro`. The picker, footer and request can disagree, and Responses sends `xhigh` even though the endpoint accepts at most `high`.

## Cause

The picker offered a fixed list. The stored model and runtime snapshot lost discovered levels, Chat treated null mappings as identity, and Responses skipped mapping. Refreshing the old text label did not update the structured status bar. Go did not advertise MiMo's levels.

## Fix

Keep the preference separate from the effective logical level and the endpoint's wire value. Resolve the logical level against the selected provider and model, respect explicit maps and `reasoning: false`, and encode the wire value only at the transport boundary. Use the effective level in both footers and the next request. Do not copy a sparse built-in catalog patch into a saved whitelist or impose one gateway's limits on every model with the same name.

## Verification

`cargo test --locked -p deepseek-code-core --lib native_engine::effort::` checks the first Responses and Chat bodies, aliases, disabled fields, ties and provider scope. `cargo test --locked -p deepseek-code-cli --test terminal_pty model_effort_switch` checks the rendered picker and status bar against the first loopback request, including the live footer and return to the original preference. Desktop coverage is in `src/features/model-catalog/effort.test.ts` and `src/components/ModelSelector.test.tsx`.
