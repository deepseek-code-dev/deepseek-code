---
name: composer-context-note
description: Diagnose missing, stale, or premature auto-compact countdowns on the CLI editor border.
---

## Symptom
The counter shows a nearly full context, but the warning is missing, stale, or already says `until auto-compact` before the model is asked to compact.

## Cause
The status bar replaces the hint footer. Computing the hint when returning to the prompt also skips live usage and attached-worker updates. A snapshot with only the automatic threshold cannot distinguish the earlier model reminder.

## Fix
Derive the note and the formatted counter together in `StatusBarData::update_context_usage`, including when building a fresh bar. Use the same width-aware top border in both editors. Invalidate the display when the note changes even if the rounded counter did not.

Use the immediate `compact_reminder_percent`, not the one-time advisory. Round the token boundary up to match the engine's whole-percent comparison. Count down to the reminder only if it comes before automatic compaction, then use the automatic budget or the full window if automatic compaction is off.

## Verification
Run the CLI `context_note` tests and hold a mock stream at 76,000 input tokens with a 100,000-token window and `/autocompact 80`. The real tmux composer and `/tasks attach` both showed 5% while streaming, the resumed prompt showed a single note, and `/clear` removed it.

With a 258k window and a local Chat fixture in tmux, 180,600 tokens showed `6% until reminder compact` and 193,500 showed `6% until auto-compact`. The 1M window switched at 400,000. Both requested and automatic compaction cleared the note after the continuation and saved one boundary.
