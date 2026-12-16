---
name: node-controls-after-approval
description: A running Node call loses its interactive command controls after the user approves the code in the terminal.
---

## Symptom
An approved Node process was running, but the terminal no longer recognized the command for Ctrl+B. A renderer test with a manually constructed `Running Node(...)` status missed this.

## Cause
The worker frontend restores `Working` after it answers an approval. Activity text is not a durable record of which tool is running. In compact mode the visible affordance is also the disclosure header, not the default mode's delayed shortcut hint.

## Fix
Use the running call ID and its exact tool name to identify Node even when the activity text changes. For the PTY scenario, wait for actual foreground output, then for the completed turn and task-count footer before opening the task panel. A fresh log read must match after the task status, not the source text in history.

## Verification
`cargo test --locked -p deepseek-code-cli --test terminal_pty node_ui_compact -- --nocapture` on Linux exercised an 80-column ask-mode session, Ctrl+O with multiline source and live output, Ctrl+B, task details, cancellation, and `/tasks logs` after `--resume`.
