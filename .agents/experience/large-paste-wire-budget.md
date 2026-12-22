---
name: large-paste-wire-budget
description: A folded terminal paste still exhausts the request budget before the model can answer.
---

## Symptom
One pasted request appears as thousands of hidden lines and triggers compaction immediately, even with very little prior conversation.

## Cause
The terminal counted wrapped display rows. Folding them did not change the submitted bytes. Summarizing older turns cannot shrink the current user input.

## Fix
Handle large ordinary pastes before inserting them into the draft. Save the payload and submit a readable reference, keeping surrounding instructions outside complete JSON documents. Keep the original inline if saving fails. For old history use a lazy preview rather than laying out the full body while collapsed.

## Verification
`cargo test --locked -p deepseek-code-cli --test worker_sessions -- prompt_submit_stability::large_paste` passed on Linux. The PTY submitted a 683 KB JSON paste between two instructions. The local mock received no request before Enter, then received both instructions and the reference without the payload. The saved file matched the original JSON.
