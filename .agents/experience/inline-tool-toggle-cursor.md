---
name: Composer cursor disappears after toggling a tool result
description: Check cursor visibility after clicking to expand or collapse a tool block at the idle CLI prompt.
---

## Symptom

Clicking a finished AskUserQuestion correctly showed or hid the options, but the cursor disappeared from the input line. The terminal driver could see the prompt text yet timed out waiting for an editable prompt.

## Cause

The inline tool redraw in `terminal/editor/key_loop.rs` hid the cursor before rewriting transcript rows. The pinned editor redraw positioned the cursor without making it visible again.

## Fix

Pair the hide and show sequences in the tool redraw itself, before flushing its output. Do not change cursor visibility globally for other panels.

## Verification

In a 76-column Linux tmux session, complete three questions, click the summary to reveal six options, and click an option to collapse. Confirm `cursor_flag` is 1 at the composer before and after both clicks and the CLI exits normally. Text captures alone do not verify cursor visibility.
