---
name: source-model-handoff
description: Switching away from a native Responses boundary causes full readable history to be segmented on the destination, even though the issuer can summarize its current window.
---

## Symptom

After switching models, the CLI starts fragment 1/N on the new model rather than continuing from the last native compaction. The estimated input can be far larger than the previous main request.

## Cause

The receiving model cannot replay the issuer's opaque Responses items. Both the submit path and manual compaction previously skipped native boundaries and rebuilt the readable history. The automatic cut also stopped at the first user after the boundary, rather than protecting the new submission alone.

## Fix

Resolve the configured issuer and verify the provider, endpoint and model before replaying its active window and subsequent completed exchanges. Ask for text via ordinary Responses, not another native compaction. Keep the fresh prompt out of this request. Commit the portable boundary and coverage metadata only after success and a transcript check. If the issuer is unavailable, require a separate interactive decision before replaying readable history to another provider or endpoint.

## Verification

Run `cargo test --locked -p deepseek-code-core --test compaction -- cross_model_native_compaction::` against the local mock. Check that the issuer sees its saved items, the target receives the plain summary and fresh prompt once, reopening reuses the summary, and cancelling or refusing replay leaves the original window active. The Linux PTY test `model_handoff_shows_source_until_cancel_or_completion` exercises Esc and retry. The five-process `continue_smoke.py` probe recorded one native cut and one ordinary source summary across GPT → Kimi → GPT, including `--resume` and `--continue`. Evidence: `dev-support/deepseek-code/source-model-handoff/verification.md`.
