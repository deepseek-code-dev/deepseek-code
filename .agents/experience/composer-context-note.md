---
name: composer-context-note
description: A low-context hint in the old editor footer disappears when the CLI status bar is active.
---

## Symptom
The counter shows a nearly full context, but the automatic compaction warning is missing or stale during a turn.

## Cause
The status bar replaces the hint footer. Computing the hint when returning to the prompt also skips live usage and attached-worker updates.

## Fix
Derive the note and the formatted counter together in `StatusBarData::update_context_usage`, including when building a fresh bar. Use the same width-aware top border in both editors. Invalidate the display when the note changes even if the rounded counter did not.

## Verification
Run the CLI `context_note` tests and hold a mock stream at 76,000 input tokens with a 100,000-token window and `/autocompact 80`. The real tmux composer and `/tasks attach` both showed 5% while streaming, the resumed prompt showed a single note, and `/clear` removed it.
