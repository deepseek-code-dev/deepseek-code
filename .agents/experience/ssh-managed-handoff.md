---
name: ssh-managed-handoff
description: Long SSH calls block an agent for the entire remote timeout and cannot be promoted by Ctrl+B.
---

## Symptom
An SSH build with a ten-minute timeout keeps the tool batch open until completion or timeout. Starting another command to move it to the background would repeat the remote work.

## Cause
SSH waited on its own process and pipes, outside the managed foreground runner. Its timeout was a kill deadline, not a foreground wait limit.

## Fix
Promote the original running handle at 60 seconds or on Ctrl+B. For explicit background calls, admit the managed task before spawning. Keep one deadline spanning login and command execution. Use a profile-only label and mask complete lines before publishing output. Stopping the client does not prove the remote process stopped.

## Verification
`managed_ssh_runs_once_and_preserves_deadline_redaction_and_cancellation` covers explicit background, promotion, split writes, cancellation, timeout and one completion notification per task. A Linux tmux session with a local model and SSH stub observed automatic handoff at 60.16 seconds, failure at the original 63.5-second deadline, and manual handoff with a successful exit. Both continued before the notification and started the stub once. A four-second foreground timeout retained the remote-process warning.
