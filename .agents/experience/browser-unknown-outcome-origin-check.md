---
name: Recover a bound Browser task after an uncertain script
description: A failed Browser script leaves even the fixed origin check blocked when the caller supplies an empty args object.
---

## Symptom

After a script reports an unknown action outcome, unrelated Browser reads are blocked until the turn stops. The fixed read can also be rejected when the client serializes empty arguments.

## Cause

The recovery guard accepted only an omitted `args` property and relied on the model to issue the exact check. Repeated denials did not repeat the allowed call. Arbitrary `evaluate` failures cannot safely be classified as read-only by inspecting the JavaScript or error message.

## Fix

During the approved Browser call, issue one fixed origin read against the original session, endpoint and task, without starting a page, using credentials or forwarding the read's output. Keep the original action uncertain. Block same-batch follow-ups and replay of that script for the turn. If the check fails, keep the guard and show the permitted call on each denial. Accept either no `args` or an empty object for that call.

## Verification

Core `tool_loop::recovery::tests::unknown_outcome_` and `tools::browser::tests::` against mock dsb verify exact request count, task pinning, successful and failed checks, rejection of nonempty args and alternate tasks, withheld diagnostics, blocked replays and the three-batch stop. A successful check is not evidence of a successful submission.
