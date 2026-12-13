---
name: linux-cua-indexed-click
description: A Linux AX index resolves to the right control but clicking it reaches XTEST instead of the control's AT-SPI interface.
---

## Symptom

An indexed click does not focus an entry or invoke a button. On an X11 display without XTEST, the click reports an XTEST error even though a native AT-SPI action works.

## Cause

The runtime ID joins a unique D-Bus sender and an object path with `:`. The sender already starts with `:`; splitting at the first colon gives an empty destination. The old code silently fell back to a pointer event. Its AX branch also treated a `false` action reply as success.

## Fix

Split at the final colon. Verify the window, sender and current element identity before dispatch. Focus an editable control only in a window that already has keyboard focus; invoke a supported primary button action once. Do not send pointer input as a fallback or retry after a missing acknowledgement.

## Verification

Disable XTEST on a private X11 display. Use `cua_js` indices from a non-origin GTK window with same-name controls in another process. Check focus and callback counts inside both applications: no entry submission, exactly one button callback, no decoy effects. Renamed, disabled, background-editor and invalid targets must be rejected. A positive acknowledgement alone does not verify an application effect.
