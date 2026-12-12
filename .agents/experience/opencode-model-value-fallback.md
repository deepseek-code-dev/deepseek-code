---
name: opencode-model-value-fallback
description: OpenCode limits need the full /inference/v1/models catalogue; leave input unset to inherit all declared input types.
---

## Symptom
A provider model configured with `context_window: null` fell back to a conservative 80k window, so a session ended with `Automatic summary compaction failed ... select a model with a larger context window` even though the endpoint accepted a much larger request. Model capability fields also could not inherit catalogue values.

## Cause
- The full OpenCode catalogue is `https://opencode.ai/inference/v1/models` (110 models, no auth). `https://zen/v1/models` returns 71 with a key and 110 anonymously, and `https://inference/go/openai/v1/models` returns 36. Those are plan-scoped subsets; the Go list also contains models absent from the keyed Zen list. Treating any subset as complete drops models.
- `ModelConfig.supports_vision` was `bool` with `#[serde(default = "default_true")]`, so "not configured" and "explicitly enabled" were the same value; a catalogue lookup could never tell when it was allowed to supply the answer.
- `crates/core/src/config/mod.rs` and `crates/core/src/native_engine/provider_manager.rs` each define their own `ModelConfig`. Editing one leaves the other serializing the old shape, and the Desktop bridge maps between them.

## Fix
- Store the union of `/inference/v1/models` and the Go endpoint in `src/data/opencodeModels.json`, embedded with `include_str!` in `crates/core/src/native_engine/opencode_catalog.rs`; regeneration lives in `scripts/sync-opencode-models.mjs` (reads `OPENCODE_API_KEY`, never writes it). Re-running the script reproduces the committed file field for field.
- Keep `input` optional in both config structs. `ModelConfig::inputs()` prefers the explicit list, then discovered inputs, then catalogue defaults. Do not write inferred types back as an override or import old `supports_vision` values.
- `[1m]` selections also pass through `with_context_default` for limits. The input catalogue lookup handles the context suffix separately.
- `validate_model_input` checks text, not files. On every send `media/delivery.rs` chooses the representation of stored PDF, audio and video for the active model and protocol. Unsupported media must not abort the whole turn.

## Verification
`cargo test --locked -p deepseek-code-core --lib` includes `explicit_vision_setting_wins_over_the_stored_catalogue`, `loading_providers_does_not_turn_legacy_flags_into_overrides`, `media_is_handled_by_delivery_not_rejected_at_turn_start` and `persisted_reference_survives_resume_model_switch_and_compacted_history`. The original catalogue regeneration matched the committed JSON exactly.
