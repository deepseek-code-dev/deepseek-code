---
name: native-browser-linux-atspi
description: Chromium has --force-renderer-accessibility but Linux CUA reports that its PID is not registered on AT-SPI.
---

## Symptom
The visible Chromium window opens and CDP can read the page. X11 and the AT-SPI bus are reachable, but a structured CUA read cannot find Chromium's PID.

## Cause
Renderer accessibility and desktop registration are separate. With `org.a11y.Status.IsEnabled` false on a private D-Bus, Chromium 150 did not register its native ATK bridge even with the renderer flag.

## Fix
For visible Linux launches with accessibility enabled, set `ACCESSIBILITY_ENABLED=1` on the browser child only. Preserve explicit `ACCESSIBILITY_ENABLED` and `NO_AT_BRIDGE` settings. Do not change the desktop's accessibility or screen reader preferences. CUA and the browser still need the same accessible bus.

## Verification
Ran the browser as an ordinary user on private X11 and D-Bus with loopback networking and the sandbox enabled. The flag alone failed; enabling the private desktop also worked. With both desktop settings false, the patched default launch let `dcl cua call get_app_state` read the local form's editable field, redacted password field and actionable button without a screenshot. Both desktop settings stayed false. Chrome command tests also covered explicit overrides and headless launches.
