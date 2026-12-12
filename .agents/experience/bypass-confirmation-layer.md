---
name: Keep the bypass warning above the chat split pane
description: A visible confirmation button can be behind the pane divider even with a high z-index.
---

## Symptom
In Code view, Ctrl+Shift+P from Don't Ask displayed the bypass warning, but a real click on Cancel timed out at a split-pane width.

## Cause
The fixed overlay was inside the composer's stacking context. At the center of Cancel, `document.elementFromPoint` returned the column resize handle, not the button. Dispatching a synthetic click alone misses that distinction.

## Fix
Render the warning in `document.body` with `createPortal`, like the permission picker menu. Keep the translated warning as the only description.

## Verification
The selector test asserts the button is outside the composer container. In Chrome, check both the hit target at the button center and an ordinary click: the warning closes and the current mode stays Don't Ask.
