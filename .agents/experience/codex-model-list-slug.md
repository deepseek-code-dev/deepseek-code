---
name: codex-model-list-slug
description: BigModel returns HTTP 200 but /provider reports that model list entry 1 has no model ID.
---

## Symptom

With OpenAI Responses and `https://open.bigmodel.cn/api/v1`, fetching models in `/provider` falls back to manual input. Ctrl+F repeats the missing-ID error.

## Cause

The endpoint returns a Codex-style `models` array. Each entry uses `slug` for the request ID and `display_name` for its label. Discovery looked only for `id` or `name` and rejected the whole list. Codex also advertises reasoning levels as objects with an `effort` field.

## Fix

In `provider-client`'s OpenAI-compatible listing path, use `slug` only when both existing ID fields are absent. Validate it like any other ID; never skip invalid entries during a refresh. Read Codex effort declarations and use `max_context_window` only as a fallback. Save the fetched primary model's label only if its ID is unchanged.

## Verification

`cargo test --locked -p deepseek-code-provider-client --features discovery --lib model_listing::` and `cargo test --locked -p deepseek-code-cli --bin dcl provider_panel::` cover parsing and persistence. With a local `/api/v1/models` fixture and isolated `drive_dcl.py --mock-provider` sessions, the old binary failed on entry 1. The fix listed four slugs, saved `glm-5.4` with Ctrl+S and showed it checked on refetch. A second fixture with a malformed second slug failed without writing a provider.

On Linux, use Ctrl+F on the new model form and Ctrl+A in the saved provider's model list. The installed release passed both fixture cases after the client split. The live endpoint returned four selectable GLM slugs in the panel, and all four saved models answered one-shot CLI requests using `openai-codex-responses`.
