---
name: panel-cursor
description: The terminal caret blinks on a tab or border in /project and other non-editable CLI panels.
---

## Symptom

In `/project` a blinking cursor stays at the first cell of the tab bar while the `>` marker moves independently. It is visible even on the confirmation page. A plain text capture cannot show this distinction.

## Cause

Entering the alternate screen does not hide the cursor. The renderer supplied a fallback position even when no text field was active. Moving that position to the border just moves the visible caret.

## Fix

Pass `None` to `terminal::panel::PanelFrame::draw` for navigation and `Some((row, col))` for text entry. Hide before moving away from an input and show only after positioning the caret. Keep the hidden state across polls; drop the guard on exit, including cancellation. Pickers without search can hold the same guard for their input loop. Do not hide the caret in a searchable list just because it also has a selection marker.

## Verification

`cargo test --locked -p deepseek-code-cli --test terminal_pty project_panel_cursor` checks a real process with a continuous vt100 parser, including four tabs, wide characters, confirmation, Esc and Ctrl+C. The Linux tmux comparison in `../dev-support/deepseek-code/panel-cursor-20261223/check_cursor.py` observed `cursor_flag=1` at `(0,1)` on the old tab bar and `0` after the fix. Both builds showed the cursor while typing the directory and back at the prompt.
