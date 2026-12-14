---
name: duet-cua-repl-bindings
description: Keep Duet's read-only reply and one-attempt helpers available across cua_js calls.
---

## Symptom

A helper works in the call that defines it, but checking the reply in the next call fails with `duetTurn is not defined`. A test that defines and calls both functions in a single script misses this failure.

## Cause

Each `cua_js` snippet runs in its own async frame. A function declaration stays local to that frame; it is not one of the top-level variable initializers promoted by `hoist_top_level_bindings`.

## Fix

Assign the helpers explicitly on `globalThis`. Keep one turn object across the calls, set its attempt flag before clicking and never recreate it to retry an uncertain action. A reset or worker restart loses these bindings.

## Verification

`node --test crates/core/tests/duet/turn.test.mjs` loads the helpers in a separate async frame. With the release CLI, a loopback model and a synthetic AT-SPI window on a private X server, the next `cua_js` call refused a second click and associated a synthetic reply. Exactly one mock button callback fired. No external message was sent.
