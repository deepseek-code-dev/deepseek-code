---
name: Cursor reports behind queued terminal input
description: Diagnose a false stdout shutdown after Page Up, stuck input after a mouse flood and mouse reports left for the shell.
---

## Symptom

After a turn completes, history navigation on a busy terminal can hang or end the REPL with a cursor position timeout classified as a stdout failure. Mouse reports can reach the next shell.

## Cause

A cursor request writes a DSR and then reads a CPR. Only the first operation is stdout. The worker's stdout listener ran before the caller could fall back to a row. Repeated queries during selection increased the risk. A full edge-triggered tty read could leave the rest of a burst queued without another readiness edge. Restoring cooked mode does not remove those bytes.

## Fix

Preserve the operation in a typed error. Use the handoff or last draw when known. CPR has no request ID: consume a late report through the cursor filter before sending another request. Rearm readiness after a full buffer. At exit disable tracking and paste, flush the input queue and restore terminal modes. Do not flush on a change of view.

## Verification

`cargo test --locked -p deepseek-code-cli --bin dcl --test terminal_pty -- cursor_tests terminal_output:: cursor_timeout:: terminal_hangup::` exercises read versus write errors, delayed and absent CPR, Page Up under mouse load and hangup. The Linux fixture checks a second model answer and counts bytes read by the following shell, not just the presence of a disable sequence.
