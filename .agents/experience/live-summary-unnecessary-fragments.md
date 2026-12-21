---
name: live-summary-unnecessary-fragments
description: A live session at 140.9k of 196k starts two fragments, a merge and a final request without a provider rejection.
---

## Symptom
The model requests CompactContext after an advisory. The first visible stage is fragment 1/2. Four serial text generations follow even though the last reported main input was well below the window.

## Cause
The trigger and the summary planner are independent. The latter used a conservative local estimate and reserved the full 32,000-token main output, leaving 143,376 for input. Even two short fragment summaries went through a separate merge before the final synthesis.

## Fix
Use a separate provider copy for text summaries and budget the actual wire request. For live continuations, cap output at 8,192 and compare a compatible completed main request's cache-inclusive input plus positive growth in each component with the local estimate. Do not calibrate against unknown media, sealed windows or another model's handoff. Keep the provider context-limit recovery. Synthesize the last small group directly if it fits. Number generation attempts after checkpoint lookup.

## Verification
`measured_history_prefers_one_request_and_recovers_when_the_provider_rejects_it` uses local Chat and Responses gateways at 196k. It verified one full request for a local estimate above 167,184, and, on a simulated context rejection, one failed full request followed by two fragments and a single final summary. The subsequent main call retained xhigh; summary calls used medium. The effort fixture uses session preferences, not a model catalog field.

`measured_history_mid_turn_keeps_a_long_focus_in_one_responses_request` exercises the interactive CompactContext path with 140,904 reported input and 2,117 Chinese characters of focus. Use collapsed Read results for the high local estimate and wait for the editor footer: a prompt glyph can occur in restored history before input is ready. The PTY recorded one summary, the full focus, one saved boundary and continuation in the same turn.
