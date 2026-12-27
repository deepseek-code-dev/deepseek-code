---
name: Pasted text disappears in an AskUserQuestion menu
description: Check the live terminal paste path when typing works in a custom answer but pasting does not.
---

## Symptom

With the free-text answer focused in an AskUserQuestion menu, pasted text did not appear in the answer. The question stayed open.

## Cause

The terminal delivers a paste as `Event::Paste`, not a sequence of key presses. The live event loop routed the paste to the main prompt draft behind the menu instead of the active question editor.

## Fix

Route paste events to the focused free-text answer before handling the main prompt. Keep submission separate from pasting so the user can review a combined selection and typed answer.

## Verification

In a 76-column Linux tmux session running the debug CLI with a local model fixture, select a multi-select option, paste text containing a comma into the free-text answer, and verify it appears before submitting. Confirm the transcript preserves both the selection and pasted text and that the queued Bash call waits for the last question to be resolved.
