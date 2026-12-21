---
name: bash-queued-command-controls
description: A queued Bash call ages alongside a running command and takes its output preview or Ctrl+B hint.
---

## Symptom

Two commands in one model response show the same elapsed time even though the second starts only after the first returns. Output inspection targets the last announcement instead of the active call.

## Cause

ToolUseStart assigns numbers before scheduling. Permissions, serialization and concurrency limits can delay execution, and ordered delivery can also delay results. A session-wide promotion signal cannot identify a single command.

## Fix

Keep numbering on announcement. Relay BashExecution at entry and return of the builtin, including through the worker stream. Only executing calls own timers and controls. Bind the output preview and Ctrl+B to the same occurrence and use its foreground directory for promotion. Send Now retains session-wide behavior.

## Verification

Linux PTY `running_bash_skips_queued_call_for_output_and_ctrl_b` holds two FIFOs across a serial boundary and checks both outputs and promotion in compact history. `running_bash_clicks_keep_one_blue_header_per_call` covers true overlap. `queued_bash_has_no_timer_or_controls_and_does_not_steal_output` covers clipping, ordered completion and interruption; core `foreground_inspection` covers a stale target and isolation.
