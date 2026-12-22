---
name: messages-picker-refresh
description: A reopened inline message picker can still show a deleted prompt behind the refreshed list.
---

## Symptom
The deleted row was gone from the database but its text remained visible on the terminal while the next selection was open.

## Cause
The list was reopened before refreshing the underlying transcript. A filtered list also uses a visible selection offset rather than an original row index.

## Fix
Refresh the transcript and input history after each confirmed deletion, then reopen the picker with the previous query and visible offset. Resolve the selected ID from freshly loaded rows each time.

## Verification
`cargo test --locked -p deepseek-code-cli --test worker_sessions -- prompt_submit_stability::messages` passed with a Linux PTY. It checks largest-first navigation, another model request, two filtered deletions, no matches and Esc. Use bracketed paste in the fixture to separate command input from Enter and wait for completion after the new reply, not an earlier completion line.
