---
name: weak-network-pageup-coalescing
description: Repeated PageUp/PageDown over a slow SSH link accumulates full-screen repaint backlog and feels stuck.
---

## Symptom
On a high-latency or bandwidth-limited SSH link, holding or repeatedly pressing PageUp/PageDown in the idle prompt, live history view or Ctrl+O pager is very slow; the view lags behind the keys and keeps repainting intermediate positions.

## Cause
Every scroll key was handled and repainted immediately. While the previous full-screen frame was still being written to the PTY/socket, more key events queued behind it, so the process serialized a full repaint for each intermediate position instead of reaching the final viewport.

## Fix
Apply already buffered page keys in order, clamping at each step, and paint only the final viewport. In the idle and live views, stop before custom bindings and put the first unconsumed event back at the front of `Reader::pending`, preserving its Escape metadata and order relative to paste lookahead. In Ctrl+O, use a zero-timeout callback and keep the first unrelated event for the next iteration.

## Verification
`cargo test --locked -p deepseek-code-cli --bin dcl -- terminal::paste_input:: terminal::transcript_pager:: terminal::live::` covers one repaint per buffered burst (initial frame, resize, one scroll repaint), immediate reversal at the boundary, Escape metadata, custom bindings and typing. This checks event handling, not measured SSH latency. See `docs/cli-regression-tests.md` for the compressed SSH scenario.
