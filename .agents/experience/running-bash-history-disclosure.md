---
name: running-bash-history-disclosure
description: The live TUI repeats a raw Running Bash label above numbered calls, loses blue tool names or expands the wrong command after a view change.
---

## Symptom

Switching to the history-backed view during parallel Bash calls could show an extra unnumbered `Running Bash(...)` line. Numbered titles lost their color and a long command could not be expanded independently of output.

## Cause

`Frame::refresh_history` appended the activity label and then rendered the same calls without color. Only the compact tool layout retained expandable commands. Matching a clicked line against a reconstructed header did not account for all layouts and wrapped rows.

## Fix

Keep activity internal and render the numbered rows once with the terminal palette. Retain Bash command lines in both layouts, reserve space for the disclosure hint, and track each command's rendered row range by call ID. Keep output clicks separate and fetch output by call ID. Append prewrapped history rows without wrapping them again.

## Verification

`running_bash_disclosure_tracks_each_call_across_views_and_resizes` covers wide characters, blank lines, resizing, color on/off and both blink phases. The Linux PTY test `running_bash_clicks_keep_one_blue_header_per_call` runs two concurrent commands, clicks each title and the output toggle before and after Alt+M, checks the blue terminal cells and rejects the raw label. Both passed.
