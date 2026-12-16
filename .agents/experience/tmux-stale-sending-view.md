---
name: tmux-stale-sending-view
description: A reattached dcl pane shows a frozen sending timer although the saved turn has completed and the editor is idle.
---

## Symptom

In a Linux tmux pane the spinner, elapsed time and `sending` label stayed unchanged after reattaching. The pane was not in tmux copy mode. The dcl `Press c to copy` badge was visible.

## Cause

The primary screen was showing an old frame, not the current execution state. A retained dcl selection suppresses redraws. Clearing it removed the badge but did not restore the missing rows in this instance. The original trigger for the stale frame was not established.

## Fix

Compare the latest `deepseek_code_execution_turns` status and `ended_at` in the session database with the pane. For a completed turn, `Ctrl+O` displays the transcript and a second `Ctrl+O` closes it. `Alt+M` switches to a compact view drawn from the recorded rows with the input still available. Avoid cancelling or resubmitting a completed turn, especially if the session owns a pending one-shot job.

## Verification

On Linux with tmux 3.3a, the last request succeeded and the saved turn was completed while the primary screen still showed `sending`. An unsubmitted local command prefix echoed and was removed. Both the detailed transcript and compact view showed the actual completion footer. A separate read-only tmux attach received the footer and input prompt with the original dcl PID and unchanged scheduled job file.
