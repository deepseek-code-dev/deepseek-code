---
name: sdk-suggestion-fixture-ancestor
description: Check inherited AGENTS.md when SDK suggestions leak a phrase or the Anthropic parallel batch exceeds 61,000 tokens with TMPDIR inside the checkout.
---

## Symptom
`wire_prefix_history_tool_discard_and_zero_request_resume` passes the wire-prefix comparison but fails the negative check for `run the checks` in the next main request.

`anthropic_summary_failure_preserves_the_entire_unseen_parallel_batch` stops before the second main request. The mock summary refusal is intentional; the unexpected failure is that the uncompressed request no longer fits.

## Cause
Both fixtures use `tempfile::tempdir()` as the workspace. When `TMPDIR` is inside the checkout, the repository's `AGENTS.md` contributes that exact phrase and extra input tokens. `GIT_CEILING_DIRECTORIES` limits Git discovery, not `project_instructions::load_all_below_home`. After a summary failure, `ensure_request_fits` checks the full wire estimate, including instructions and tools, against the 62,000-token window less 1,000 output tokens.

## Fix
For the compiled `sessions_misc` or `compaction` test process only, set `HOME`, `TMPDIR` and `GIT_CEILING_DIRECTORIES` to the same fresh, canonical directory under `temp/`. This places the fixture below a clean test home without changing instructions in the checkout or weakening the assertion. Keep the large Read and 50% threshold so the first of eleven results is still under clearing pressure.

## Verification
With `TMPDIR` and the Git ceiling alone under the checkout the assertion failed. The same binary passed `--exact sdk::prompt_suggestion::wire_prefix_history_tool_discard_and_zero_request_resume --test-threads=1` in the isolated test home, including Chat, Anthropic and Responses. No test timeout or production code was changed for this issue.

With the same `compaction` executable, temporary root and Git ceiling, `--exact mid_turn_auto_compact::anthropic_summary_failure_preserves_the_entire_unseen_parallel_batch --test-threads=1` passed in the isolated home. Moving only `HOME` to the parent of the checkout reproduced the capacity error (63,505 estimated input tokens versus 61,000 available).
