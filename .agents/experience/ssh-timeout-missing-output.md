---
name: ssh-timeout-missing-output
description: TUI shows Failed without output on SSH timeout although the model receives the warning that the remote command may still be running.
---

## Symptom

A long SSH command redirects its output to a remote log. The default preview says `Failed without output` after the client times out and the expanded result is empty.

## Cause

SSH returns `timed_out`, `error`, `stdout` and `stderr`. The TUI returned the two streams and exit code before considering `error`, even when both streams were empty. Closing the client does not prove the remote process exited.

## Fix

Preserve the structured timeout reason before captured streams so a four-line preview cannot omit it. Keep the original data and partial output. Do not reissue the remote command to recover its status.

## Verification

`ssh_timeout_keeps_the_remote_warning_with_empty_or_partial_streams` passed with raw and error-wrapped results in both layouts. In a Linux tmux fixture the CLI started a local SSH stub once, timed out after four seconds with empty streams, and displayed the remote-process warning.
