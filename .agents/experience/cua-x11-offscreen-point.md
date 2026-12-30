---
name: cua-x11-offscreen-point
description: A click within a window screenshot reports pointer movement when the point is outside the X11 screen.
---

## Symptom
Clicking low in a tall window reports that the pointer moved or modifiers were held.

## Cause
Composite includes the off-screen part of the client. XTEST confines pointer motion to the root, so checking the pointer only after motion misdiagnoses a clipped destination.

## Fix
Check root dimensions before pointer input, including both drag endpoints. On an explicitly bound normal window, fitWindow sends one EWMH move/resize request accounting for frame decorations. Verify the resulting frame and take a fresh screenshot before further input.

## Verification
`offscreen_pointer_and_fit_window` uses a private 1280x720 Xvfb with xfwm4. Grow the window after mapping because xfwm4 can automatically maximize oversized new clients. Click, scroll and drag leave the pointer unchanged; the requested window fits and its sibling is unchanged.
