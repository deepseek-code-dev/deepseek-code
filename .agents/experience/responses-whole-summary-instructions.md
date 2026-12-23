---
name: responses-whole-summary-instructions
description: Check the plain Responses instructions field when a native compaction fallback test cannot find the four state headings in the last user message.
---

## Symptom
The archived-row consolidation test failed before inspecting any tool results because the final fallback input did not contain the four state headings.

## Cause
`generate_compaction_snapshot` combines the headings with the focus for native compaction, and with the summary system prompt for text generation. For a whole plain Responses fallback, `append_whole_summary_instruction` puts that system prompt in `instructions` and appends only the target and focus to `input`. The test still expected a combined user message.

## Fix
Check the headings once in `instructions` and not in the appended user message. Check the focus in its protocol-specific position and compare every preceding row with the native request. Do not change the wire format or apply the plain Responses rule to Codex and Azure.

## Verification
`native_compaction::compaction_consolidates_only_archived_rows_and_search_recovers_the_original` reproduced the baseline failure in an isolated test home and then passed, including saved-output and ContextSearch recovery. `whole_summary_separates_instructions_only_for_plain_responses` and the native pressure fallback and protected exchange tests also passed.
