---
name: mid-turn-read-projection
description: Mid-turn compaction replays raw Read rows instead of the model-visible prefix.
---

## Symptom
The summary request replaces a compact file header and numbered lines with raw padded Read output, despite an unchanged transcript.

## Cause
The mid-turn database reload skipped the model-result projection used at startup. Applying saved microcompaction alone did not restore the first delivery.

## Fix
In `reload_with_cut`, project database history before applying saved microcompaction. Do not project an already prepared in-flight window again.

## Verification
`cargo test --locked -p deepseek-code-runtime --test compaction -- compaction_cache_prefix:: anthropic_summary_failure_preserves_the_entire_unseen_parallel_batch` passed 11 tests, including Chat, Responses and Anthropic mid-turn and restart prefix checks.
