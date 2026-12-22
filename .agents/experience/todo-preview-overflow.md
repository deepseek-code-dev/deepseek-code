---
name: todo-preview-overflow
description: The live Todos count is correct but only completed items appear and the current task is missing.
---

## Symptom
An 18-item checklist with 14 completed items showed only the first 12 even on a tall terminal.

## Cause
The header counted the full list but rows were taken from the start with a fixed cap before accounting for status.

## Fix
Keep original indices when filtering open items. On overflow use the title to switch to full ordered pages sized to the composer budget. Route clicks after selection in both native and compact views. Leave Ctrl+T independent.

## Verification
`long_todos_expand_page_and_collapse_from_the_live_header` passed. Linux tmux with a local Chat fixture verified #15–18, expansion and collapse, Ctrl+T, paging at 19 rows, compact view and a second read-only observer.
