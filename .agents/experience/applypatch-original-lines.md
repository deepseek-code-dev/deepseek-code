---
name: applypatch-original-lines
description: A later ambiguous ApplyPatch hunk reports candidate line numbers shifted from the file shown by Read.
---

## Symptom

After an earlier hunk adds or removes lines, a rejected patch points to the wrong lines in the unchanged file. An insertion using only a closing brace can have several valid matches.

## Cause

Preflight splices each hunk into an in-memory buffer. Search positions in that buffer include earlier edits even though none of them is on disk. A repeated context line is still ambiguous: the added lines are not search terms.

## Fix

Search only the untouched suffix. Its original zero-based start is the original line count minus the suffix length. Include any anchor offset when reporting positions, but splice at the current buffer position. Reject ambiguous matches; retry the complete patch with a distinctive adjacent line as context.

## Verification

`cargo test --locked -p deepseek-code-core --lib multi_hunk_errors_use_original_line_numbers_and_require_unique_context` covers insertions, deletions, repeated anchors, missing patterns and a successful retry with unique context.

`cargo test --locked -p deepseek-code-cli --test tools_cli apply_patch_tool::ambiguous_hunk_reports_read_positions_and_allows_a_whole_patch_retry` checks the model-visible error after a five-line shift and both files' final bytes after retrying with an adjacent function signature.
