---
name: todos-above-turn-footer
description: Show the current checklist above the final turn footer, not duplicate stale Todo snapshots after submitting a new question or resuming.
---

## Symptom
The numbered list above `✻ … · done …` could be missing or remain visible after the next question even though TodoRead returned only the new tasks. `Update Todos` checkboxes are separate historical tool output.

## Cause
The running panel, closing transcript rows and replayed history have separate render paths. Logging the checklist like a permanent answer makes it survive new prompts and reflow.

## Fix
Keep the live list above the activity line. Mark only the checklist rows as transient, preserve the mark across reflow and remove those rows on submission. Replay snapshots in order but show the checklist only on the latest footer. Keep timings, tool output and quoted text untouched. When more than five items are done, show the original numbers of unfinished items only.

## Verification
`cargo test --locked -p deepseek-code-cli --bin dcl -- todo_footer submit_handoff` passed. In Linux tmux with a local Chat fixture, expand a 21/1/2 list, finish, resume, then submit a second prompt replacing it with 0/1/2. Both the second turn and its replay had one numbered list and two completion times.
