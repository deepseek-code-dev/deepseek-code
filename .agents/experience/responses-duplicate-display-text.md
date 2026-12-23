---
name: responses-duplicate-display-text
description: Responses reasoning appears twice in history or plain compact fragments when summary and content have identical text.
---

## Symptom
An older Responses step with no normalized thinking shows the same reasoning twice. `inspect_dcl.py requests --reasoning` can identify this with `duplicate_chars` without revealing text.

## Cause
The history and fragment fallbacks appended both fields. Providers can split the same text at different offsets, so comparing arrays or rendered paragraphs misses duplicates.

## Fix
Compare complete text within each item before trimming or inserting display separators. Keep the summary once on equality, but preserve different fields and repetitions across items. Leave native replay, storage and usage alone.

## Verification
An isolated `rustc --test` harness exercised the history extractor and `fragment_deduplicates_complete_matching_fields_only_within_one_item`. `python3 crates/runtime/src/skills/bundled/skills/dc-docs/scripts/test_inspect_dcl.py -v` checks duplicate lengths, no plaintext, and unchanged counts.
