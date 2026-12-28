---
name: applypatch-original-lines
description: A later ambiguous ApplyPatch hunk reports candidate line numbers shifted from the file shown by Read.
---

## Symptom

After an earlier hunk adds or removes lines, a rejected patch points to the wrong lines in the unchanged file. A later hunk referring back to an earlier line can also report a mismatch and discard real edits, even if it only repeats context.

## Cause

The old preflight spliced each hunk into an in-memory buffer and searched only forward. Positions included earlier edits even though none were on disk. A trailing context-only hunk still required a match in the remaining suffix.

## Fix

Locate ranges in the original input. Warn and skip context-only hunks. Keep suffix matching for ordered edits. When a hunk matches only earlier, require global uniqueness for all edits, sort and reject overlaps before reverse splicing. Ambiguous matches still need a distinctive adjacent line.

## Verification

`cargo test --locked -p deepseek-code-runtime --lib tools::apply_patch::tests::` covers original line numbers, repeated anchors, reordered disjoint edits, overlaps and duplicate insertions.

`cargo test --locked -p deepseek-code-cli --test tools_cli apply_patch_tool::` includes `ambiguous_hunk_reports_read_positions_and_is_retried_alone` and `context_only_tail_warns_without_losing_real_edits`.
