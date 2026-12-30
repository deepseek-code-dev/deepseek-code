---
name: cua-chromium-no-controls
description: Linux CUA sees Chrome on AT-SPI but reports no_controls rather than target_not_registered.
---

## Symptom
The browser is registered on the private accessibility bus but CUA returns an empty tree and falls back to screenshots.

## Cause
Desktop registration alone does not guarantee Chrome exposes renderer controls. This case is distinct from an unregistered PID.

## Fix
For a matching browser window with no_controls, explain how to restart with --force-renderer-accessibility after the user confirms it is safe to quit. No CDP connection is required. Do not restart automatically.

## Verification
In chrome_renderer_accessibility on private Xvfb, D-Bus and AT-SPI, Chrome 159 with ACCESSIBILITY_ENABLED=1 exposed zero controls without the flag and 223 with it. The tree included the button at 3000px but not the password fixture value.
