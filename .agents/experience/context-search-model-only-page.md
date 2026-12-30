---
name: context-search-model-only-page
description: Trim repeated ContextSearch metadata on the model wire without breaking ToolScript, scope-bound pagination or replay.
---

## Symptom
Short ContextSearch excerpts cost less than the surrounding metadata, particularly when a limit produces a continuation cursor. Removing fields directly from the search result would also remove data that scripts use to select a source message.

## Cause
Direct model calls used the same JSON as database readers and ToolScript. The old cursor additionally encoded the entire 32-byte scope digest as a JSON array of decimal integers before Base64. A count of all stored search calls includes nested calls whose JSON never reached the model.

## Fix
Use the contextual preview in `tool_loop/output_coverage.rs` to omit implied fields and pin the exact model view by occurrence. Keep `message_id`, continuation, actual scan warnings and recovery references. Serialize the full scope digest as bytes ahead of the page state, accepting old session and multi-session cursors on input. Compare direct calls separately from ToolScript and historical replay.

## Verification
The `context_search` tests in the runtime library and CLI `tools_cli` target cover scope rejection, compaction, source metadata and the model view. `../dev-support/deepseek-code/context-output-20261230/check_cli.py` uses a local model and two CLI versions: the old binary obtains session and project cursors; the new one consumes both, resumes with its own cursors, rejects a changed query, and checks ToolScript metadata and persisted previews after relaunch.
