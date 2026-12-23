---
name: session-audit-turn-timing
description: Distinguish time spent waiting between turns, an interrupted request without duration, and tool time in inspect_dcl.py session.
---

## Symptom
A short completed task followed by a cancelled follow-up appeared to take over ten minutes. The main request average was lower than the mean of the recorded durations.

## Cause
The time between the first and last request includes idle gaps. The old average divided by all requests, including an interrupted request with no duration. Side requests could contribute to first-token and generation totals, and nested tool calls could duplicate time already recorded by their parent.

## Fix
Report the span separately from the sum of local execution turns with elapsed_ms. Show turn and request statuses separately; a transport cancellation alone cannot identify who stopped a turn. Filter side requests before computing model totals, use only timed requests for the mean and count nested tools separately from top-level tool time.

## Verification
`test_session_gaps_cancelled_request_and_nested_tools` in the bundled dc-docs `scripts/test_inspect_dcl.py` covers missing durations, inherited/running turns, side requests and nested calls. On the original session the two turns totaled 357.0 s, not the 610.7 s request span; 23 timed main requests averaged 12.94 s.
