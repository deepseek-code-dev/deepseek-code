---
name: parallel-tool-output-reminder-interleave
description: A resumed Responses request puts a user reminder between parallel tool outputs even though all call IDs have results.
---

## Symptom

Kimi reports a missing tool response. The request contains the matching output, but Read coaching appears after the Grep_2 output and before the Grep_3 output of the same reply.

## Cause

The live loop appends all outputs together. The old replay key used the final provider call ID, unique only within one response. If a later reply reuses Grep_2 before its final call, row-by-row replay also inserts the earlier reminder there. A saved anchor inside a reconstructed batch produces the same ordering error even without reuse.

## Fix

Use the local model request ID for the completed batch, just as for a text response. In saved history mark only the last result row, before subsequent user inputs. For legacy after-call keys, prefer a matching batch end; otherwise defer to the end of the containing batch. Replay host blocks in recorded order without inferring roles from text.

## Verification

`sdk::responses_resume_keeps_reminders_after_their_parallel_tool_batch` reproduced the misplaced Read coaching with a local Responses endpoint and two CLI processes. After the fix the four outputs are contiguous and the resumed prefix equals the live prefix. `legacy_reminders_wait_for_all_parallel_tool_outputs` failed before the fix and now checks old anchors, repeated IDs and Anthropic blocks. `batch_reminders_are_scoped_to_the_response_even_when_tail_ids_repeat` checks separate requests sharing the same final call ID. No live provider was required.
