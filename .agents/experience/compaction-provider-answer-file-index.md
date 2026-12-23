---
name: compaction-provider-answer-file-index
description: A manual compaction boundary can contain a File investigation index after an unchanged provider answer.
---

## Symptom
`provider_summary_keeps_the_provider_answer` failed on both the working revision and the baseline. The stored summary contained the entire expected answer followed by a `File investigation` section for `notes.md`.

## Cause
`history_replay.rs` gathers successful file operations from the selected history. `file_index::Index::append_to` appends a bounded index to a text summary when space allows. Removing just `SUMMARY_PREFIX` from the saved boundary does not remove that index.

## Fix
Compare the saved boundary with `SUMMARY_PREFIX` plus the returned summary. Check the provider's multi-paragraph answer exactly before the index heading and the indexed paths separately. With only failed reads, require the original answer without any index.

## Verification
`cargo test --locked -p deepseek-code-runtime --test compaction -- compaction_history::window_summary::provider_summary_` passed all three cases. `cargo test --locked -p deepseek-code-runtime --lib -- services::compaction::file_index:: services::compaction::window_summary::` passed all six cases.
