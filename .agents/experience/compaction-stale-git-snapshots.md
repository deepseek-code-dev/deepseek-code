---
name: compaction-stale-git-snapshots
description: A second compaction sends the previous boundary's Git reminder into the summary or replays it beside a fresh snapshot.
---

## Symptom

The first compact looks correct, but repeated Responses compactions can accumulate old Git snapshots. Text summaries can also receive obsolete status.

## Cause

Startup Git context is main-only. After a cut, the host instead adds a synthetic `compaction_git` user row. Passing this row into the next compact lets a provider return it as an ordinary user item, losing its trusted origin.

## Fix

Resolve occurrence-based task additions first. In the disposable compaction rows, remove only the synthetic Git row and its matching addition slot before serialization or fragmentation. Keep the transcript, literal user quotes and sealed provider items unchanged. Rebuild live reminders from their sources instead of deleting by text.

## Verification

`compaction_git_keeps_identical_user_occurrences_and_their_attachments`, `mid_turn_auto_compact::git_boundary_` and `native_compaction::pressure_fallback_summarizes_only_the_cut_and_preserves_explicit_input` check attachment alignment, three protocols and summary fragments. With a mock returning every user item plus opaque state, three cuts and CLI resumes kept one current snapshot and one current dynamic memory index, without removing verbatim user quotes.
