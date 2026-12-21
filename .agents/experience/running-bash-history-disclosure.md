---
name: running-bash-history-disclosure
description: The live TUI repeats a running command, clips the click hint on SSH or code tools, loses blue tool names or expands the wrong command after a view change.
---

## Symptom

Switching to the history-backed view during parallel Bash calls could show an extra unnumbered `Running Bash(...)` line. Numbered titles lost their color and a long command could not be expanded independently of output.

Long SSH and other code calls in the default layout ended in the middle of their input without an expand hint.

## Cause

`Frame::refresh_history` appended the activity label and then rendered the same calls without color. Only the compact tool layout retained expandable commands. Matching a clicked line against a reconstructed header did not account for all layouts and wrapped rows.

The default layout only saved full input for Bash. In compact mode, calls without shell controls could also get a separate static header even when a live disclosure existed.

## Fix

Keep activity internal and render the numbered rows once with the terminal palette. Retain Bash command lines in both layouts, reserve space for the disclosure hint, and track each command's rendered row range by call ID. Keep output clicks separate and fetch output by call ID. Append prewrapped history rows without wrapping them again.

Use `expanded_shell_header` in both layouts for all supported code inputs. Skip the compact static copy when the call already has live command rows. This does not enable background controls on non-shell calls.

## Verification

`running_bash_disclosure_tracks_each_call_across_views_and_resizes` covers wide characters, blank lines, resizing, color on/off and both blink phases. The Linux PTY test `running_bash_clicks_keep_one_blue_header_per_call` runs two concurrent commands, clicks each title and the output toggle before and after Alt+M, checks the blue terminal cells and rejects the raw label. Both passed.

`running_code_disclosures_do_not_duplicate_headers_and_only_manage_supported_calls` passed for SSH, PowerShell, Python, Node, Browser, cua_js and ToolScript in both layouts. The Linux PTY `running_node_clicks_and_added_path_use_the_live_terminal` and a private tmux session with a local SSH stub both expanded to the last input line and collapsed before completion. Only managed calls such as Bash and SSH run get Ctrl+B controls.
