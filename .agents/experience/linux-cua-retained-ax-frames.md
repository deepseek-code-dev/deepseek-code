---
name: linux-cua-retained-ax-frames
description: A same-process window transition leaves multiple AT-SPI frames even though X11 resolves a single window.
---

## Symptom

After a window transition the PID and XID are correct, but `getAXState()` has zero elements. Check the snapshot notes: an ambiguous AT-SPI application is different from an ambiguous X11 selector, a missing owner, or a timeout.

## Cause

The walker rejected every application root with more than one child. A toolkit can retain the old frame, even reporting it as showing after its X11 window is unmapped.

## Fix

Keep the existing XRes and D-Bus owner checks. For multiple top-level frames, match the active, visible, showing frame to the focused X11 window by exact title and full screen bounds. Reject conflicting evidence; traverse only the selected subtree and recheck the selection before returning it. Indexed clicks must use the same check.

## Verification

On a private X11 display, transition between two GTK windows in one process via a button callback. Compare native controls with the refreshed QuickJS tree, not just the PID. Check a separate-process decoy, stale indices, title conflicts, overlapping frames and ambiguous X11 windows. Do not infer Electron behavior from a GTK test.
