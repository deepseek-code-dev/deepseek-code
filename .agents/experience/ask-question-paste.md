---
name: Pasted text disappears in an AskUserQuestion menu
description: Check the live terminal paste path when typing works in a custom answer but pasting does not.
---

## Symptom

With the free-text answer focused in an AskUserQuestion menu, pasted text did not appear in the answer. Typing `?` could open the shortcut list instead. Selecting the last row by number could submit the number before editing.

## Cause

Bracketed pastes arrive as `Event::Paste`, but some terminals forward Ctrl+V as a key instead. The live event loop checked the main prompt's shortcuts before giving the focused answer a chance to handle input. The digit handler treated the last row like an ordinary option.

## Fix

Give the focused free-text row priority over main-prompt shortcuts. Enter editing on its number, accept bracketed paste and text-only clipboard keys, normalize tmux CR and CRLF to LF and submit only on Enter. Do not read the SSH host's graphical clipboard.

## Verification

In a 76-column Linux tmux session running the debug CLI with a local model fixture, select a multi-select option, paste text containing a comma into the free-text answer, and verify it appears before submitting. Confirm the transcript preserves both the selection and pasted text and that the queued Bash call waits for the last question to be resolved.

In tmux, press `5` after four options, type `?`, use Ctrl+V with a Chinese tmux buffer, then paste multiple lines. The local model fixture received `?中文, 123?ABC?\n456` exactly after Enter. `free_answer_number_starts_editing_and_question_marks_are_text` checks both single and multiple selection, empty Enter and Shift+/.
