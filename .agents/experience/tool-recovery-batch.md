---
name: tool-recovery-batch
description: A failed compound ssh command gets no useful tool hint, or a second Browser action runs after an unknown result in the same model response.
---

## Symptom

The model misses an available saved connection or resubmits a Browser action whose outcome is unknown. A warning appended after executing every call in the response is too late to protect the second action.

## Cause

The old shell coaching checked standalone commands, not command positions inside a compound script. Rendering Browser failures as text lost the difference between trusted backend metadata and text controlled by scripts. Removing a tool from a prompt or adding prose does not stop calls already emitted by the model.

## Fix

Use a new typed prompt and the actual permitted catalog for recommendations. Classify adapter failures before text conversion. Check the final arguments before each builtin body, including the next serial call within a model response. Keep per-call evidence in the tool result; merge trusted, deduplicated guidance after all results in the next request. Keep the unknown-outcome latch independent of generic retry counters so that editing a file allows rerunning tests but not resubmitting a Browser action.

## Verification

Run `cargo test --locked -p deepseek-code-core --lib -- recovery_advises tool_loop::recovery:: tool_loop::recommendation:: vault_guard_ tools::browser::`. The local Chat and Anthropic mocks verify first-turn SSH profile discovery and recovery after a compound shell failure. The dsb mock counts backend calls before and after the mandatory read-only check. Also test the exact inspection code on an owned blank page: the real dsb script runtime has no global `URL` constructor, whereas `return await page.evaluate(() => location.origin)` succeeded with `ensure_page:false` and did not expose a path, query string or DOM. Use H4b in `docs/cli-regression-tests.md` for the CLI wire and stop checks; do not exercise shutdown against a real service.
