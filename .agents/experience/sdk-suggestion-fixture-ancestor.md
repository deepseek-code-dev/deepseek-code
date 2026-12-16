---
name: sdk-suggestion-fixture-ancestor
description: The SDK suggestion test finds its mock response in a main request when TMPDIR is inside the checkout.
---

## Symptom
`wire_prefix_history_tool_discard_and_zero_request_resume` passes the wire-prefix comparison but fails the negative check for `run the checks` in the next main request.

## Cause
The fixture uses `tempfile::tempdir()` as its workspace. When `TMPDIR` is inside the checkout, the repository's `AGENTS.md` contributes that exact phrase to project instructions. `GIT_CEILING_DIRECTORIES` limits Git discovery, not `project_instructions::load_all_below_home`.

## Fix
For the compiled `sessions_misc` test binary only, set `HOME`, `TMPDIR` and `GIT_CEILING_DIRECTORIES` to the same fresh, canonical directory under `temp/`. This places the fixture below a clean test home without changing instructions in the checkout or weakening the assertion.

## Verification
With `TMPDIR` and the Git ceiling alone under the checkout the assertion failed. The same binary passed `--exact sdk::prompt_suggestion::wire_prefix_history_tool_discard_and_zero_request_resume --test-threads=1` in the isolated test home, including Chat, Anthropic and Responses. No test timeout or production code was changed for this issue.
