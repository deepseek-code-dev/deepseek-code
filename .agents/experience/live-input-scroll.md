---
name: live-input-scroll
description: Live tool completion moved the draft up and repainted it on slow terminals even though the final screen looked correct.
---

## Symptom
In Live mode over SSH, each completed tool can make the bottom input box jump briefly. The final cursor position and a screenshot after the update both look correct.

## Cause
Line feeds at the bottom of the full screen scrolled the composer along with the transcript. The renderer then wrote the composer back after each scroll. Terminals that ignore synchronized output can show the intermediate rows; testing only that the draft is near the bottom misses the jump.

## Fix
Limit scrolling to the transcript with DECSTBM, reset the margins afterwards, and compare the previous and next frames from the bottom. Account for queued log rows when restoring the transcript under the pinned prompt before scrolling. Restore the composer explicitly when returning from the alternate screen.

## Verification
`cargo test --locked -p deepseek-code-cli --bin dcl terminal::live` checks the exact four bottom rows after each byte, wrapped output, margin reset and hand-off. For a real process, follow `docs/cli-regression-tests.md` A3: leave a unique draft while six Read calls complete, replay the output one byte at a time and check both the unchanged draft and the earlier results in history.
