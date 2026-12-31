---
name: browser-ssh-no-display
description: Browser refused to open Chrome when dcl runs over SSH or in a service without DISPLAY, although the user has a desktop on the same machine.
---

## Symptom
"No display is available (DISPLAY or WAYLAND_DISPLAY)" with a desktop candidate that the model had to confirm with the user, so the task stopped.

## Cause
SSH and systemd sessions have no DISPLAY. The candidate was already read from the user's own desktop session process, and only given when there is exactly one, so asking added nothing.

## Fix
Open the visible Chrome on that display and say so in the result. With no or several desktop sessions the error stays. Unit tests never use the detected display.

## Verification
Unset DISPLAY and call Browser from a dcl built from this tree; the result names the desktop used.
