---
name: post-answer-reminder-prefix
description: A post-answer reminder moves before the answer on resume or changes Anthropic text blocks into strings.
---

## Symptom

After a deployment reminder, the next turn's request no longer repeats the previous request prefix. The original answer may merge with a supplement or move after the follow-up tool.

## Cause

Multiple responses share one stored assistant segment. Anchoring a reminder to the last tool loses the intervening answer. On Anthropic, the cache breakpoint converts a trailing string to a text block only while the row is last.

## Fix

Anchor the host reminder to the model request for the answer. Recover per-response rows from saved steps only when they account for the segment text, preserving native output and reasoning. Represent a new standalone Anthropic reminder as a text block even after its cache breakpoint moves.

## Verification

`turn_reminder_replay::post_answer_reminder_stays_between_replies_after_resume` compares the recorded Chat and Anthropic prefixes across CLI processes, excluding only moving cache markers. `sdk::responses_resume_preserves_answer_reminder_and_followup_tool_prefix` compares Responses input items after an intervening tool call and a supplement.
